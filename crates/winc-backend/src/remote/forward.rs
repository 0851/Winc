//! 端口转发：把远端主机上本机回环地址（或远端可达主机）的一个端口转发到本机，供浏览器打开
//! 远端终端里启动的开发服务器。
//!
//! 本机直接监听回环地址（IPv4 与 IPv6），每条接入的 TCP 连接经已建立的 `winc-server`
//! 多路复用帧通道（[`kind::CONNECT`]）转发到远端，每条连接独立双向流控与 TCP 半关闭，
//! 不依赖 `ssh -L`（避免 Windows OpenSSH `-L` 在 HTTP/1.1 Keep-Alive 与流式连接下的挂死
//! 与句柄滞留，也不必另起 `ssh -N` 子进程）。

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::wire::{self, Reader, Writer, kind};
use super::{Connection, Exec, connection};
use crate::Target;

/// 在远端查询监听的地址等待的最长时间（10 秒）：每个地址最多 3 秒，另加一次往返。
const LISTENING: Duration = Duration::from_secs(10);

/// 自动识别端口探活等待的最长时间（3 秒），避免无效日志长时间占用后台线程。
const AUTO_LISTENING: Duration = Duration::from_secs(3);

/// 已销毁终端租约记录的上限，防止探活期间终端关闭产生孤儿转发。
const MAX_REVOKED_OWNERS: usize = 1024;

/// 服务进程的 `listening` 查询在各地址上都没有程序监听时的退出码。
const NOT_LISTENING: i32 = 3;

/// 接受本机连接失败之后再试之前等待的时间（100 毫秒）。
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// 查看本机端口是否已被占用时，连接每个地址等待的最长时间（50 毫秒）：有程序监听时立即连上，
/// Windows 上没有程序监听时要等满。
const PROBE: Duration = Duration::from_millis(50);

/// 单次从本机连接读取的缓冲区大小（64 KiB）。
const READ_CHUNK: usize = 64 << 10;

/// 网址中可以写的回环地址：远端一侧是这些主机时，先查出有程序监听的地址。
const LOOPBACK: [&str; 5] = ["localhost", "127.0.0.1", "0.0.0.0", "::1", "::"];

/// `host` 是否是网址中可以写的回环地址（不带方括号）。
pub fn is_loopback(host: &str) -> bool {
    LOOPBACK.contains(&host)
}

/// 持有自动转发租约的终端标识，在进程内全局唯一。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ForwardOwner(pub u64);

impl ForwardOwner {
    /// 分配一个新的进程内唯一租约标识。
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        ForwardOwner(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// 一次自动转发的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoForward {
    /// 本机的监听端口。
    pub local: u16,
    /// 本次是否新建了转发；为假表示复用了已有的转发。
    pub created: bool,
}

/// 转发从哪里来。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// 远端终端输出日志中自动识别到监听端口时建立。
    Auto,
    /// 打开远端终端里指向回环地址的网址时建立。
    Link,
    /// 用户指定了要转发的端口。
    Manual,
}

/// 一个已建立的转发，供列出（见 [`port_forwards`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortForward {
    /// 远端一侧的主机：回环地址，或远端主机能连到的其他主机。
    pub host: String,
    /// 远端一侧的端口。
    pub port: u16,
    /// 本机的端口，只监听回环地址。
    pub local: u16,
    /// 从哪里来。
    pub origin: Origin,
}

/// 上传流控额度与关闭标志（同锁保护，避免条件变量丢唤醒）。
type UploadCredit = Arc<(Mutex<(usize, bool)>, Condvar)>;
type ActiveTunnels = Arc<Mutex<Vec<(u32, UploadCredit)>>>;

