//! `web` 的测试：请求参数、解压上限与错误信息脱敏。

use super::*;

#[test]
fn credentials_in_addresses_are_hidden() {
    assert_eq!(
        redact("curl: (5) bad proxy http://u:p@proxy.corp:8080/ and https://a@b"),
        "curl: (5) bad proxy http://proxy.corp:8080/ and https://b"
    );
    assert_eq!(redact("mail me at a@b.c"), "mail me at a@b.c");
    assert_eq!(
        redact("see https://winc.si/x?a=b@c"),
        "see https://winc.si/x?a=b@c"
    );
    assert_eq!(
        Failure::from_curl(Some(3), "curl: (3) http://u:p@x", false),
        Failure::Other("curl: (3) http://x".to_owned())
    );
}

#[test]
fn curl_http_errors_are_distinct_from_receive_failures() {
    for code in [22, 56] {
        let error = |status| {
            let stderr = format!("curl: ({code}) The requested URL returned error: {status}");
            Failure::from_curl(Some(code), &stderr, false)
        };
        assert_eq!(error(404), Failure::NotFound);
        assert_eq!(error(503), Failure::Server);
        assert_eq!(error(429), Failure::RateLimited);
    }
    assert_eq!(
        Failure::from_curl(
            Some(56),
            "curl: (56) Recv failure: Connection reset by peer",
            false
        ),
        Failure::Network
    );
}

#[test]
fn wget_uses_the_final_response_status() {
    for (status, expected) in [
        (404, Failure::NotFound),
        (503, Failure::Server),
        (429, Failure::RateLimited),
    ] {
        let stderr = format!(
            "  HTTP/1.1 302 Found\n  Location: /404\n  HTTP/1.1 {status} Error\n  X-Request-ID: 407"
        );
        assert_eq!(Failure::from_wget(Some(8), &stderr), expected);
    }
}

#[test]
fn curl_negotiates_gzip_and_bounds_decoded_output() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    let Ok(version) = command("curl").arg("--version").output() else {
        return;
    };
    if !String::from_utf8_lossy(&version.stdout).contains("libz") {
        return;
    }
    // 128 个空格的 gzip 数据，传输长度小于两次请求的读取上限。
    const GZIP: &[u8] = &[
        31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 83, 80, 24, 88, 0, 0, 207, 70, 155, 55, 128, 0, 0, 0,
    ];
    assert!(supports_compression());
    for (compressed, limit) in [(true, 128), (true, 64), (false, 128)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/index{{a,b}}.json",
            listener.local_addr().unwrap()
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = BufReader::new(&stream)
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>();
            assert!(headers[0].starts_with("GET /index{a,b}.json "));
            let negotiated = headers.iter().any(|header| {
                let header = header.to_ascii_lowercase();
                header.starts_with("accept-encoding:") && header.contains("gzip")
            });
            assert_eq!(negotiated, compressed);
            let (encoding, body): (_, &[u8]) = if compressed {
                ("Content-Encoding: gzip\r\n", GZIP)
            } else {
                ("", &[b' '; 128])
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\n{encoding}Content-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        });
        let mut curl = curl();
        curl.args(["--noproxy", "*"]);
        let result = request(curl, &url, &[], 5, Some(limit), compressed);
        if limit == 128 {
            assert_eq!(result.unwrap(), [b' '; 128]);
        } else {
            assert_eq!(result, Err(Failure::Invalid));
        }
        server.join().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn large_diagnostics_do_not_block_the_response() {
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut cmd = command("sh");
        cmd.args([
            "-c",
            "head -c 262144 /dev/zero >&2; echo done >&2; printf body",
        ]);
        let _ = send.send(bounded_output(&mut cmd, 4));
    });
    let output = recv
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"body");
    assert!(output.stderr.len() <= 16 * 1024);
    assert!(output.stderr.ends_with(b"done\n"));
}
