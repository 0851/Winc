//! `winc-watch` 的测试：判断通知要做的事，重新扫描请求的间隔，以及路径在消息中的往返。

use super::*;

use notify::event::{AccessKind, AccessMode, CreateKind, Flag};
use notify::{Error, ErrorKind, Event};

/// 收集发出的协议消息，替代直接写标准输出。
fn recorder() -> (Emit, Arc<Mutex<Vec<Vec<u8>>>>) {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&messages);
    let emit: Emit = Arc::new(move |message: &[u8]| {
        sink.lock().unwrap().push(message.to_vec());
    });
    (emit, messages)
}

fn recorded(messages: &Arc<Mutex<Vec<Vec<u8>>>>) -> Vec<Vec<u8>> {
    messages.lock().unwrap().clone()
}

#[test]
fn lost_notifications_and_errors_ask_for_a_rescan() {
    let lost = Event::new(EventKind::Other).set_flag(Flag::Rescan);
    assert_eq!(classify(&Ok(lost)), Outcome::Rescan);
    assert_eq!(classify(&Err(Error::generic("x"))), Outcome::Rescan);
}

#[test]
fn watch_limit_is_reported_as_a_limit() {
    assert_eq!(
        classify(&Err(Error::new(ErrorKind::MaxFilesWatch))),
        Outcome::Limit
    );
}

#[test]
fn access_events_report_nothing() {
    for kind in [
        AccessKind::Read,
        AccessKind::Open(AccessMode::Any),
        AccessKind::Close(AccessMode::Write),
    ] {
        let event = Event::new(EventKind::Access(kind)).add_path(PathBuf::from("/tmp/a"));
        assert_eq!(classify(&Ok(event)), Outcome::Send(Vec::new()));
    }
}

#[test]
fn changed_paths_become_nul_terminated_messages() {
    let a = std::env::temp_dir().join("winc-watch-a.txt");
    let b = std::env::temp_dir().join("winc-watch-b 文件.txt");
    let event = Event::new(EventKind::Create(CreateKind::File))
        .add_path(a.clone())
        .add_path(b.clone());
    let Outcome::Send(messages) = classify(&Ok(event)) else {
        panic!("expected messages");
    };
    let mut expected = Vec::new();
    for path in [&a, &b] {
        expected.push(b'P');
        expected.extend_from_slice(&path_bytes(path));
        expected.push(0);
    }
    assert_eq!(messages, expected);
}

#[test]
fn rescan_delay_waits_for_the_interval_since_the_last_rescan() {
    let now = Instant::now();
    assert_eq!(rescan_delay(None, now), Duration::ZERO);
    assert_eq!(rescan_delay(Some(now), now), RESCAN_INTERVAL);
    assert_eq!(
        rescan_delay(Some(now - Duration::from_secs(2)), now),
        RESCAN_INTERVAL - Duration::from_secs(2)
    );
    assert_eq!(
        rescan_delay(Some(now - RESCAN_INTERVAL), now),
        Duration::ZERO
    );
    assert_eq!(
        rescan_delay(Some(now - Duration::from_secs(60)), now),
        Duration::ZERO
    );
}

#[test]
fn wire_paths_round_trip_to_native_paths() {
    let path = std::env::temp_dir().join("winc-watch-路径.txt");
    let bytes = path_bytes(&path);
    assert_eq!(path_from_bytes(&bytes), Some(path));
    assert_eq!(path_from_bytes(b"relative"), None);
    assert_eq!(path_from_bytes(b"/with\0nul"), None);
    assert_eq!(path_from_bytes(b""), None);
}

#[test]
fn throttle_requests_immediately_then_once_per_interval() {
    let now = Instant::now();
    let mut throttle = Throttle::default();
    assert_eq!(throttle.request(now), Rescan::Now);
    assert_eq!(throttle.last, Some(now));
    assert!(!throttle.scheduled);

    let later = throttle.request(now + Duration::from_secs(1));
    assert_eq!(
        later,
        Rescan::Later(RESCAN_INTERVAL - Duration::from_secs(1))
    );
    assert!(throttle.scheduled);
    assert_eq!(
        throttle.request(now + Duration::from_secs(2)),
        Rescan::Ignore
    );

    throttle.finish(now + RESCAN_INTERVAL);
    assert!(!throttle.scheduled);
    assert_eq!(throttle.last, Some(now + RESCAN_INTERVAL));
    assert_eq!(throttle.request(now + 2 * RESCAN_INTERVAL), Rescan::Now);
}