/// 一个已建立的转发。
struct Forward {
    target: Target,
    /// 远端一侧的主机和端口，按建立时给出的写法。
    remote: (String, u16),
    /// 本机的端口。
    local: u16,
    /// 从哪里来：优先级 `Manual > Link > Auto`。
    origin: Origin,
    /// 自动转发的租约持有者（终端）；`Origin::Auto` 升级为 `Link`/`Manual` 后清空。
    owners: Vec<ForwardOwner>,
    /// 单调递增的租约代次：`forward_auto` 复用时推进，用于防止过期的 `prune_auto_forwards` 误删刚重启服务的映射。
    generation: u64,
    /// 停止标志：置真后各监听线程与活跃隧道立即退出。
    stopped: Arc<AtomicBool>,
    /// 本机监听的地址（IPv4 与可选的 IPv6）：停止时各连一次以唤醒 `accept`。
    addrs: Vec<SocketAddr>,
    /// 所属远端连接及当前活跃的隧道请求号：停止转发时立刻取消所有在途长连接。
    conn: Arc<Connection>,
    active: ActiveTunnels,
}

/// 进程中已建立的转发。
static FORWARDS: Mutex<Vec<Forward>> = Mutex::new(Vec::new());

/// 正在建立转发时持有：同一个端口连点两次时，第二次等第一次建好后沿用，不另选端口。
static ESTABLISHING: Mutex<()> = Mutex::new(());

/// 已关闭或退出终端的租约集合，防止后台探活返回时终端已销毁而插入孤儿转发。
static REVOKED_OWNERS: Mutex<VecDeque<ForwardOwner>> = Mutex::new(VecDeque::new());

fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// 两个远端地址是否指代同一回环端口：`0.0.0.0`、`localhost`、`127.0.0.1`、`::`、`::1` 互为等价别名。
fn same_loopback_remote(existing: &(String, u16), host: &str, port: u16) -> bool {
    existing.1 == port
        && (existing.0 == host || (is_loopback(&existing.0) && is_loopback(host)))
}

/// 在持锁状态下复用已有转发；命中 `Origin::Auto` 时追加 `owner` 并推进租约代次。
fn reuse_auto_forward(
    forwards: &mut [Forward],
    target: &Target,
    host: &str,
    port: u16,
    owner: ForwardOwner,
) -> Option<AutoForward> {
    let found = forwards
        .iter_mut()
        .find(|f| f.target == *target && same_loopback_remote(&f.remote, host, port))?;
    if found.origin == Origin::Auto {
        found.generation = next_generation();
        if !found.owners.contains(&owner) {
            found.owners.push(owner);
        }
    }
    Some(AutoForward {
        local: found.local,
        created: false,
    })
}

/// 在持有 `FORWARDS` 锁的同一临界区内复检撤销状态并提交新建的自动转发，消除与 `release_auto_forwards` 的竞态。
fn commit_auto_forward(candidate: Forward, owner: ForwardOwner) -> io::Result<AutoForward> {
    let local = candidate.local;
    let rejected = {
        let mut forwards = lock();
        if is_revoked(owner) {
            Err(io::ErrorKind::Interrupted.into())
        } else if let Some(reused) = reuse_auto_forward(
            &mut forwards,
            &candidate.target,
            &candidate.remote.0,
            candidate.remote.1,
            owner,
        ) {
            Ok(reused)
        } else {
            forwards.push(candidate);
            return Ok(AutoForward {
                local,
                created: true,
            });
        }
    };
    release(candidate);
    rejected
}

fn revoke_owner(owner: ForwardOwner) {
    let mut revoked = REVOKED_OWNERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !revoked.contains(&owner) {
        if revoked.len() >= MAX_REVOKED_OWNERS {
            revoked.pop_front();
        }
        revoked.push_back(owner);
    }
}

fn is_revoked(owner: ForwardOwner) -> bool {
    REVOKED_OWNERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&owner)
}

