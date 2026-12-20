use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn rook(home: &std::path::Path, config: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rook"));
    cmd.env("ROOK_HOME", home).env("ROOK_CONFIG_DIR", config);
    cmd
}

#[test]
fn context_path_error_reports_cwd_and_absolute_path_before_session_resolution() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("draft.diff"), "diff --git a/x b/x\n").unwrap();

    let out = rook(&tmp.path().join("home"), &tmp.path().join("config"))
        .current_dir(tmp.path())
        .args([
            "-C",
            "workspace",
            "run",
            "--session",
            "last",
            "--context",
            "draft.diff",
            "--output",
            "review.txt",
            "Review",
        ])
        .output()
        .unwrap();

    assert!(!out.status.success(), "run should fail: {}", String::from_utf8_lossy(&out.stdout));
    let stderr = String::from_utf8_lossy(&out.stderr);
    #[cfg(windows)]
    let base = tmp.path().to_owned();
    #[cfg(not(windows))]
    let base = tmp.path().canonicalize().unwrap();
    let attempted = base.join("draft.diff").display().to_string();
    assert!(stderr.contains("--context"), "stderr missing flag: {stderr}");
    assert!(
        stderr.contains(&format!("working directory: {}", base.display())),
        "stderr missing cwd: {stderr}"
    );
    assert!(stderr.contains(&attempted), "stderr missing attempted path {attempted}: {stderr}");
}

#[test]
fn endpoint_error_names_model_and_endpoint_aliases_and_hides_key() {
    check_ask_failure(
        "429 Too Many Requests",
        r#"{"error":{"code":1113,"message":"Insufficient balance or no resource package (key=KEY)"}}"#,
        &["429", "1113"],
    );
}

#[test]
fn truncated_ask_reports_route_and_limit_without_partial_text() {
    check_ask_failure(
        "200 OK",
        r#"{"model":"remote","choices":[{"message":{"role":"assistant","content":"partial-secret KEY"},"finish_reason":"length"}]}"#,
        &["MaxTokens", "output limit 4096", "tool calls 0"],
    );
}

#[test]
fn ask_rejects_whitespace_and_reasoning_only_answers() {
    for body in [
        r#"{"model":"remote","choices":[{"message":{"role":"assistant","content":"\ufeff\u200b\u00a0"},"finish_reason":"stop"}]}"#,
        r#"{"model":"remote","choices":[{"message":{"role":"assistant","content":"  \n\t \r\n  "},"finish_reason":"stop"}]}"#,
        r#"{"model":"remote","choices":[{"message":{"role":"assistant","content":"","reasoning_content":"partial-secret"},"finish_reason":"stop"}]}"#,
    ] {
        check_ask_failure("200 OK", body, &["empty answer", "output limit 4096"]);
    }
}

fn check_ask_failure(status: &'static str, body: &'static str, expected: &[&str]) {
    check_ask_limit(status, body, expected, &[], 4096);
}

#[test]
fn ask_rejects_an_unconfirmed_answer_and_keeps_stdout_empty() {
    check_ask_failure(
        "200 OK",
        r#"{"model":"remote","choices":[{"message":{"role":"assistant","content":"partial-secret"}}]}"#,
        &["unconfirmed response", "output limit 4096"],
    );
}

#[test]
fn ask_does_not_dispatch_an_exhausted_request() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    std::fs::write(config.join("config.toml"), format!(
        "[agent]\nmodel='desk'\n[models.desk]\napi='openai'\nmodel='remote'\nurl='http://{}/v1'\ncontext_window=8192\n",
        listener.local_addr().unwrap()
    )).unwrap();
    let mut child = rook(&tmp.path().join("home"), &config)
        .current_dir(tmp.path())
        .args(["ask", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&vec![b'x'; 32768]).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("desk") && stderr.contains("8192"), "{stderr}");
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn ask_limits_the_wire_request_and_reports_the_same_budget() {
    let truncated = r#"{"model":"remote","choices":[{"message":{"role":"assistant","content":"partial-secret"},"finish_reason":"length"}]}"#;
    for (asked, limit) in [("6144", 6144), ("16000", 8192 - 6)] {
        check_ask_limit(
            "200 OK",
            truncated,
            &[&format!("output limit {limit}"), "--max-output-tokens"],
            &["--max-output-tokens", asked, "--json"],
            limit,
        );
    }
}

