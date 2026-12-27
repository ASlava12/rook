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
    assert!(!out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["error"]["code"], "budget");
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
    assert!(!stderr.contains("partial-secret"));
    if args.contains(&"--json") {
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["complete"], false);
        assert!(v["answer"].is_null());
        assert_eq!(v["error"]["code"], "max_tokens");
        assert_eq!(v["finish_reason"], "max_tokens");
        assert_eq!(v["output_limit"], limit);
        assert_eq!(v["endpoint"], "beta");
        assert_eq!(v["model"], "second");
        assert_eq!(v["partial_answer"], "partial-secret");
        assert!(stderr.contains(v["request_id"].as_str().unwrap()));
    } else {
        assert!(out.stdout.is_empty());
    }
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
    delayed("--timeout", "body", b"private", 7);
    delayed("--idle-timeout", "body", b"private", 7);
    delayed("--headers-timeout", "headers", b"", 0);
    delayed("--first-byte-timeout", "first_byte", b"", 0);
}

fn delayed(flag: &str, phase: &str, chunk: &[u8], bytes: u64) {
    let headers = phase != "headers";
    let chunk = chunk.to_vec();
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
        if headers {
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nContent-Type: application/json\r\n\r\n",
                )
                .unwrap();
            stream.write_all(&chunk).unwrap();
        }
        while let Ok(n) = stream.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
    });
    let out = rook(tmp.path(), tmp.path())
        .current_dir(tmp.path())
        .args(["ask", flag, "1", "--progress", "--json", "secret-question"])
        .output()
        .unwrap();
    server.join().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["error"]["code"], "timeout", "{err}");
    assert_eq!(v["transport"], phase);
    assert_eq!(v["received_bytes"], bytes);
    assert_eq!(v["model"], "test");
    assert_eq!(err.matches("event=final").count(), 1);
    assert!(!err.contains("Stack backtrace"));
    for part in ["stage=completion", "round=1", "elapsed_ms=", "timed out after 1s"] {
        assert!(err.contains(part), "{err}");
    }
    assert!(!err.contains("private") && !err.contains("secret-question"));
}

fn mock_ask(
    responses: Vec<(&'static str, &'static str)>,
    args: &[&str],
) -> (std::process::Output, Vec<serde_json::Value>) {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    std::fs::write(dir.path().join("config.toml"),format!(
        "[agent]\nmodel='test'\n[models.test]\nmodel='mock'\napi='openai'\nurl='http://{}/v1'\ncontext_window=8192\n[models.test.reasoning]\ncontrol='custom'\nparameter='thinking_budget'\nvalues={{low=1,medium=2,high=3}}\n[models.backup]\nmodel=\"other\"\napi=\"openai\"\nurl=\"http://{}/v1\"\ncontext_window=8192\n[ask_profiles.fast]\nmodel=\"test\"\nmax_output_tokens=4\nbudget=6\n",
        listener.local_addr().unwrap(),listener.local_addr().unwrap())).unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, body) in responses {
            let deadline = Instant::now() + Duration::from_secs(12);
            let mut socket = loop {
                if let Ok((socket, _)) = listener.accept() {
                    break socket;
                }
                if Instant::now() > deadline {
                    return requests;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&socket);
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
            let mut buf = vec![0; len];
            reader.read_exact(&mut buf).unwrap();
            requests.push(serde_json::from_slice::<serde_json::Value>(&buf).unwrap());
            if status == "disconnect" {
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 8192\r\nConnection: close\r\n\r\npartial").unwrap();
                continue;
            }
            write!(socket,"HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
        }
        requests
    });
    std::fs::write(dir.path().join("data.txt"), "excluded\r\nselected\r\nlast").unwrap();
    let mut cmd = rook(dir.path(), dir.path());
    cmd.current_dir(dir.path()).args(["ask", "--json", "--progress", "--timeout", "10"]).args(args);
    let out = if args.contains(&"--batch") {
        let mut child =
            cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(br#"["one","two"]"#).unwrap();
        child.wait_with_output().unwrap()
    } else {
        cmd.arg("continue this").output().unwrap()
    };
    let calls = server.join().unwrap();
    (out, calls)
}

const LIMITED: &str = r#"{"choices":[{"message":{"role":"assistant","content":"one","reasoning_content":"hidden"},"finish_reason":"length"}],"usage":{"prompt_tokens":12,"completion_tokens":4,"completion_tokens_details":{"reasoning_tokens":2},"prompt_tokens_details":{"cached_tokens":3}}}"#;
const DONE: &str = r#"{"choices":[{"message":{"role":"assistant","content":" two"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":2}}"#;

