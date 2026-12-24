//! 端口转发的测试：本机端口的选择。

use super::*;

fn free_port(preferred: u16) -> io::Result<u16> {
    bind_listeners(None, preferred).map(|(port, _)| port)
}

/// 端口空闲时取它；被占用时另选一个 IPv4、IPv6 都空闲的端口。
///
/// 同时运行的其他测试会占用临时端口，释放后的端口可能被抢走：换一个端口重试。
#[test]
fn a_busy_port_is_replaced_by_a_free_one() {
    let kept = (0..8).any(|_| {
        let Ok(busy) = free_port(0).and_then(|p| TcpListener::bind((Ipv4Addr::LOCALHOST, p)))
        else {
            return false;
        };
        let taken = busy.local_addr().unwrap().port();
        assert_ne!(free_port(taken).unwrap(), taken);
        drop(busy);
        free_port(taken).unwrap() == taken
    });
    assert!(kept);
}

/// 并发多条长连接复用（模拟浏览器 HTTP/1.1 Keep-Alive 6 连接池）经多路复用隧道往返不挂死。
#[test]
fn concurrent_keep_alive_tunnels_complete_without_hanging() {
    use std::io::{BufRead, BufReader};

    let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let remote_port = backend.local_addr().unwrap().port();
    let server_stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&server_stop);
    let backend_thread = thread::spawn(move || {
        while let Ok((stream, _)) = backend.accept() {
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 {
                    if writer.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                    line.clear();
                }
            });
        }
    });

    // 通过内存管道在进程内运行完整的 `winc-server` 协议对端。
    let (client_in, server_out) = io::pipe().unwrap();
    let (server_in, client_out) = io::pipe().unwrap();
    let srv = thread::spawn(move || {
        let _ = super::super::serve(server_in, server_out);
    });
    let conn = Arc::new(Connection::over(client_in, client_out).unwrap());

    let (local_port, listeners) = bind_listeners(None, 0).unwrap();
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, "127.0.0.1", remote_port);

    // 8 条并发长连接，每条连续复发 5 次请求（超过浏览器默认 6 连接池）。
    let workers: Vec<_> = (0..8)
        .map(|i| {
            thread::spawn(move || {
                let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, local_port)).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                for j in 0..5 {
                    let msg = format!("conn-{i}-req-{j}\n");
                    stream.write_all(msg.as_bytes()).unwrap();
                    let mut reply = String::new();
                    reader.read_line(&mut reply).unwrap();
                    assert_eq!(reply, msg);
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }

    stop_listeners(&stopped, &active, &conn, &addrs);
    server_stop.store(true, Ordering::Relaxed);
    let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, remote_port));
    drop(conn);
    let _ = srv.join();
    let _ = backend_thread.join();
}

/// 多个终端共用同一个自动转发端口时按引用计数回收；最后一个租约释放后才停止本机监听。
#[test]
fn auto_forward_owners_refcount_and_revoke() {
    let (client_in, server_out) = io::pipe().unwrap();
    let (server_in, client_out) = io::pipe().unwrap();
    let srv = thread::spawn(move || {
        let _ = super::super::serve(server_in, server_out);
    });
    let conn = Arc::new(Connection::over(client_in, client_out).unwrap());
    let target = Target::new("test-auto-refcount").unwrap();
    let owner_a = ForwardOwner::next();
    let owner_b = ForwardOwner::next();

    let (local, listeners) = bind_listeners(None, 0).unwrap();
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, "127.0.0.1", local);
    lock().push(Forward {
        target: target.clone(),
        remote: ("localhost".into(), local),
        local,
        origin: Origin::Auto,
        owners: vec![owner_a, owner_b],
        generation: next_generation(),
        stopped: Arc::clone(&stopped),
        addrs,
        conn: Arc::clone(&conn),
        active,
    });

    // 释放 owner_a：owner_b 仍在持有，转发不应停止。
    assert!(release_auto_forwards(owner_a).is_empty());
    assert!(!stopped.load(Ordering::Relaxed));
    assert_eq!(port_forwards(&target).len(), 1);
    assert!(is_revoked(owner_a));

    // 已撤销的 owner 再调用 forward_auto 直接返回 Interrupted，不产生孤儿转发。
    let err = forward_auto(&target, "localhost", local, owner_a).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    // 释放 owner_b：无剩余持有者，立即标记停止并移出转发列表。
    let released = release_auto_forwards(owner_b);
    assert_eq!(released.len(), 1);
    assert_eq!(released[0].2, local);
    assert!(stopped.load(Ordering::Relaxed));
    assert!(port_forwards(&target).is_empty());

    drop(conn);
    let _ = srv.join();
}