/// 把 `target` 上回环地址 `host`（`localhost`、`127.0.0.1`、`0.0.0.0`、`::1`、`::`）的端口
/// `port` 转发到本机，返回本机的端口：端口空闲时与远端相同，否则另选一个空闲的端口。同一个
/// 端口已经转发过时沿用。
///
/// 会等待远端监听查询，不能在界面线程上调用。
///
/// # Errors
///
/// 没有到 `target` 的连接时返回连接的错误；远端没有程序在这个端口上监听时返回
/// [`io::ErrorKind::ConnectionRefused`]；本机无法绑定端口时返回对应的 `io::Error`。
pub fn forward_port(target: &Target, host: &str, port: u16) -> io::Result<u16> {
    forward(target, (host, port, None, Origin::Link))
}

/// 自动把 `target` 上回环地址 `host` 的端口 `port` 转发到本机，并把转发绑定到终端租约 `owner`。
///
/// 若该端口已存在转发（含同一端口的其他回环别名），则零网络请求直接复用（同为 `Origin::Auto`
/// 时追加 `owner` 引用计数并推进租约代次）；否则在无锁状态下探测远端监听，仅当远端确有程序
/// 监听且 `owner` 尚未销毁时绑定本机端口。
///
/// # Errors
///
/// 远端未监听返回 [`io::ErrorKind::ConnectionRefused`]；探活期间终端已关闭返回
/// [`io::ErrorKind::Interrupted`]；其余同 [`forward_port`]。
pub fn forward_auto(
    target: &Target,
    host: &str,
    port: u16,
    owner: ForwardOwner,
) -> io::Result<AutoForward> {
    // 快速路径：在持有 FORWARDS 锁的同一临界区内校验撤销状态并复用已有转发，不走远端探测。
    {
        let mut forwards = lock();
        if is_revoked(owner) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(reused) = reuse_auto_forward(&mut forwards, target, host, port, owner) {
            return Ok(reused);
        }
    }

    let conn = connection(target)?;
    // 无锁探测远端监听，避免多个自动探活串行阻塞手动或链接转发。
    let address = listening_with(target, host, port, AUTO_LISTENING)?;

    let _establishing = ESTABLISHING.lock().unwrap_or_else(PoisonError::into_inner);
    {
        let mut forwards = lock();
        if is_revoked(owner) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(reused) = reuse_auto_forward(&mut forwards, target, host, port, owner) {
            return Ok(reused);
        }
    }
    let (local, listeners) = bind_listeners(None, port)?;
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, &address, port);
    let candidate = Forward {
        target: target.clone(),
        remote: (host.to_owned(), port),
        local,
        origin: Origin::Auto,
        owners: vec![owner],
        generation: next_generation(),
        stopped,
        addrs,
        conn,
        active,
    };
    commit_auto_forward(candidate, owner)
}

/// 按用户的指定把 `target` 上 `host` 的端口 `port` 转发到本机，返回本机的端口。`host` 可以是
/// 回环地址，也可以是远端主机能连到的其他主机。
///
/// `local` 为 `None` 时本机的端口与远端相同，被占用时另选一个，指定了端口时只用它。回环地址
/// 上暂时没有程序监听时照样转发，服务稍后启动即可连上。同一个端口已经转发过时沿用，指定的本机
/// 端口与已有的不同时先停止已有的转发。其余同 [`forward_port`]。
///
/// # Errors
///
/// 指定的本机端口被占用时返回 [`io::ErrorKind::AddrInUse`]，其余同 [`forward_port`]，远端
/// 没有程序监听不算错误。
pub fn forward_manual(
    target: &Target,
    host: &str,
    port: u16,
    local: Option<u16>,
) -> io::Result<u16> {
    forward(target, (host, port, local, Origin::Manual))
}