/// 等待条件成立，最长两秒；避免用固定等待时间判断后台线程完成。
fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !done() {
        assert!(Instant::now() < deadline, "等待重新扫描完成超时");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn request_rescan_ignores_an_already_scheduled_request() {
    let last = Instant::now();
    let throttle = Arc::new(Mutex::new(Throttle {
        last: Some(last),
        scheduled: true,
    }));
    let (emit, messages) = recorder();
    request_rescan(&throttle, &emit);
    let state = throttle.lock().unwrap();
    assert!(state.scheduled);
    assert_eq!(state.last, Some(last));
    assert!(recorded(&messages).is_empty());
}

#[test]
fn request_rescan_sends_immediately_when_due() {
    let last = Instant::now() - RESCAN_INTERVAL - Duration::from_secs(1);
    let throttle = Arc::new(Mutex::new(Throttle {
        last: Some(last),
        scheduled: false,
    }));
    let (emit, messages) = recorder();
    request_rescan(&throttle, &emit);
    let state = throttle.lock().unwrap();
    assert!(!state.scheduled);
    assert!(state.last.is_some_and(|now| now > last));
    assert_eq!(recorded(&messages), [b"R\0".to_vec()]);
}

#[test]
fn request_rescan_schedules_one_delayed_send() {
    let last = Instant::now() - RESCAN_INTERVAL + Duration::from_millis(150);
    let throttle = Arc::new(Mutex::new(Throttle {
        last: Some(last),
        scheduled: false,
    }));
    let (emit, messages) = recorder();
    request_rescan(&throttle, &emit);
    assert!(throttle.lock().unwrap().scheduled);

    // 延迟发送尚未完成时再次请求不重复安排。
    request_rescan(&throttle, &emit);
    wait_until(|| {
        let state = throttle.lock().unwrap();
        !state.scheduled && state.last.is_some_and(|now| now > last)
    });
    assert_eq!(recorded(&messages), [b"R\0".to_vec()]);
}

#[test]
fn commands_watch_unwatch_and_ignore_bad_lines() {
    let watch = std::env::temp_dir().join("winc-watch-命令");
    let unwatch = std::env::temp_dir().join("winc-watch-目录");
    let mut input = Vec::new();
    input.push(b'W');
    input.extend_from_slice(&path_bytes(&watch));
    input.push(0);
    input.push(b'U');
    input.extend_from_slice(&path_bytes(&unwatch));
    input.push(0);
    input.extend_from_slice(b"X/tmp/other\0");
    input.extend_from_slice(b"Wrelative\0");
    input.extend_from_slice(b"W/tmp/without-nul");

    let mut watched = Vec::new();
    let mut unwatched = Vec::new();
    let mut input = std::io::Cursor::new(input);
    apply_commands(&mut input, &mut |command| {
        match command {
            Command::Watch(path) => watched.push(path.to_path_buf()),
            Command::Unwatch(path) => unwatched.push(path.to_path_buf()),
        }
        Ok(())
    });
    assert_eq!(watched, [watch]);
    assert_eq!(unwatched, [unwatch]);
}

struct FailingReader;

impl std::io::Read for FailingReader {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("read failed"))
    }
}

impl std::io::BufRead for FailingReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        Err(std::io::Error::other("read failed"))
    }

    fn consume(&mut self, _: usize) {}
}

#[test]
fn a_read_error_ends_the_command_loop() {
    let mut calls = 0;
    let mut reader = FailingReader;
    apply_commands(&mut reader, &mut |_| {
        calls += 1;
        Ok(())
    });
    assert_eq!(calls, 0);
}

fn panic_exit(code: i32) -> ! {
    panic!("exit {code}");
}

