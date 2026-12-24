//! 远端终端里的本机地址：打开 `http://localhost:5173` 这类链接时，先把远端的端口转发到本机，
//! 再在浏览器中打开本机的地址。远端的开发服务器只监听远端的回环地址，直接打开会连到本机。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use winc_backend::Target;
use winc_backend::remote::{self, ForwardOwner};
use winc_config::ForwardPort;
use winc_i18n::t;

use crate::app::{App, NoticeKind, UserEvent};
use crate::system;

/// 同时在途的自动端口探活任务上限，避免高频日志同时发起大量远端探测。
const MAX_AUTO_PROBES_INFLIGHT: usize = 4;

static AUTO_PROBES_INFLIGHT: AtomicUsize = AtomicUsize::new(0);

struct InflightGuard;

impl InflightGuard {
    fn try_acquire() -> Option<Self> {
        let mut cur = AUTO_PROBES_INFLIGHT.load(Ordering::Relaxed);
        while cur < MAX_AUTO_PROBES_INFLIGHT {
            match AUTO_PROBES_INFLIGHT.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(InflightGuard),
                Err(actual) => cur = actual,
            }
        }
        None
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        AUTO_PROBES_INFLIGHT.fetch_sub(1, Ordering::Release);
    }
}

/// 指向本机回环地址的网址：`http://localhost:5173/a?b`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Loopback {
    /// `http` 或 `https`。
    scheme: String,
    /// 网址中的主机：`localhost`、`127.0.0.1`、`0.0.0.0`、`::1` 或 `::`（不带方括号）。
    host: String,
    /// 端口；网址没有写时按协议取 80 或 443。
    port: u16,
    /// 端口之后的部分（路径、查询和片段），可以为空。
    rest: String,
}

impl Loopback {
    /// 认出指向本机回环地址的 `http`、`https` 网址；其他网址返回 `None`。
    pub(crate) fn parse(url: &str) -> Option<Loopback> {
        let (scheme, rest) = url.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        let default = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, rest) = rest.split_at(end);
        let (host, port) = match authority.strip_prefix('[') {
            Some(inner) => {
                let (host, after) = inner.split_once(']')?;
                (host, after)
            }
            None => authority
                .split_once(':')
                .map_or((authority, ""), |(host, port)| (host, port)),
        };
        let port = match port.strip_prefix(':').unwrap_or(port) {
            "" => default,
            port => port.parse().ok().filter(|&p| p > 0)?,
        };
        let host = host.to_ascii_lowercase();
        remote::is_loopback(&host).then(|| Loopback {
            scheme,
            host,
            port,
            rest: rest.to_owned(),
        })
    }

    /// 转发到本机端口 `local` 之后，浏览器打开的地址：主机不变，监听所有地址的写成
    /// `localhost`。
    fn local_url(&self, local: u16) -> String {
        let host = match self.host.as_str() {
            "0.0.0.0" | "::" => "localhost",
            "::1" => "[::1]",
            host => host,
        };
        format!("{}://{host}:{local}{}", self.scheme, self.rest)
    }
}

/// 为什么转发。
#[derive(Debug)]
pub(crate) enum PortJob {
    /// 打开远端终端里的网址。
    Open(Loopback),
    /// 远端终端日志中自动识别到监听地址，绑定到终端租约 `owner`。
    Auto {
        host: String,
        port: u16,
        owner: ForwardOwner,
    },
    /// 用户要求转发：远端的主机、端口和指定的本机端口。
    Manual(ForwardPort),
    /// 连上主机后恢复记住的转发。
    Restore(ForwardPort),
}

/// 一次转发的结果，交回界面线程处理。
#[derive(Debug)]
pub(crate) struct Forwarded {
    target: Target,
    job: PortJob,
    /// 本机的端口，或失败的原因。
    local: std::io::Result<u16>,
    /// 仅对 `PortJob::Auto` 有意义：本次是否新建了转发（复用已有转发时为假，不重复提示）。
    created: bool,
}

/// 后台异步回收已停服务的自动转发结果，交回界面线程清除冷却以便下次重建。
#[derive(Debug)]
pub(crate) struct Pruned {
    owner: ForwardOwner,
    ports: Vec<(String, u16)>,
}

impl App {
    /// 打开远端终端里的网址 `url`：指向回环地址时先在后台把端口从 `target` 转发到本机，完成后
    /// 打开本机的地址（[`App::port_forwarded`]），返回真。其他网址返回假，由调用方直接打开。
    pub(in crate::app) fn open_remote_url(&mut self, target: Target, url: &str) -> bool {
        let Some(url) = Loopback::parse(url) else {
            return false;
        };
        self.start_forward(target, PortJob::Open(url));
        true
    }

    /// 终端输出日志中识别到远端回环监听地址：在配置启用、未忽略且通过冷却与并发限流时，
    /// 后台静默探活并建立 `Origin::Auto` 转发。
    pub(in crate::app) fn terminal_port_detected(&mut self, id: u16, host: String, port: u16) {
        if self.config.remote_auto_forward_ports == Some(false)
            || port == 0
            || !remote::is_loopback(&host)
            || self.config.remote_auto_forward_ignore_ports.contains(&port)
        {
            return;
        }
        let now = Instant::now();
        let Some((target, owner)) = self.terminal.by_id(id).and_then(|tab| {
            let target = tab.remote_target.clone()?;
            if !remote::is_connected(&target) {
                return None;
            }
            if !tab.should_probe_auto_port(port, now) {
                return None;
            }
            Some((target, tab.forward_lease.owner()))
        }) else {
            return;
        };
        let Some(guard) = InflightGuard::try_acquire() else {
            // 并发探活达到上限时清除刚记下的冷却，待后续输出再次尝试。
            if let Some(tab) = self.terminal.by_id(id) {
                tab.clear_auto_port_cooldown(port);
            }
            return;
        };
        self.start_auto_forward(target, host, port, owner, guard);
    }