/// 建立转发：`request` 是远端的主机、端口，指定的本机端口和来源。
fn forward(
    target: &Target,
    (host, port, wanted, origin): (&str, u16, Option<u16>, Origin),
) -> io::Result<u16> {
    let conn = connection(target)?;
    let _establishing = ESTABLISHING.lock().unwrap_or_else(PoisonError::into_inner);
    let remote = (host.to_owned(), port);
    let replaced = {
        let mut forwards = lock();
        let index = forwards.iter().position(|f| {
            f.target == *target
                && (f.remote == remote
                    || (f.origin == Origin::Auto && same_loopback_remote(&f.remote, host, port)))
        });
        match index {
            Some(i) if wanted.is_none_or(|local| local == forwards[i].local) => {
                let found = &mut forwards[i];
                match origin {
                    Origin::Manual => {
                        found.remote = remote;
                        found.origin = Origin::Manual;
                        found.owners.clear();
                    }
                    Origin::Link if found.origin == Origin::Auto => {
                        found.remote = remote;
                        found.origin = Origin::Link;
                        found.owners.clear();
                    }
                    _ => {}
                }
                return Ok(found.local);
            }
            Some(i) => Some(forwards.remove(i)),
            None => None,
        }
    };
    if let Some(replaced) = replaced {
        release(replaced);
    }
    let address = match origin {
        Origin::Auto | Origin::Link => listening(target, host, port)?,
        Origin::Manual if !is_loopback(host) => host.to_owned(),
        // 暂时没有程序监听，或查不出来：连接时交由远端解析。
        Origin::Manual => listening(target, host, port).unwrap_or_else(|_| match host {
            "0.0.0.0" | "::" => "localhost".to_owned(),
            host => host.to_owned(),
        }),
    };
    let (local, listeners) = bind_listeners(wanted, port)?;
    let (addrs, stopped, active) = spawn_listeners(listeners, &conn, &address, port);
    lock().push(Forward {
        target: target.clone(),
        remote,
        local,
        origin,
        owners: Vec::new(),
        generation: next_generation(),
        stopped,
        addrs,
        conn,
        active,
    });
    Ok(local)
}

/// 释放终端租约 `owner` 持有的自动转发（终端关闭、退出、崩溃或窗口关闭时调用）。
///
/// 会将 `owner` 记为已撤销以防止在途探活写入孤儿转发；引用计数归零的自动转发在后台立即停止。
/// 返回本次被回收的 `(目标主机, 远端主机, 远端端口)`。
pub fn release_auto_forwards(owner: ForwardOwner) -> Vec<(Target, String, u16)> {
    revoke_owner(owner);
    let mut forwards = lock();
    let mut stopped = Vec::new();
    let mut kept = Vec::with_capacity(forwards.len());
    for mut forward in std::mem::take(&mut *forwards) {
        if forward.origin == Origin::Auto {
            forward.owners.retain(|&o| o != owner);
            if forward.owners.is_empty() {
                forward.stopped.store(true, Ordering::Relaxed);
                stopped.push(forward);
                continue;
            }
        }
        kept.push(forward);
    }
    *forwards = kept;
    drop(forwards);
    if stopped.is_empty() {
        return Vec::new();
    }
    let released = stopped
        .iter()
        .map(|f| (f.target.clone(), f.remote.0.clone(), f.remote.1))
        .collect();
    thread::spawn(move || {
        for forward in stopped {
            release(forward);
        }
    });
    released
}

/// 探测并回收 `owner` 所持有、但远端已经停止监听的自动转发（例如终端内按 `Ctrl+C` 停止服务）。
///
/// 不撤销 `owner`，保证同一终端后续再次启动同端口服务时可以立即重建；当 `owner` 没有自动
/// 转发时零网络请求直接返回。回收前核对租约代次未变化，防止探活期间用户快速重启服务后
/// 新续约的映射被过期结果误删。返回实际被回收的 `(远端主机, 远端端口)`。
///
/// 会等待远端监听查询，不能在界面线程上调用。
pub fn prune_auto_forwards(owner: ForwardOwner) -> Vec<(String, u16)> {
    let candidates: Vec<(Target, String, u16, u64)> = {
        let forwards = lock();
        forwards
            .iter()
            .filter(|f| f.origin == Origin::Auto && f.owners.contains(&owner))
            .map(|f| {
                (
                    f.target.clone(),
                    f.remote.0.clone(),
                    f.remote.1,
                    f.generation,
                )
            })
            .collect()
    };
    if candidates.is_empty() {
        return Vec::new();
    }
    let mut dead = Vec::new();
    for (target, host, port, generation) in candidates {
        match listening_with(&target, &host, port, AUTO_LISTENING) {
            Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
                dead.push((target, host, port, generation));
            }
            _ => {}
        }
    }
    if dead.is_empty() {
        return Vec::new();
    }
    apply_pruned_auto_forwards(owner, &dead)
}