/// `bind_listeners`/`spawn_listeners` 之后、`commit_auto_forward` 之前 `owner` 被撤销时，
/// 必须拒绝写入 `FORWARDS` 并立即停止刚建立的本机监听，防止孤儿转发。
#[test]
fn commit_auto_forward_rejects_revoked_owner_and_stops_listeners() {
    let (client_in, server_out) = io::pipe().unwrap();
    let (server_in, client_out) = io::pipe().unwrap();
    let srv = thread::spawn(move || {
        let _ = super::super::serve(server_in, server_out);
    });
    let conn = Arc::new(Connection::over(client_in, client_out).unwrap());
    let target = Target::new("test-commit-revoked").unwrap();
    let owner = ForwardOwner::next();

    let (local, listeners) = bind_listeners(None, 0).unwrap();
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, "127.0.0.1", local);
    let candidate = Forward {
        target: target.clone(),
        remote: ("localhost".into(), local),
        local,
        origin: Origin::Auto,
        owners: vec![owner],
        generation: next_generation(),
        stopped: Arc::clone(&stopped),
        addrs,
        conn: Arc::clone(&conn),
        active,
    };

    // 模拟在绑定与入表窗口内终端关闭触发 release_auto_forwards。
    assert!(release_auto_forwards(owner).is_empty());

    let err = commit_auto_forward(candidate, owner).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(stopped.load(Ordering::Relaxed));
    assert!(port_forwards(&target).is_empty());

    drop(conn);
    let _ = srv.join();
}

/// 同一远端端口的不同回环主机别名（`0.0.0.0` / `localhost` / `127.0.0.1` / `::1` / `::`）
/// 复用同一条转发，不创建重复本机监听。
#[test]
fn auto_forward_reuses_loopback_aliases_without_duplicate_listener() {
    let (client_in, server_out) = io::pipe().unwrap();
    let (server_in, client_out) = io::pipe().unwrap();
    let srv = thread::spawn(move || {
        let _ = super::super::serve(server_in, server_out);
    });
    let conn = Arc::new(Connection::over(client_in, client_out).unwrap());
    let target = Target::new("test-loopback-aliases").unwrap();
    let owner_a = ForwardOwner::next();
    let owner_b = ForwardOwner::next();

    let (local, listeners) = bind_listeners(None, 0).unwrap();
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, "127.0.0.1", local);
    lock().push(Forward {
        target: target.clone(),
        remote: ("0.0.0.0".into(), local),
        local,
        origin: Origin::Auto,
        owners: vec![owner_a],
        generation: next_generation(),
        stopped: Arc::clone(&stopped),
        addrs,
        conn: Arc::clone(&conn),
        active,
    });

    for alias in ["localhost", "127.0.0.1", "::1", "::"] {
        let reused = forward_auto(&target, alias, local, owner_b).unwrap();
        assert_eq!(reused, AutoForward { local, created: false });
    }
    assert_eq!(port_forwards(&target).len(), 1);

    // owner_b 已被计入引用计数：释放 owner_a 不停止，释放 owner_b 后停止。
    assert!(release_auto_forwards(owner_a).is_empty());
    assert!(!stopped.load(Ordering::Relaxed));
    assert_eq!(release_auto_forwards(owner_b).len(), 1);
    assert!(stopped.load(Ordering::Relaxed));

    drop(conn);
    let _ = srv.join();
}