    /// 命令结束后异步探测并回收该终端持有的已停服务自动转发，确保下次重启服务可立即重建。
    pub(in crate::app) fn prune_terminal_auto_forwards(&mut self, id: u16) {
        let Some(owner) = self.terminal.by_id(id).and_then(|tab| {
            (tab.remote_target.is_some() && tab.forward_lease.is_used())
                .then(|| tab.forward_lease.owner())
        }) else {
            return;
        };
        let work = move || Pruned {
            owner,
            ports: remote::prune_auto_forwards(owner),
        };
        match self.link.proxy.clone() {
            Some(proxy) => winc_editor::background::spawn_blocking(move || {
                let pruned = work();
                if !pruned.ports.is_empty() {
                    let _ = proxy.send_event(UserEvent::AutoPortsPruned(Box::new(pruned)));
                }
            }),
            None => {
                let pruned = remote::allow_blocking(work);
                if !pruned.ports.is_empty() {
                    self.auto_ports_pruned(pruned);
                }
            }
        }
    }

    /// 回收完成后清除对应终端上这些端口的冷却记录，保证同一端口下次启动时立即重建映射。
    pub(in crate::app) fn auto_ports_pruned(&mut self, pruned: Pruned) {
        self.terminal.for_each_pane_mut(|tab| {
            if tab.forward_lease.owner() == pruned.owner {
                for &(_, port) in &pruned.ports {
                    tab.clear_auto_port_cooldown(port);
                }
            }
        });
        self.request_redraw();
    }

    fn start_auto_forward(
        &mut self,
        target: Target,
        host: String,
        port: u16,
        owner: ForwardOwner,
        guard: InflightGuard,
    ) {
        let job = PortJob::Auto { host, port, owner };
        let work = move || {
            let _guard = guard;
            let PortJob::Auto {
                ref host,
                port,
                owner,
            } = job
            else {
                unreachable!();
            };
            let (local, created) = match remote::forward_auto(&target, host, port, owner) {
                Ok(auto) => (Ok(auto.local), auto.created),
                Err(error) => (Err(error), false),
            };
            Forwarded {
                target,
                job,
                local,
                created,
            }
        };
        match self.link.proxy.clone() {
            Some(proxy) => winc_editor::background::spawn_blocking(move || {
                let _ = proxy.send_event(UserEvent::PortForwarded(Box::new(work())));
            }),
            None => {
                let done = remote::allow_blocking(work);
                self.port_forwarded(done);
            }
        }
    }

    /// 在后台把 `target` 上的端口转发到本机，完成后交给 [`App::port_forwarded`]。
    pub(in crate::app) fn start_forward(&mut self, target: Target, job: PortJob) {
        debug_assert!(
            !matches!(job, PortJob::Auto { .. }),
            "auto forwards must go through start_auto_forward"
        );
        let work = move || {
            let local = match &job {
                PortJob::Open(url) => remote::forward_port(&target, &url.host, url.port),
                PortJob::Auto { .. } => {
                    unreachable!("auto forwards must go through start_auto_forward")
                }
                PortJob::Manual(port) | PortJob::Restore(port) => {
                    remote::forward_manual(&target, &port.host, port.port, port.local)
                }
            };
            Forwarded {
                target,
                job,
                local,
                created: true,
            }
        };
        match self.link.proxy.clone() {
            Some(proxy) => winc_editor::background::spawn_blocking(move || {
                let _ = proxy.send_event(UserEvent::PortForwarded(Box::new(work())));
            }),
            None => {
                let done = remote::allow_blocking(work);
                self.port_forwarded(done);
            }
        }
    }

    /// 端口转发完成。打开网址的转发打开本机的地址，本机的端口与远端不同时说明一声，失败时报告
    /// 原因，远端没有服务在监听时直接说明。自动转发仅在新建时轻提示本机端口，不打开浏览器。
    /// 其他转发见 [`App::manual_forwarded`]。
    pub(in crate::app) fn port_forwarded(&mut self, done: Forwarded) {
        let Forwarded {
            target,
            job,
            local,
            created,
        } = done;
        let url = match job {
            PortJob::Open(url) => url,
            PortJob::Auto { port, .. } => {
                if let Ok(local) = local
                    && created
                {
                    let message = t!(
                        "terminal-port-auto-forwarded",
                        host = target.display_name(),
                        remote = port.to_string(),
                        local = local.to_string()
                    );
                    self.flash(message);
                    self.request_redraw();
                }
                return;
            }
            PortJob::Manual(port) => return self.manual_forwarded(target, port, true, local),
            PortJob::Restore(port) => return self.manual_forwarded(target, port, false, local),
        };
        let (host, remote) = (target.as_str(), url.port.to_string());
        match local {
            Ok(local) => {
                if local != url.port {
                    let message = t!(
                        "terminal-port-forwarded",
                        host = host,
                        remote = remote.as_str(),
                        local = local.to_string()
                    );
                    self.flash(message);
                }
                if let Err(error) = system::open_url(&url.local_url(local)) {
                    let error = error.to_string();
                    let message = t!("terminal-link-open-failed", error = error);
                    self.notify(NoticeKind::Error, message);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                let message = t!("terminal-port-not-listening", host = host, remote = remote);
                self.notify(NoticeKind::Error, message);
            }
            Err(error) => {
                let message = t!(
                    "terminal-port-forward-failed",
                    host = host,
                    remote = remote.as_str(),
                    error = error.to_string()
                );
                self.notify(NoticeKind::Error, message);
            }
        }
        self.request_redraw();
    }
}

#[cfg(test)]
mod tests;
