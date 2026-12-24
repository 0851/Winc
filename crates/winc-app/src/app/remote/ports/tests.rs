//! 远端终端里本机地址的测试：认出回环地址的网址，换成转发后本机的地址。

use super::*;

#[test]
fn loopback_urls_map_to_the_forwarded_local_port() {
    let cases: [(&str, (&str, u16), &str); 6] = [
        (
            "http://localhost:5173/",
            ("localhost", 5173),
            "http://localhost:6000/",
        ),
        (
            "http://127.0.0.1:8000/a?b#c",
            ("127.0.0.1", 8000),
            "http://127.0.0.1:6000/a?b#c",
        ),
        (
            "https://0.0.0.0:3000",
            ("0.0.0.0", 3000),
            "https://localhost:6000",
        ),
        ("http://[::1]:4200/x", ("::1", 4200), "http://[::1]:6000/x"),
        ("http://[::]:4200", ("::", 4200), "http://localhost:6000"),
        (
            "HTTP://LocalHost/",
            ("localhost", 80),
            "http://localhost:6000/",
        ),
    ];
    for (url, remote, local) in cases {
        let found = Loopback::parse(url).unwrap();
        assert_eq!((found.host.as_str(), found.port), remote, "{url}");
        assert_eq!(found.local_url(6000), local, "{url}");
    }
    for other in [
        "https://example.com:5173/",
        "http://localhost.example:80/",
        "ftp://localhost:21/",
        "http://localhost:0/",
        "http://localhost:99999/",
    ] {
        assert_eq!(Loopback::parse(other), None, "{other}");
    }
}

#[test]
fn auto_port_cooldown_suppression_and_rebuild() {
    use std::time::Duration;
    use winc_pty::protocol::Size;

    use crate::app::terminal::TermTab;

    let size = Size {
        cols: 80,
        rows: 24,
        width: 800,
        height: 480,
    };
    let mut tab = TermTab::new(1, size);
    let t0 = Instant::now();

    // 首次探测放行，冷却期内同端口（含不同回环别名）不重复触发。
    assert!(tab.should_probe_auto_port(5173, t0));
    assert!(!tab.should_probe_auto_port(5173, t0 + Duration::from_secs(1)));
    assert!(tab.should_probe_auto_port(5173, t0 + Duration::from_secs(6)));

    // 回收清除冷却后，即使在冷却时间内再次启动也能立即重建。
    tab.clear_auto_port_cooldown(5173);
    assert!(tab.should_probe_auto_port(5173, t0 + Duration::from_secs(6)));

    // 手动停止后屏蔽当前命令期间的同端口日志；命令结束后清空屏蔽，下次启动正常重建。
    tab.suppress_auto_port(5173);
    assert!(!tab.should_probe_auto_port(5173, t0 + Duration::from_secs(20)));
    tab.clear_suppressed_auto_ports();
    assert!(tab.should_probe_auto_port(5173, t0 + Duration::from_secs(20)));
}