/// `prune_auto_forwards` 在探活期间若同端口已被新启动的服务通过 `forward_auto` 续约（推进
/// `generation`），过期的探测结果不得误删该转发；代次未变时则按引用计数正确回收。
#[test]
fn prune_auto_forwards_respects_generation_and_refcount() {
    let (client_in, server_out) = io::pipe().unwrap();
    let (server_in, client_out) = io::pipe().unwrap();
    let srv = thread::spawn(move || {
        let _ = super::super::serve(server_in, server_out);
    });
    let conn = Arc::new(Connection::over(client_in, client_out).unwrap());
    let target = Target::new("test-prune-generation").unwrap();
    let owner = ForwardOwner::next();

    let (local, listeners) = bind_listeners(None, 0).unwrap();
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, "127.0.0.1", local);
    let stale_gen = next_generation();
    lock().push(Forward {
        target: target.clone(),
        remote: ("localhost".into(), local),
        local,
        origin: Origin::Auto,
        owners: vec![owner],
        generation: stale_gen,
        stopped: Arc::clone(&stopped),
        addrs,
        conn: Arc::clone(&conn),
        active,
    });

    // 模拟探活期间用户快速重启服务：`forward_auto` 命中快速路径并推进租约代次。
    let renewed = forward_auto(&target, "127.0.0.1", local, owner).unwrap();
    assert_eq!(renewed, AutoForward { local, created: false });

    // 过期的 prune 结果携带旧代次，不能误删刚续约的映射。
    let pruned = apply_pruned_auto_forwards(
        owner,
        &[(target.clone(), "localhost".into(), local, stale_gen)],
    );
    assert!(pruned.is_empty());
    assert!(!stopped.load(Ordering::Relaxed));
    assert_eq!(port_forwards(&target).len(), 1);

    // 携带最新代次的 prune 结果正常回收并停止本机监听。
    let current_gen = lock()
        .iter()
        .find(|f| f.target == target && f.remote.1 == local)
        .unwrap()
        .generation;
    assert_ne!(current_gen, stale_gen);
    let pruned = apply_pruned_auto_forwards(
        owner,
        &[(target.clone(), "localhost".into(), local, current_gen)],
    );
    assert_eq!(pruned, vec![("localhost".into(), local)]);
    assert!(stopped.load(Ordering::Relaxed));
    assert!(port_forwards(&target).is_empty());

    drop(conn);
    let _ = srv.join();
}

/// 经转发隧道上传超过服务端队列容量的 5 MiB 数据，流量控制确保不截断。
#[test]
fn large_tunnel_upload_completes_without_truncation() {
    let payload = vec![0x5au8; 5 << 20];
    let expected = payload.len();
    let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let remote_port = backend.local_addr().unwrap().port();
    let backend_thread = thread::spawn(move || {
        let (mut stream, _) = backend.accept().unwrap();
        let mut received = 0usize;
        let mut buf = vec![0u8; 64 << 10];
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            received += n;
        }
        stream.write_all(&received.to_le_bytes()).unwrap();
    });

    let (client_in, server_out) = io::pipe().unwrap();
    let (server_in, client_out) = io::pipe().unwrap();
    let srv = thread::spawn(move || {
        let _ = super::super::serve(server_in, server_out);
    });
    let conn = Arc::new(Connection::over(client_in, client_out).unwrap());
    let (local_port, listeners) = bind_listeners(None, 0).unwrap();
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, "127.0.0.1", remote_port);

    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, local_port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(&payload).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut reply = [0u8; std::mem::size_of::<usize>()];
    stream.read_exact(&mut reply).unwrap();
    assert_eq!(usize::from_le_bytes(reply), expected);

    stop_listeners(&stopped, &active, &conn, &addrs);
    drop(conn);
    let _ = srv.join();
    let _ = backend_thread.join();
}

/// 远端提前关闭写半部（TCP 半关闭）后，客户端继续上传超过 `wire::WINDOW` 的数据不应死锁。
#[test]
fn half_closed_remote_allows_large_upload_without_deadlock() {
    let payload = vec![0xa5u8; 512 << 10];
    let expected = payload.len();
    let backend = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let remote_port = backend.local_addr().unwrap().port();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let backend_thread = thread::spawn(move || {
        let (mut stream, _) = backend.accept().unwrap();
        // 立刻关闭远端写半部，同时继续读取客户端全部上传。
        stream.shutdown(Shutdown::Write).unwrap();
        let mut received = 0usize;
        let mut buf = vec![0u8; 64 << 10];
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
            received += n;
        }
        let _ = done_tx.send(received);
    });

    let (client_in, server_out) = io::pipe().unwrap();
    let (server_in, client_out) = io::pipe().unwrap();
    let srv = thread::spawn(move || {
        let _ = super::super::serve(server_in, server_out);
    });
    let conn = Arc::new(Connection::over(client_in, client_out).unwrap());
    let (local_port, listeners) = bind_listeners(None, 0).unwrap();
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, "127.0.0.1", remote_port);

    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, local_port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    // 确认远端写半部已关闭（收到 0-byte CHUNK -> shutdown Write）。
    let mut eof = [0u8; 1];
    assert_eq!(stream.read(&mut eof).unwrap(), 0);
    // 半关闭后再上传 512 KiB（大于 256 KiB 窗口），验证 CREDIT 仍能到达。
    stream.write_all(&payload).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    assert_eq!(
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        expected
    );

    stop_listeners(&stopped, &active, &conn, &addrs);
    drop(conn);
    let _ = srv.join();
    let _ = backend_thread.join();
}