/// 在持锁状态下按 `(target, host, port, generation)` 回收已失活的自动转发。
fn apply_pruned_auto_forwards(
    owner: ForwardOwner,
    dead: &[(Target, String, u16, u64)],
) -> Vec<(String, u16)> {
    let mut stopped = Vec::new();
    let mut pruned = Vec::new();
    {
        let mut forwards = lock();
        let mut kept = Vec::with_capacity(forwards.len());
        for mut forward in std::mem::take(&mut *forwards) {
            if forward.origin == Origin::Auto
                && dead.iter().any(|(t, h, p, g)| {
                    *t == forward.target
                        && *h == forward.remote.0
                        && *p == forward.remote.1
                        && *g == forward.generation
                })
            {
                forward.owners.retain(|&o| o != owner);
                pruned.push((forward.remote.0.clone(), forward.remote.1));
                if forward.owners.is_empty() {
                    forward.stopped.store(true, Ordering::Relaxed);
                    stopped.push(forward);
                    continue;
                }
            }
            kept.push(forward);
        }
        *forwards = kept;
    }
    if !stopped.is_empty() {
        thread::spawn(move || {
            for forward in stopped {
                release(forward);
            }
        });
    }
    pruned
}

/// 列出到 `target` 的连接上已建立的转发，按建立的先后排列。只查看本进程中的记录，不等待网络。
pub fn port_forwards(target: &Target) -> Vec<PortForward> {
    let forwards = lock();
    (forwards.iter())
        .filter(|f| f.target == *target)
        .map(|f| PortForward {
            host: f.remote.0.clone(),
            port: f.remote.1,
            local: f.local,
            origin: f.origin,
        })
        .collect()
}

/// 停止 `target` 上 `host` 的端口 `port` 的转发，连接保留，返回是否有这个转发。撤下转发在后台
/// 进行，不在调用的线程上等待。
pub fn stop_port_forward(target: &Target, host: &str, port: u16) -> bool {
    let remote = (host.to_owned(), port);
    let Some(forward) = take(&mut lock(), target, &remote) else {
        return false;
    };
    thread::spawn(move || release(forward));
    true
}

/// 从 `forwards` 中取出 `target` 上远端为 `remote` 的转发。
fn take(forwards: &mut Vec<Forward>, target: &Target, remote: &(String, u16)) -> Option<Forward> {
    let index = (forwards.iter()).position(|f| f.target == *target && f.remote == *remote)?;
    Some(forwards.remove(index))
}

/// 连接 `target` 的 IPv4 回环地址上的端口 `port`，返回经隧道与它相通的本机套接字。
///
/// 不查询端口是否有程序监听，也不保留本机的监听端口：远端的程序只收到这一条连接。没有程序监听
/// 时套接字随即关闭。
///
/// # Errors
///
/// 没有到 `target` 的连接，或本机无法建立套接字时返回错误。
pub fn open_port(target: &Target, port: u16) -> io::Result<TcpStream> {
    let conn = connection(target)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let near = TcpStream::connect(listener.local_addr()?)?;
    let own = near.local_addr()?;
    // 只接受上面建立的连接，其他程序抢先连入的丢弃。
    let far = loop {
        let (stream, peer) = listener.accept()?;
        if peer == own {
            break stream;
        }
    };
    far.set_nodelay(true)?;
    thread::spawn(move || {
        let (stopped, active) = Default::default();
        tunnel(conn, far, "127.0.0.1", port, stopped, active);
    });
    Ok(near)
}

