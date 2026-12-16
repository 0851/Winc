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

/// 到达服务端时已经过期的写入不能覆盖文件，后续有效写入仍可使用同一连接。
#[cfg(unix)]
#[test]
fn expired_file_frame_cannot_replace_the_target() {
    use std::os::unix::ffi::OsStrExt;
    let (target, session) = connected_session("file-deadline");
    let connection = connection(&target).unwrap();
    let dir = std::env::temp_dir();
    let (path, file) = crate::local::create_temporary(&dir, "deadline", false).unwrap();
    drop(file);
    let native = path.as_os_str().as_bytes();
    let clock = connection.request(kind::CLOCK, &[]).unwrap();
    let payload = Writer::default()
        .bytes(native)
        .bytes(&[])
        .u64(64)
        .flag(true)
        .bytes(b"expired")
        .u64(u64::from_le_bytes(clock.try_into().unwrap()))
        .finish();
    assert!(connection.request(kind::FILE_UNTIL, &payload).is_err());
    assert!(std::fs::read(&path).unwrap().is_empty());
    let access = crate::fs::FileAccess {
        session: Some(&session),
        deadline: Instant::now() + Duration::from_secs(5),
        root: None,
        limit: 64,
        cancelled: &|| false,
    };
    access
        .transfer(&crate::virtual_path(&target, native), Some(b"current"))
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"current");
    disconnect(&target);
    std::fs::remove_file(path).unwrap();
}

/// 分段保存不能发布缺失的内容，也不能覆盖受保护或已被替换的文件。
#[cfg(unix)]
#[test]
fn checked_upload_preserves_the_destination_on_failure() {
    use std::io::Read;
    let (target, session) = connected_session("checked-upload");
    let (path, file) =
        crate::local::create_temporary(&std::env::temp_dir(), "upload", false).unwrap();
    drop(file);
    std::fs::write(&path, b"original").unwrap();
    let remote = crate::virtual_path(&target, path.as_os_str().as_encoded_bytes());
    let access = crate::fs::FileAccess {
        session: Some(&session),
        deadline: Instant::now() + Duration::from_secs(5),
        root: None,
        limit: UPLOAD_CHUNK + 1,
        cancelled: &|| false,
    };
    let mut version = None;
    access
        .read_into_checked(&remote, &mut io::sink(), &mut version)
        .unwrap();
    let save = |source: &mut dyn io::Read, len, protected: &[std::path::PathBuf]| {
        let mut expected = version;
        access
            .write_from_checked(&remote, source, len, &mut expected, protected)
            .unwrap_err()
            .kind()
    };
    assert_eq!(
        save(
            &mut io::repeat(1).take(UPLOAD_CHUNK as u64),
            UPLOAD_CHUNK + 1,
            &[]
        ),
        io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        save(&mut &b"x"[..], 1, std::slice::from_ref(&remote)),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    std::fs::write(&path, b"changed").unwrap();
    assert_eq!(save(&mut &b"x"[..], 1, &[]), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), b"changed");
    disconnect(&target);
    std::fs::remove_file(path).unwrap();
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
    let error = session
        .spawn(&dir, Exec::new("unused"), deadline, &|| false)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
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
    assert!(
        session
            .spawn(&dir, Exec::new("unused"), deadline, &|| false)
            .is_err()
    );
    disconnect(&target);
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

/// `ssh` 使用登录 shell 环境中与本进程不同的 `SSH_AUTH_SOCK`，相同或没有时沿用本进程的。
#[test]
fn ssh_uses_the_agent_socket_of_the_login_shell() {
    let target = Target::new("alice@devbox").unwrap();
    let socket = |target: &Target| {
        let command = ssh_command(target, "server", Ssh::default());
        (command.get_envs())
            .find(|(name, _)| *name == "SSH_AUTH_SOCK")
            .and_then(|(_, value)| value.map(OsString::from))
    };
    assert_eq!(socket(&target), None);

    let agent = OsString::from("/tmp/winc-test-agent.sock");
    set_agent_socket(Some(agent.clone()));
    assert_eq!(socket(&target), Some(agent));

    if let Some(own) = std::env::var_os("SSH_AUTH_SOCK") {
        set_agent_socket(Some(own));
        assert_eq!(socket(&target), None);
    }
    set_agent_socket(None);
    assert_eq!(socket(&target), None);
}
