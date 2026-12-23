//! `winc-watch` 进程的测试：报告目录中的变化，标准输入结束时退出，目录不存在时报错退出。

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// 等待一条消息的最长时间（秒）：通知由系统异步发送，负载高的测试机器上可能延迟数秒。
const WAIT: Duration = Duration::from_secs(20);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("winc-watch-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    winc_config::files::canonicalize(&dir).unwrap()
}

#[test]
fn reports_changes_and_exits_when_winc_goes_away() {
    let dir = scratch("reports");
    let mut child = Command::new(env!("CARGO_BIN_EXE_winc-watch"))
        .arg(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, messages) = mpsc::channel();
    std::thread::spawn(move || {
        for message in BufReader::new(stdout).split(0).map_while(Result::ok) {
            let _ = sender.send(message);
        }
    });
    assert_eq!(messages.recv_timeout(WAIT).unwrap(), b"S");

    let file = dir.join("新 文件.txt");
    std::fs::write(&file, "x").unwrap();
    // 路径按协议中的写法：Windows 上是 `/C:/…`。
    let want = [&b"P"[..], &winc_backend::host_path::wire(&file)].concat();
    while messages.recv_timeout(WAIT).unwrap() != want {}

    // 关闭标准输入等同于 winc 退出。
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn accepts_watch_commands_and_ignores_malformed_ones() {
    let dir = scratch("commands");
    let side = scratch("commands-side");
    let mut child = Command::new(env!("CARGO_BIN_EXE_winc-watch"))
        .arg(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, messages) = mpsc::channel();
    std::thread::spawn(move || {
        for message in BufReader::new(stdout).split(0).map_while(Result::ok) {
            let _ = sender.send(message);
        }
    });
    assert_eq!(messages.recv_timeout(WAIT).unwrap(), b"S");

    // 打开另一个目录的监视，并反复写文件直到收到它的通知（确认命令已生效）。
    let side_bytes = winc_backend::host_path::wire(&side);
    stdin
        .write_all(&[&b"W"[..], &side_bytes, &[0]].concat())
        .unwrap();
    let deadline = std::time::Instant::now() + WAIT;
    let mut received = false;
    for attempt in 0.. {
        if std::time::Instant::now() >= deadline {
            break;
        }
        let file = side.join(format!("new-{attempt}.txt"));
        std::fs::write(&file, "x").unwrap();
        match messages.recv_timeout(Duration::from_millis(100)) {
            Ok(message)
                if message.first() == Some(&b'P') && message[1..].starts_with(&side_bytes) =>
            {
                received = true;
                break;
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(error) => panic!("等待通知失败：{error}"),
        }
    }
    assert!(received, "未收到监视目录的通知");

    // 取消监视、未知类型、相对路径以及末尾被截断的命令都不应使进程退出。
    stdin
        .write_all(&[&b"U"[..], &side_bytes, &[0]].concat())
        .unwrap();
    stdin.write_all(b"X/tmp/ignored\0Wrelative\0").unwrap();
    let marker = dir.join("marker.txt");
    std::fs::write(&marker, "x").unwrap();
    let want = [&b"P"[..], &winc_backend::host_path::wire(&marker)].concat();
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        let message = messages.recv_timeout(WAIT).unwrap();
        if message == want {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "没有收到根目录的变化");
    }

    // 截断的命令没有结尾 NUL，读到 EOF 后进程正常退出。
    stdin.write_all(b"W/tmp/without-nul").unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&side);
}