fn check_ask_limit(status: &'static str, body: &'static str, expected: &[&str], args: &[&str], limit: u32) {
    const KEY: &str = "dummy-secret-key-123";
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config");
    std::fs::create_dir_all(&config).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();

    std::fs::write(
        config.join("config.toml"),
        format!(
            "[agent]\nmodel = \"first\"\n\n[endpoints.beta]\napi = \"openai\"\nurl = \"http://127.0.0.1:{port}/v1\"\nkey = \"{KEY}\"\n\n[models.first]\nendpoint = \"beta\"\nmodel = \"default\"\n\n[models.second]\nendpoint = \"beta\"\nmodel = \"remote\"\ncontext_window = 8192\n"
        ),
    )
    .unwrap();

    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no request arrived");
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        };
        // Windows inherits the listener mode on accepted sockets.
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(&stream);
        let len = reader
            .by_ref()
            .lines()
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .filter_map(|line| {
                line.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse::<usize>().ok()
            })
            .last()
            .unwrap();
        assert!(len < 8192);
        let mut buf = vec![0; len];
        reader.read_exact(&mut buf).unwrap();
        let request: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(request["max_tokens"], limit);
        let body = body.replace("KEY", KEY);
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let mut child = rook(&tmp.path().join("home"), &config)
        .current_dir(tmp.path())
        .args(["ask", "--model", "second"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hello\n").unwrap();
    let out = child.wait_with_output().unwrap();
    server.join().unwrap();

    assert_eq!(out.status.code(), Some(1), "ask should fail on {status}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("partial-secret") && out.stdout.is_empty());
    let id = stderr.split_once("request_id=").unwrap().1.split(',').next().unwrap();
    assert!(rook_store::parse_session_id(id).is_some(), "{stderr}");
    let stage = if status == "200 OK" { "stage=response" } else { "stage=completion" };
    for needle in ["second", "beta", stage, "round=1"].into_iter().chain(expected.iter().copied()) {
        assert!(stderr.contains(needle), "stderr missing {needle}: {stderr}");
    }
    assert!(!stderr.contains(KEY), "stderr leaked api key: {stderr}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains(KEY), "stdout leaked api key");
}

#[test]
fn ask_timeout_covers_a_silent_input_pipe() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = rook(dir.path(), dir.path())
        .current_dir(dir.path())
        .args(["ask", "--progress", "--timeout", "1"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let open = child.stdin.take().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= end {
            drop(open);
            let _ = child.kill();
            let _ = child.wait();
            panic!("timeout failed to interrupt input");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("stage=input") && err.contains("timed out"), "{err}");
}

#[test]
fn ask_reports_received_bytes_and_times_out_without_emitting_partial_output() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(tmp.path().join("config.toml"),format!(
        "[agent]\nmodel='test'\n[models.test]\nmodel='mock'\napi='openai'\nurl='http://127.0.0.1:{port}/v1'\ncontext_window=8192\n"
    )).unwrap();
    let server = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            if let Ok((stream, _)) = listener.accept() {
                break stream;
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(20));
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
        let mut buf = [0; 8192];
        assert!(stream.read(&mut buf).unwrap() > 0);
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nContent-Type: application/json\r\n\r\nprivate",
            )
            .unwrap();
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
    });
    let out = rook(tmp.path(), tmp.path())
        .current_dir(tmp.path())
        .args(["ask", "--timeout", "3", "--progress", "--json", "secret-question"])
        .output()
        .unwrap();
    server.join().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && out.stdout.is_empty());
    for part in ["stage=completion", "round=1", "received_bytes=7", "elapsed_ms=", "timed out after 3s"] {
        assert!(err.contains(part), "{err}");
    }
    assert!(!err.contains("private") && !err.contains("secret-question"));
}