#[test]
fn ask_json_reports_partial_usage_and_bounds_continuation() {
    let (out, calls) = mock_ask(
        vec![("200 OK", LIMITED)],
        &["--max-output-tokens", "4", "--budget", "4", "--continuations", "1", "--reasoning-budget", "2"],
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(calls.len(), 1, "{err}");
    assert_eq!(calls[0]["thinking_budget"], 2);
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["usage"], serde_json::json!({"input":12,"output":4,"reasoning":2,"cache_read":3}));
    assert_eq!(v["partial_answer"], "one");
    assert_eq!(v["error"]["code"], "max_tokens");
    assert!(!v.to_string().contains("hidden"));
    assert!(err.contains("event=final ok=false"));
    let (out, calls) = mock_ask(
        vec![("200 OK", LIMITED), ("200 OK", DONE)],
        &["--max-output-tokens", "4", "--budget", "6", "--continuations", "1"],
    );
    assert!(out.status.success(), "{:?}", out);
    assert_eq!(calls[1]["max_tokens"], 2);
    assert!(!calls[1].to_string().contains("hidden"));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["answer"], "one two");
    assert_eq!(v["usage"]["input"], 32);
    assert_eq!(v["usage"]["output"], 6);
    assert_eq!(v["finish_reason"], "end_turn");
    assert_eq!(v["round"], 2);
    assert!(String::from_utf8_lossy(&out.stderr).contains("event=final ok=true"));
}

#[test]
fn ask_retry_reserves_the_unreported_attempt_and_does_not_repeat_by_default() {
    let transient = ("503 Unavailable", r#"{"error":{"message":"later"}}"#);
    let (out, calls) = mock_ask(
        vec![transient, ("200 OK", DONE)],
        &["--retries", "1", "--max-output-tokens", "4", "--budget", "6"],
    );
    assert!(out.status.success(), "{:?}", out);
    assert_eq!(calls[1]["max_tokens"], 2);
    assert!(serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["usage"].is_null());
    let (out, _) = mock_ask(vec![transient], &[]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("503"));
}

#[test]
fn ask_reasoning_only_does_not_leak_or_continue() {
    let body = r#"{"choices":[{"message":{"role":"assistant","content":"<think>private","reasoning_content":"hidden"},"finish_reason":"length"}],"usage":{"prompt_tokens":11,"completion_tokens":4}}"#;
    let (out, _) = mock_ask(
        vec![("200 OK", body)],
        &["--budget", "9", "--max-output-tokens", "4", "--continuations", "1"],
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["error"]["code"], "max_tokens");
    assert!(v["partial_answer"].is_null());
    assert!(!v.to_string().contains("private"));
    assert_eq!(v["round"], 1);
}

#[test]
fn ask_estimates_explicit_context_relative_to_workspace_without_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("repo");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("code.c"), "int answer = 42;").unwrap();
    let run = |file: &str| {
        rook(dir.path(), dir.path())
            .current_dir(dir.path())
            .args(["-C", "repo", "ask", "--file", file, "--estimate", "--json", "Review"])
            .output()
            .unwrap()
    };
    let ok = run("code.c");
    assert!(ok.status.success(), "{ok:?}");
    let v: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert!(v["input_estimate"].as_u64().unwrap() > 5);
    assert_eq!(v["round"], 0);
    let missing = run("absent.c");
    assert!(!missing.status.success());
    let v: serde_json::Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert!(v["error"]["message"].as_str().unwrap().contains("absent.c"));
}

#[test]
fn ask_retries_a_broken_body_only_when_authorized() {
    let (out, calls) = mock_ask(vec![("disconnect", "")], &[]);
    assert_eq!(calls.len(), 1);
    let error: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "unexpected_eof", "{out:?}");
    assert_eq!(error["received_bytes"], 7);
    assert!(error["partial_answer"].is_null());
    let (out, calls) =
        mock_ask(vec![("disconnect", ""), ("200 OK", DONE)], &["--profile", "fast", "--retries", "1"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1]["max_tokens"], 2);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["attempts"][1]["retry"], true);
}

#[test]
fn ask_switches_only_on_selected_failures_and_reserves_budget() {
    let unavailable = ("503 Unavailable", "busy");
    let (out, calls) =
        mock_ask(vec![unavailable, ("200 OK", DONE)], &["--profile", "fast", "--fallback", "backup"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(calls[0]["model"], "mock");
    assert_eq!(calls[1]["model"], "other");
    assert_eq!(calls[1]["max_tokens"], 2);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["model"], "backup");
    assert_eq!(v["attempts"][0]["http_status"], 503);
    for failure in [unavailable, ("401 Unauthorized", "no")] {
        let (out, _) = mock_ask(
            vec![failure],
            &["--profile", "fast", "--fallback", "backup", "--fallback-on", "timeout"],
        );
        assert!(!out.status.success());
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["round"], 1);
    }
}

#[test]
fn ask_batch_splits_budget_limits_context_and_reports_per_model() {
    let (out, calls) = mock_ask(
        vec![("200 OK", DONE); 2],
        &["--batch", "--jobs", "2", "--profile", "fast", "--lines", "data.txt:2-3"],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(calls.len(), 2);
    for call in &calls {
        assert_eq!(call["max_tokens"], 3);
        assert!(call.to_string().contains("selected"));
        assert!(!call.to_string().contains("excluded"));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["models"]["test"]["successful"], 2);
    assert_eq!(v["models"]["test"]["reported_output"], 4);
    assert_ne!(v["results"][0]["request_id"], v["results"][1]["request_id"]);
}

#[test]
fn ask_unknown_alias_returns_json_and_a_terminal_event() {
    let (out, _) = mock_ask(vec![], &["--model", "rook-unknown-test-576"]);
    assert_eq!(out.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["stage"], "provider");
    assert_eq!(v["round"], 0);
    assert!(String::from_utf8_lossy(&out.stderr).contains("outcome=failed"));
}