/// 为一组本机监听套接字启动转发线程，返回它们的监听地址、停止标志与活跃隧道表。
fn spawn_listeners(
    listeners: Vec<TcpListener>,
    conn: &Arc<Connection>,
    address: &str,
    port: u16,
) -> (Vec<SocketAddr>, Arc<AtomicBool>, ActiveTunnels) {
    let addrs = listeners
        .iter()
        .filter_map(|l| l.local_addr().ok())
        .collect();
    let stopped = Arc::new(AtomicBool::new(false));
    let active = Arc::new(Mutex::new(Vec::new()));
    for listener in listeners {
        let conn = Arc::clone(conn);
        let address = address.to_owned();
        let stopped = Arc::clone(&stopped);
        let active = Arc::clone(&active);
        thread::spawn(move || accept_loop(listener, conn, address, port, stopped, active));
    }
    (addrs, stopped, active)
}

/// 撤下一个转发：置停止标志、取消活跃隧道并唤醒监听线程，释放本机端口。
fn release(forward: Forward) {
    stop_listeners(
        &forward.stopped,
        &forward.active,
        &forward.conn,
        &forward.addrs,
    );
}

/// 置停止标志、取消全部活跃隧道并唤醒各监听线程与上传流控等待。
fn stop_listeners(
    stopped: &AtomicBool,
    active: &ActiveTunnels,
    conn: &Connection,
    addrs: &[SocketAddr],
) {
    stopped.store(true, Ordering::Release);
    let tunnels = std::mem::take(&mut *active.lock().unwrap_or_else(PoisonError::into_inner));
    for (id, credit) in tunnels {
        let (lock, cvar) = &*credit;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.1 = true;
        cvar.notify_all();
        drop(state);
        let _ = conn.link.write(kind::CANCEL, id, &[]);
    }
    for &addr in addrs {
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(50));
    }
}

/// 在监听套接字上接受本机连接，每条连接在独立线程上经 `winc-server` 隧道转发。
fn accept_loop(
    listener: TcpListener,
    conn: Arc<Connection>,
    address: String,
    port: u16,
    stopped: Arc<AtomicBool>,
    active: ActiveTunnels,
) {
    loop {
        let accepted = listener.accept();
        if stopped.load(Ordering::Acquire) {
            break;
        }
        // 对端提前断开或描述符用尽时只有这一次失败，端口继续监听。稍等再试，避免连续失败时空转。
        let Ok((stream, _)) = accepted else {
            thread::sleep(ACCEPT_RETRY);
            continue;
        };
        let _ = stream.set_nodelay(true);
        let (conn, address, stopped, active) = (
            Arc::clone(&conn),
            address.clone(),
            Arc::clone(&stopped),
            Arc::clone(&active),
        );
        thread::spawn(move || tunnel(conn, stream, &address, port, stopped, active));
    }
}

