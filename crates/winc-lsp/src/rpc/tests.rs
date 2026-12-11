//! 对端的测试：以 `cat` 作为回显进程，覆盖消息往返、超限帧、退出码与关闭输入。

use std::process::Command;
use std::sync::mpsc;

use super::*;

/// 在时限内反复取出条目，直到收到 `Exited` 或超时，返回按到达顺序排列的全部条目。
fn collect(peer: &Peer, wakes: &mpsc::Receiver<()>) -> Vec<Incoming> {
    let mut items = Vec::new();
    while !matches!(items.last(), Some(Incoming::Exited(_))) {
        wakes
            .recv_timeout(Duration::from_secs(10))
            .expect("peer should report items");
        while peer.drain(8, &mut items) {}
    }
    items
}

/// 输出管道仍由其他进程持有时也能得到退出码。
#[cfg(unix)]
#[test]
fn exit_does_not_wait_for_inherited_stdout() {
    let mut command = Command::new("sh");
    command.args(["-c", "exit 7"]);
    let mut spawned = transport::local(Process::spawn(&mut command).unwrap()).unwrap();
    let (reader, held) = std::os::unix::net::UnixStream::pair().unwrap();
    spawned.stdout = Box::new(reader);
    let (wake, wakes) = mpsc::channel();
    let peer = Peer::start(Launch::Spawned(spawned), 16, move || {
        let _ = wake.send(());
    })
    .unwrap();
    assert_eq!(collect(&peer, &wakes), [Incoming::Exited(Ended::Code(7))]);
    drop(held);
}

/// 验证消息往返、超限的帧被跳过后连接继续可用，关闭输入后进程退出并报告退出码。
#[cfg(unix)]
#[test]
fn echo_round_trip_skips_oversized_frames_and_reports_exit() {
    let (wake, wakes) = mpsc::channel();
    let peer = Peer::start(Launch::Command(Command::new("cat")), 16, move || {
        let _ = wake.send(());
    })
    .unwrap();
    peer.send(r#"{"id":1}"#.to_owned());
    peer.send("x".repeat(100));
    peer.send(r#"{"id":2}"#.to_owned());
    peer.close();
    peer.send(r#"{"id":3}"#.to_owned());
    assert_eq!(
        collect(&peer, &wakes),
        [
            Incoming::Message(r#"{"id":1}"#.to_owned()),
            Incoming::Skipped(100),
            Incoming::Message(r#"{"id":2}"#.to_owned()),
            Incoming::Exited(Ended::Code(0)),
        ]
    );
}