#[test]
fn watch_root_reports_missing_directories_and_watch_limits() {
    let root = Path::new("/tmp/winc-watch-root");
    let (emit, messages) = recorder();
    assert!(watch_root(root, &mut |_| Ok(()), &emit).is_ok());
    assert!(recorded(&messages).is_empty());

    let error = watch_root(root, &mut |_| Err(Error::generic("missing")), &emit).unwrap_err();
    assert!(!matches!(error.kind, ErrorKind::MaxFilesWatch));
    assert!(recorded(&messages).is_empty());

    let error = watch_root(
        root,
        &mut |_| Err(Error::new(ErrorKind::MaxFilesWatch)),
        &emit,
    )
    .unwrap_err();
    assert!(matches!(error.kind, ErrorKind::MaxFilesWatch));
    assert_eq!(recorded(&messages), [b"E\0".to_vec()]);
}

#[test]
fn events_are_dispatched_by_outcome() {
    let throttle = Arc::new(Mutex::new(Throttle::default()));
    let (emit, messages) = recorder();
    let path = std::env::temp_dir().join("winc-watch-event.txt");
    let event = Event::new(EventKind::Create(CreateKind::File)).add_path(path);
    handle_event(Ok(event), &throttle, panic_exit, &emit);
    assert!(throttle.lock().unwrap().last.is_none());
    assert_eq!(recorded(&messages).len(), 1);
    assert_eq!(recorded(&messages)[0].first(), Some(&b'P'));

    let lost = Event::new(EventKind::Other).set_flag(Flag::Rescan);
    handle_event(Ok(lost), &throttle, panic_exit, &emit);
    assert!(throttle.lock().unwrap().last.is_some());
    assert_eq!(recorded(&messages)[1], b"R\0");

    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        handle_event(
            Err(Error::new(ErrorKind::MaxFilesWatch)),
            &throttle,
            panic_exit,
            &emit,
        );
    }))
    .unwrap_err();
    assert_eq!(
        payload.downcast_ref::<String>().map(String::as_str),
        Some("exit 1")
    );
    assert_eq!(recorded(&messages)[2], b"E\0");
}

struct FailingWriter;

impl std::io::Write for FailingWriter {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("closed"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn send_ignores_empty_messages_and_writes_messages() {
    send(b"");
    send(b"ok");
    let mut output = Vec::new();
    deliver(&mut output, b"ok\0", panic_exit);
    assert_eq!(output, b"ok\0");

    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        deliver(&mut FailingWriter, b"x", panic_exit);
    }))
    .unwrap_err();
    assert_eq!(
        payload.downcast_ref::<String>().map(String::as_str),
        Some("exit 0")
    );
}

#[test]
fn run_with_emits_start_and_handles_commands() {
    let dir = std::env::temp_dir().join(format!("winc-watch-run-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (emit, messages) = recorder();
    let mut input = Vec::new();
    input.push(b'W');
    input.extend_from_slice(&path_bytes(&dir));
    input.push(0);
    input.push(b'U');
    input.extend_from_slice(&path_bytes(&dir));
    input.push(0);
    let mut input = std::io::Cursor::new(input);
    let mut park_step = || {};
    let result = run_with(&dir, true, &mut input, &emit, &mut park_step);
    assert!(result.is_ok());
    assert_eq!(
        recorded(&messages).first().map(Vec::as_slice),
        Some(&b"S\0"[..])
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_reports_a_directory_it_cannot_watch() {
    noop();
    let dir = std::env::temp_dir().join(format!("winc-watch-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(run(&dir, true).is_err());
}

#[test]
fn run_with_waits_forever_when_commands_are_disabled() {
    let dir = std::env::temp_dir().join(format!("winc-watch-park-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (emit, messages) = recorder();
    let (tx, rx) = std::sync::mpsc::channel();
    let watch_dir = dir.clone();
    let thread = std::thread::spawn(move || {
        let mut input = std::io::Cursor::new(Vec::new());
        let mut park_step = move || {
            let _ = tx.send(());
        };
        let _ = run_with(&watch_dir, false, &mut input, &emit, &mut park_step);
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    thread.thread().unpark();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        recorded(&messages).first().map(Vec::as_slice),
        Some(&b"S\0"[..])
    );
    let _ = std::fs::remove_dir_all(&dir);
}