/// 将单条本机 TCP 连接通过 `winc-server` 隧道双向转发到 `address:port`。
fn tunnel(
    conn: Arc<Connection>,
    mut stream: TcpStream,
    address: &str,
    port: u16,
    stopped: Arc<AtomicBool>,
    active: ActiveTunnels,
) {
    let payload = Writer::default()
        .bytes(address.as_bytes())
        .u32(u32::from(port))
        .finish();
    let Ok((id, replies)) = conn.link.send(kind::CONNECT, &payload) else {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    };
    let upload_credit: UploadCredit = Arc::new((Mutex::new((wire::WINDOW, false)), Condvar::new()));
    active
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((id, Arc::clone(&upload_credit)));
    let mut run = || {
        if stopped.load(Ordering::Acquire) {
            let _ = conn.link.write(kind::CANCEL, id, &[]);
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        let Ok(mut local_read) = stream.try_clone() else {
            let _ = conn.link.write(kind::CANCEL, id, &[]);
            return;
        };
        // Windows 上 `shutdown(Both)` 不一定唤醒阻塞中的 `recv`，设短超时以便及时感知退出。
        let _ = local_read.set_read_timeout(Some(Duration::from_millis(200)));
        let up_conn = Arc::clone(&conn);
        let up_stopped = Arc::clone(&stopped);
        let up_credit = Arc::clone(&upload_credit);
        let uploader = thread::spawn(move || {
            let closed = |credit: &UploadCredit| {
                up_stopped.load(Ordering::Acquire)
                    || credit.0.lock().unwrap_or_else(PoisonError::into_inner).1
            };
            let mut buf = vec![0u8; READ_CHUNK];
            loop {
                let allowed = {
                    let (lock, cvar) = &*up_credit;
                    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    while state.0 < wire::TUNNEL_UPLOAD_CHARGE
                        && !up_stopped.load(Ordering::Acquire)
                        && !state.1
                    {
                        state = cvar.wait(state).unwrap_or_else(PoisonError::into_inner);
                    }
                    if up_stopped.load(Ordering::Acquire) || state.1 {
                        break;
                    }
                    READ_CHUNK.min(state.0)
                };
                match local_read.read(&mut buf[..allowed]) {
                    Ok(0) => {
                        let _ = up_conn.link.write(kind::INPUT_END, id, &[]);
                        break;
                    }
                    Ok(n) => {
                        let cost = n.max(wire::TUNNEL_UPLOAD_CHARGE);
                        let is_closed = {
                            let mut state =
                                up_credit.0.lock().unwrap_or_else(PoisonError::into_inner);
                            state.0 = state.0.saturating_sub(cost);
                            state.1
                        };
                        if up_stopped.load(Ordering::Acquire)
                            || is_closed
                            || up_conn.link.write(kind::INPUT, id, &buf[..n]).is_err()
                        {
                            let _ = up_conn.link.write(kind::CANCEL, id, &[]);
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        if closed(&up_credit) {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = up_conn.link.write(kind::CANCEL, id, &[]);
                        break;
                    }
                }
            }
        });

        let mut taken = 0usize;
        let mut clean_eof = false;
        while let Ok(frame) = replies.recv() {
            if stopped.load(Ordering::Acquire) {
                break;
            }
            match frame.kind {
                kind::CHUNK if frame.payload.is_empty() => {
                    // 远端关闭写半部，保留回复循环继续接收后续上传流控额度直至终结帧。
                    let _ = stream.shutdown(Shutdown::Write);
                }
                kind::CHUNK => {
                    if stream.write_all(&frame.payload).is_err() {
                        break;
                    }
                    taken += frame.payload.len();
                    if taken >= wire::WINDOW / 2 {
                        let credit = Writer::default().u32(taken as u32).finish();
                        if conn.link.write(kind::CREDIT, id, &credit).is_err() {
                            break;
                        }
                        taken = 0;
                    }
                }
                kind::CREDIT => {
                    let Ok(more) = Reader::new(&frame.payload).u32() else {
                        break;
                    };
                    let (lock, cvar) = &*upload_credit;
                    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    state.0 = state.0.saturating_add(more as usize);
                    cvar.notify_all();
                }
                kind::OK => {
                    clean_eof = true;
                    let _ = stream.shutdown(Shutdown::Write);
                    break;
                }
                _ => {
                    let _ = stream.shutdown(Shutdown::Both);
                    break;
                }
            }
        }
        {
            let (lock, cvar) = &*upload_credit;
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.1 = true;
            cvar.notify_all();
        }
        if !clean_eof {
            let _ = conn.link.write(kind::CANCEL, id, &[]);
            let _ = stream.shutdown(Shutdown::Both);
        }
        let _ = uploader.join();
    };
    run();
    active
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|(x, _)| *x != id);
}

/// 在 `target` 上查出有程序在端口 `port` 上监听的回环地址：网址的主机 `host` 是 `localhost`
/// 或监听所有地址（`0.0.0.0`、`::`）时，IPv4 和 IPv6 的回环地址都可能，依次查。
///
/// 远端的服务进程版本较旧、不认这条查询时，取第一个可能的地址。
///
/// # Errors
///
/// 都没有程序监听时返回 [`io::ErrorKind::ConnectionRefused`]；连接的错误原样返回。
fn listening(target: &Target, host: &str, port: u16) -> io::Result<String> {
    listening_with(target, host, port, LISTENING)
}

fn listening_with(target: &Target, host: &str, port: u16, timeout: Duration) -> io::Result<String> {
    let candidates: &[&str] = match host {
        "localhost" | "0.0.0.0" => &["127.0.0.1", "::1"],
        "::" => &["::1", "127.0.0.1"],
        host => &[host][..],
    };
    let exec = candidates.iter().fold(
        Exec::this_server().arg("listening").arg(port.to_string()),
        |exec, address| exec.arg(address),
    );
    let deadline = Instant::now() + timeout;
    let home = crate::virtual_path(target, b"/");
    let output = super::exec(&home, &exec, &|| Instant::now() >= deadline)?;
    let found = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    match output.code {
        Some(NOT_LISTENING) => Err(io::ErrorKind::ConnectionRefused.into()),
        // 旧版本的服务进程把不认得的参数当作普通的启动，什么也不输出。
        Some(0) if !found.is_empty() => Ok(found),
        _ => Ok(candidates[0].to_owned()),
    }
}

/// 停止全部转发：本程序退出时调用，释放全部本机监听端口。
pub fn stop_port_forwards() {
    stop_forwards(None);
}

/// 停止转发：`target` 为 `None` 时停止全部。
pub(super) fn stop_forwards(target: Option<&Target>) {
    let mut forwards = lock();
    let (stopped, kept) = std::mem::take(&mut *forwards)
        .into_iter()
        .partition(|f| target.is_none_or(|target| f.target == *target));
    *forwards = kept;
    drop(forwards);
    if stopped.is_empty() {
        return;
    }
    for forward in &stopped {
        forward.stopped.store(true, Ordering::Relaxed);
    }
    thread::spawn(move || {
        for forward in stopped {
            release(forward);
        }
    });
}

fn lock() -> std::sync::MutexGuard<'static, Vec<Forward>> {
    FORWARDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 绑定本机监听套接字：`wanted` 指定端口时只绑该端口，否则先试 `preferred`，被占用则由系统另选。
fn bind_listeners(wanted: Option<u16>, preferred: u16) -> io::Result<(u16, Vec<TcpListener>)> {
    if let Some(port) = wanted {
        return bind_pair(port);
    }
    bind_pair(preferred).or_else(|_| {
        (0..8)
            .find_map(|_| bind_pair(0).ok())
            .ok_or(io::ErrorKind::AddrInUse.into())
    })
}

/// 同时在 IPv4 与（可用的）IPv6 回环地址上绑定同一端口；IPv6 该端口已被占用时返回 `AddrInUse`。
///
/// 有程序在全部地址上监听该端口时，绑定回环地址仍可成功，并会接走发往它的连接，因此先试着连接：
/// 连得上就是已被占用。
fn bind_pair(port: u16) -> io::Result<(u16, Vec<TcpListener>)> {
    let used = |ip: IpAddr| TcpStream::connect_timeout(&(ip, port).into(), PROBE).is_ok();
    if port != 0 && (used(Ipv4Addr::LOCALHOST.into()) || used(Ipv6Addr::LOCALHOST.into())) {
        return Err(io::ErrorKind::AddrInUse.into());
    }
    let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = v4.local_addr()?.port();
    let mut listeners = vec![v4];
    match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
        Ok(v6) => listeners.push(v6),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => return Err(error),
        Err(_) => {}
    }
    Ok((port, listeners))
}

#[cfg(test)]
mod tests;
