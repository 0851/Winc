//! 连接的登记与取用、界面线程的限制，以及 `ssh` 命令的组成。

use super::*;

#[test]
fn the_ssh_command_passes_the_program_as_one_quoted_word() {
    let target = Target::new("alice@devbox").unwrap();
    let command = ssh_command(
        &target,
        "/home/alice/.winc-server/it's here/winc-server",
        Ssh::default(),
    );
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(command.get_program(), "ssh");
    assert_eq!(
        args,
        [
            "-T",
            "-o",
            "RemoteCommand=none",
            "alice@devbox",
            "--",
            r"'/home/alice/.winc-server/it'\''s here/winc-server'",
        ]
    );
    // 端口由 `-p` 给出，主机参数中不含端口。
    let with_port = Target::new("alice@devbox:22022").unwrap();
    let command = ssh_command(&with_port, "server", Ssh::default());
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(args[3..], ["-p", "22022", "alice@devbox", "--", "'server'"]);
    // IPv6 地址作为主机参数时不带方括号。
    let ipv6 = Target::new("root@[2001:db8::1]:22022").unwrap();
    let command = ssh_command(&ipv6, "server", Ssh::default());
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(
        args[3..],
        ["-p", "22022", "root@2001:db8::1", "--", "'server'"]
    );
    // 不向用户提问的选项写在主机之前：主机之后的参数属于远端的命令。
    let options = Ssh {
        batch: true,
        keep_alive: true,
        connect_timeout: true,
        share: false,
    };
    let command = ssh_command(&target, "server", options);
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(
        args,
        [
            "-T",
            "-o",
            "RemoteCommand=none",
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=60",
            "-o",
            "ConnectTimeout=15",
            "alice@devbox",
            "--",
            "'server'"
        ]
    );
}

fn connected_session(name: &str) -> (Target, Session) {
    let target = Target::new(name).unwrap();
    let (requests, output) = io::pipe().unwrap();
    let (input, replies) = io::pipe().unwrap();
    thread::spawn(move || {
        let _ = serve(requests, replies);
    });
    register(target.clone(), Connection::over(input, output).unwrap());
    let session = Session::capture(&target).unwrap();
    (target, session)
}

/// 写入端被占用时仍按时返回，更换连接后旧会话不能再发起请求。
#[test]
fn queued_requests_expire_and_cannot_cross_a_reconnect() {
    let (target, session) = connected_session("limited-session");
    let connection = connection(&target).unwrap();
    connection.link.set_stalled(true);
    assert!(Session::capture(&target).is_none());
    connection.link.set_stalled(false);
    // 标准错误持续到达时，在处理下一帧前检查取消。
    let (send, receive) = mpsc::channel();
    let (token, _) = connection.link.reserve().unwrap();
    let mut stream = Running::new(Arc::clone(&connection), token, receive, None, None);
    for stream in [kind::STDERR, kind::STDOUT] {
        let payload = Writer::default().u8(stream).bytes(b"x").finish();
        send.send(Frame {
            kind: kind::CHUNK,
            id: token,
            payload,
        })
        .unwrap();
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&cancelled);
    stream.forward_stderr(move |_| signal.store(true, Ordering::Relaxed));
    let error = stream
        .read_cancellable(&mut [0], &|| cancelled.load(Ordering::Relaxed))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    drop(stream);
    let held = connection.link.output.lock().unwrap();
    let id = connection.link.waiting.lock().unwrap().next;
    let dir = crate::virtual_path(&target, b"/");
    let deadline = Instant::now() + Duration::from_millis(50);
    let mut running = session.spawn(&dir, Exec::new("unused"), deadline).unwrap();
    let error = running.read_cancellable(&mut [0], &|| false).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    drop(running);
    assert!(
        !connection
            .link
            .waiting
            .lock()
            .unwrap()
            .replies
            .contains_key(&id)
    );
    drop(held);
    let (_, replacement) = connected_session("limited-session");
    assert!(!session.current());
    assert!(replacement.current());
    let deadline = Instant::now() + Duration::from_secs(1);
    assert!(session.spawn(&dir, Exec::new("unused"), deadline).is_err());
    disconnect(&target);
}

/// 同一文件在本机和远端均受目录与大小限制，替换时保留权限。
#[cfg(unix)]
#[test]
fn scoped_transfers_reject_escapes_and_oversized_replacements() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (target, session) = connected_session("scoped-files");
    let base = std::env::temp_dir().join(format!("winc-scoped-{}", std::process::id()));
    let dir = base.join("work");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("test");
    let outside = base.join("other");
    std::fs::write(&outside, b"safe").unwrap();
    symlink(&outside, dir.join("link")).unwrap();
    for remote in [false, true] {
        std::fs::write(&file, b"large").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o750)).unwrap();
        let root = if remote {
            crate::virtual_path(&target, &crate::host_path::wire(&dir))
        } else {
            dir.clone()
        };
        let access = crate::fs::FileAccess {
            root: Some(&root),
            limit: 4,
            session: remote.then_some(&session),
            deadline: Instant::now() + Duration::from_secs(3),
            cancelled: &|| false,
        };
        let path = root.join("test");
        for data in [None, Some(b"new".as_slice())] {
            let kind = |path: &Path| access.transfer(path, data).unwrap_err().kind();
            assert_eq!(kind(&path), io::ErrorKind::FileTooLarge);
            assert_eq!(kind(&root.join("link")), io::ErrorKind::PermissionDenied);
            assert!(access.transfer(&root, data).is_err());
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"large");
        assert_eq!(std::fs::read(&outside).unwrap(), b"safe");
        std::fs::write(&file, b"old").unwrap();
        access.transfer(&path, Some(b"done")).unwrap();
        assert_eq!(access.transfer(&path, None).unwrap(), b"done");
        let mut version = None;
        access.transfer_checked(&path, None, &mut version).unwrap();
        std::fs::write(&file, b"new").unwrap();
        let conflict = access.transfer_checked(&path, Some(b"lost"), &mut version);
        assert_eq!(conflict.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        access.transfer_checked(&path, None, &mut version).unwrap();
        for value in [b"next", b"done"] {
            access
                .transfer_checked(&path, Some(value), &mut version)
                .unwrap();
        }
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }
    disconnect(&target);
    std::fs::remove_dir_all(base).unwrap();
}

/// 读取配置的命令有时限：没有结束的进程被结束，按读不到处理。
#[cfg(unix)]
#[test]
fn a_command_that_outlives_its_limit_is_stopped() {
    let sh = |script: &str| {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]).stdin(Stdio::null());
        command
    };
    let limit = Duration::from_secs(5);
    assert_eq!(output_within(&mut sh("echo hi"), limit).unwrap(), b"hi\n");
    assert_eq!(output_within(&mut sh("echo hi; exit 3"), limit), None);
    let started = Instant::now();
    let brief = Duration::from_millis(100);
    assert_eq!(output_within(&mut sh("exec sleep 30"), brief), None);
    assert!(started.elapsed() < limit);
}
