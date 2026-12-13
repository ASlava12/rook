use std::io::{Read, Write};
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
            "[agent]\nmodel = \"first\"\n\n[endpoints.beta]\napi = \"openai\"\nurl = \"http://127.0.0.1:{port}/v1\"\nkey = \"{KEY}\"\n\n[models.first]\nendpoint = \"beta\"\nmodel = \"default\"\n\n[models.second]\nendpoint = \"beta\"\nmodel = \"remote\"\n"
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
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut buf = [0u8; 8192];
        assert!(stream.read(&mut buf).unwrap() > 0);
        let body = format!(
            "{{\"error\":{{\"code\":1113,\"message\":\"Insufficient balance or no resource package (key={KEY})\"}}}}"
        );
        let resp = format!(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let mut child = rook(&tmp.path().join("home"), &config)
        .current_dir(tmp.path())
        .args(["ask", "--model", "second"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hello\n").unwrap();
    let out = child.wait_with_output().unwrap();
    server.join().unwrap();

    assert!(!out.status.success(), "ask should fail on 429");
    let stderr = String::from_utf8_lossy(&out.stderr);
    for needle in ["second", "beta", "429", "1113"] {
        assert!(stderr.contains(needle), "stderr missing {needle}: {stderr}");
    }
    assert!(!stderr.contains(KEY), "stderr leaked api key: {stderr}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains(KEY), "stdout leaked api key");
}
