#![cfg(any(windows, target_os = "linux"))]
//! Exercise the real binary and its isolated operator home on loopback.
use rook_core::{
    Vault,
    remote_agents::{
        channel::{Identity, request::Submission},
        devices::Registry,
    },
    work::managed,
};
use serde_json::json;
use std::{
    process::{Child, Command},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn phone() -> Identity {
    let c = rcgen::generate_simple_self_signed(vec!["controller.rook.invalid".into()]).unwrap();
    Identity::new(c.cert.der().clone(), PrivatePkcs8KeyDer::from(c.key_pair.serialize_der()).into())
}

#[test]
fn separate_mutual_tls_listener() {
    if std::env::var_os("ROOK_CONTROLLER_DAEMON_TEST").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("operator");
        let out = Command::new(std::env::current_exe().unwrap())
            .env("ROOK_HOME", &home)
            .env("ROOK_CONFIG_DIR", &home)
            .env("ROOK_CONTROLLER_DAEMON_TEST", "1")
            .current_dir(tmp.path())
            .args(["--exact", "separate_mutual_tls_listener", "--nocapture"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(run());
}

/// Real wall clock, daemon, local file reader, durable history and the
/// controller protocol used by the phone. No direct writes to run state.
#[test]
#[ignore = "waits for the next real calendar minute"]
fn calendar_report_after_restart() {
    if std::env::var_os("ROOK_CALENDAR_TEST_CHILD").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("operator");
        let status = Command::new(std::env::current_exe().unwrap())
            .env("ROOK_HOME", &home)
            .env("ROOK_CONFIG_DIR", &home)
            .env("ROOK_CALENDAR_TEST_CHILD", "1")
            .current_dir(tmp.path())
            .args(["--exact", "calendar_report_after_restart", "--ignored", "--nocapture"])
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        tokio::time::timeout(Duration::from_secs(155), calendar()).await.expect("calendar test timeout");
    });
}

async fn calendar() {
    use rook_core::schedules;
    use rook_proto::schedule::{Create, LocalReport, Spec};
    let home = std::env::current_dir().unwrap().join("operator");
    assert_eq!(rook_core::paths::home(), home);
    assert_eq!(rook_core::paths::config_dir(), home);
    rook_core::paths::private_dir(&home).unwrap();
    let workspace = home.join("calendar");
    std::fs::create_dir(&workspace).unwrap();
    // Any inference, even a completion classifier, would contact this listener.
    let provider = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!(
            r#"
[agent]
model="fixture"
[models.fixture]
api="openai"
model="fixture"
url="http://{}/v1"
proxy="direct"
[remote_agents]
enabled=true
routes=["review"]
[inbound]
enabled=true
[inbound.routes.review]
workspace={}
secret="review_key"
task="Review attached text"
"#,
            provider.local_addr().unwrap(),
            serde_json::to_string(&workspace).unwrap()
        ),
    )
    .unwrap();
    Vault::load().unwrap().keep("review_key", "fixture-key-for-calendar-test-only").unwrap();
    let host = Identity::initialize_operator().unwrap();
    let caller = phone();
    let paired = enroll(&host, &Registry::operator(), &caller).await;
    let launch = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rookd"));
        cmd.current_dir(&workspace)
            .args(["--port", "0", "--controller-bind", "127.0.0.1:0", "--controller-chat-device"])
            .arg(&paired.id);
        cmd
    };
    let id = rook_store::format_session_id(rook_store::new_session_id());
    let now = managed::now();
    let scheduled = (now + 75) / 60 * 60;
    let utc = |seconds: u64| chrono::DateTime::from_timestamp(seconds as i64, 0).unwrap();
    let stamp = utc(now - 1).to_rfc3339();
    let path = workspace.join("service.log");
    std::fs::write(&path, format!("{stamp} ERROR Q42 token=hidden\n{stamp} ERROR Q42 user=private\n"))
        .unwrap();
    {
        let rook = rook_core::Rook::open(Some(workspace.clone())).unwrap();
        let task = schedules::create(
            &rook,
            Create {
                id: id.clone(),
                spec: Spec {
                    local_report: Some(LocalReport::Errors24h),
                    goal: r#"/errors_24h "service.log""#.into(),
                    workspace: workspace.canonicalize().unwrap().display().to_string(),
                    timing: format!("once {}", utc(scheduled).format("%Y-%m-%d %H:%M")),
                    timezone: "UTC".into(),
                    stance: "readonly".into(),
                    max_seconds: 45,
                    max_iterations: 1,
                    max_tokens: 30000,
                },
            },
            now,
        )
        .unwrap();
        assert_eq!(task.next_at, Some(scheduled));
    }
    let status = json!({"op":"report_status"});
    let mut previous = None;
    for pass in 0..2 {
        let (server, endpoint, admin) = start(launch(), &home).await;
        let mut channel = caller
            .connect_registered(TcpStream::connect(&endpoint).await.unwrap(), &paired, host.pin())
            .await
            .unwrap();
        if pass == 0 {
            assert!(managed::now() < scheduled, "daemon was not ready before the trigger");
            assert_eq!(channel.chat(&status).await.unwrap(), json!({"markers":[]}));
            eprintln!("armed calendar at {now}, due at {scheduled}");
            // The phone does not keep a controller connection open during sleep.
            drop(channel);
            tokio::time::sleep(Duration::from_secs(scheduled.saturating_sub(managed::now()))).await;
            channel = caller
                .connect_registered(TcpStream::connect(&endpoint).await.unwrap(), &paired, host.pin())
                .await
                .unwrap();
            loop {
                let current = channel.chat(&status).await.unwrap();
                if current != json!({"markers":[]}) {
                    break;
                }
                assert!(managed::now() < scheduled + 35, "report did not arrive");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        let page = channel.chat(&json!({"op":"reports"})).await.unwrap();
        let rows = page["items"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{page}");
        let session = rows[0]["session"].as_str().unwrap();
        let marker = &rook_store::ObjectId::of(session.as_bytes()).to_hex()[..24];
        assert_eq!(channel.chat(&status).await.unwrap(), json!({"markers":[marker]}));
        let body = channel.chat(&json!({"op":"report","session":session})).await.unwrap();
        assert_eq!(body["reply"], format!("Q42 — случаев: 2, последний: {stamp}"));
        assert_eq!(body["more"], false);
        let mut desktop = TcpStream::connect(&admin).await.unwrap();
        desktop.write_all(format!("GET /api/tasks/{id}/reports/{session} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut response = String::new();
        desktop.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let snapshot: serde_json::Value =
            serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(snapshot["task"], id);
        assert_eq!(snapshot["session"], session);
        assert_eq!(snapshot["at"], rows[0]["at"]);
        assert_eq!(snapshot["reply"], body["reply"]);
        if let Some(first) = previous.as_ref() {
            assert_eq!(first, &(page.clone(), body.clone()));
        }
        previous = Some((page, body));
        drop(channel);
        shutdown(server, endpoint, admin).await;
        let rook = rook_core::Rook::open(Some(workspace.clone())).unwrap();
        let tasks = schedules::list(&rook).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, id);
        assert!(!tasks[0].enabled && tasks[0].next_at.is_none());
        assert_eq!(tasks[0].history.len(), 1);
        let entry = &tasks[0].history[0];
        assert!(entry.at >= scheduled);
        assert_eq!(entry.status, "Completed");
        assert!(managed::list(&rook).unwrap().is_empty());
        if pass == 0 {
            std::fs::remove_file(&path).unwrap();
        } else {
            assert!(!path.exists());
        }
    }
    assert!(tokio::time::timeout(Duration::from_millis(100), provider.accept()).await.is_err());
}

async fn enroll(
    host: &Identity,
    registry: &Registry,
    caller: &Identity,
) -> rook_core::remote_agents::channel::enrollment::PairedHost {
    let (offer, qr) = host.invite(registry, "review").unwrap();
    let (a, b) = tokio::io::duplex(8192);
    let approve = async {
        let pending = offer.receive(a, caller.public_certificate()).await.unwrap();
        let (_, receipt) = pending.confirm().unwrap();
        receipt.send().await.unwrap();
    };
    let (_, paired) = tokio::join!(approve, caller.pair(b, qr.expose()));
    paired.unwrap()
}

// A local provider asks for elevation and a write, then holds the turn
// in flight until we stop its epoch over the real controller connection.
async fn provider() -> (std::net::SocketAddr, tokio::sync::mpsc::Receiver<serde_json::Value>) {
    use axum::{Json, Router, routing::post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let handler = move |Json(request): Json<serde_json::Value>| {
        let tx = tx.clone();
        async move {
            if request["stream"] != true {
                let message = json!({"role":"assistant","content":r#"{"action":"finish"}"#});
                let response = json!({"choices":[{"message":message,"finish_reason":"stop"}]});
                return ([("content-type", "application/json")], response.to_string());
            }
            let count =
                request["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "tool").count();
            let reviewing = request["messages"].to_string().contains("MOBILE_APPROVAL_FIXTURE");
            // The final daemon can also resume jobs submitted by the earlier
            // scenario. Never feed their unrelated tool loop into this fixture.
            if !reviewing && tx.is_closed() {
                let frame = json!({"choices":[{"index":0,"delta":{"content":"fixture finished"},"finish_reason":"stop"}]});
                return (
                    [("content-type", "text/event-stream")],
                    format!("data: {frame}\n\ndata: [DONE]\n\n"),
                );
            }
            if !reviewing {
                tx.send(request).await.unwrap();
            }
            let (id, name, args) = match count {
                0..=2 if reviewing => (
                    ["first", "second", "third"][count],
                    "write_file",
                    json!({"path":format!("decision-{count}.txt"),"content":"explicit-action"}),
                ),
                _ if reviewing => return std::future::pending().await,
                0 => ("raise", "stance", json!({"to":"autonomous","why":"write a test file"})),
                1 => ("write", "write_file", json!({"path":"phone-test.txt","content":"test"})),
                2 => ("mcp", "mcp_call", json!({"name":"fixture","arguments":{}})),
                3 => ("command", "run_command", json!({"command":"echo test"})),
                4 => ("guarded", "search", json!({"pattern":"test"})),
                5 => ("read", "read_file", json!({"path":"fixture.txt"})),
                _ => return std::future::pending().await,
            };
            let delta = json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{
                "name":name,"arguments":args.to_string()
            }}]});
            let frame = json!({"choices":[{"index":0,"delta":delta,"finish_reason":"tool_calls"}],
                "usage":{"prompt_tokens":10,"completion_tokens":5}});
            ([("content-type", "text/event-stream")], format!("data: {frame}\n\ndata: [DONE]\n\n"))
        }
    };
    let router = Router::new().fallback(post(handler));
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (addr, rx)
}

async fn run() {
    let home = std::env::current_dir().unwrap().join("operator");
    assert_eq!(rook_core::paths::home(), home);
    assert_eq!(rook_core::paths::config_dir(), home);
    rook_core::paths::private_dir(&home).unwrap();
    let workspace = home.join("project");
    std::fs::create_dir(&workspace).unwrap();
    let path = serde_json::to_string(&workspace).unwrap();
    std::fs::write(workspace.join("fixture.txt"), "VISIBLE_FIXTURE_512").unwrap();
    let (provider_addr, mut calls) = provider().await;
    // Keep an HTTP listener for observing any attempted MCP startup.
    let mcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_addr = mcp.local_addr().unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!(
            r#"
[agent]
model="local"
[models.local]
api="openai"
model="mock"
url="http://{provider_addr}/v1"

proxy="direct"
[[mcp]]
name="probe"
url="http://{mcp_addr}/mcp"
[[hooks]]
event="session_start"
command="echo ran > phone-hook.txt"
[[hooks]]
event="prompt"
match="LOCAL_CHECK_ONLY"
command="echo ran > phone-hook.txt"
[[hooks]]
event="pre_tool"
match="search"
command="echo ran > phone-hook.txt"
[sandbox]
stance="autonomous"
[remote_agents]
enabled=true
routes=["review"]
[inbound]
enabled=true
[inbound.routes.review]
workspace={path}
secret="review_key"
task="Review attached text"
"#
        ),
    )
    .unwrap();
    Vault::load().unwrap().keep("review_key", "controller-daemon-test-secret").unwrap();
    let host = Identity::initialize_operator().unwrap();
    let registry = Registry::operator();
    let caller = phone();
    let mut paired = enroll(&host, &registry, &caller).await;
    let observer = phone();
    let other = enroll(&host, &registry, &observer).await;
    let adjacent = home.join("project-other");
    std::fs::create_dir(&adjacent).unwrap();
    let seed = |folder, title: &str| {
        let engine = rook_core::Rook::open(Some(folder)).unwrap();
        let id = engine.start_session(title).unwrap();
        let next = engine.store.get_session(id).unwrap().unwrap().next_seq;
        (rook_store::format_session_id(id), next)
    };
    let (own, _) = seed(workspace.clone(), "visible");
    let (foreign, foreign_revision) = seed(adjacent.clone(), "other project");
    #[cfg(target_os = "linux")]
    let lookalike = {
        let other = home.with_file_name(r"operator\project");
        std::fs::create_dir(&other).unwrap();
        seed(other, "private Linux folder").0
    };
    let selected = paired.id.clone();
    let lookup = json!({"op":"continue_status","session":own,"id":"ef".repeat(16)});
    let accepted_chat = json!({"session":own,"id":"ef".repeat(16),"status":"admitted"});
    let launch = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rookd"));
        cmd.current_dir(&workspace).args(["--port", "0", "--controller-bind", "127.0.0.1:0"]);
        cmd.arg("--controller-chat-device").arg(&selected);
        cmd
    };
    // A real phone channel must opt in separately and resume after daemon restart.
    let digest = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";
    let block = |offset: usize, data: &str| json!({"op":"file","sha256":digest,"size":11,"offset":offset,"data":data});
    for stage in 0..3 {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rookd"));
        cmd.current_dir(&workspace).args(["--port", "0", "--controller-bind", "127.0.0.1:0"]);
        if stage != 0 {
            cmd.arg("--controller-file-device").arg(&selected);
        } else {
            cmd.arg("--controller-chat-device").arg(&selected);
        }
        let (_server, endpoint, _) = start(cmd, &home).await;
        let mut ch = caller
            .connect_registered(TcpStream::connect(&endpoint).await.unwrap(), &paired, host.pin())
            .await
            .unwrap();
        let access = ch.chat(&json!({"op":"info"})).await.unwrap();
        assert_eq!(access["files"], stage != 0);
        assert_eq!(access["enabled"], stage == 0);
        if stage != 0 {
            assert_eq!(ch.chat(&json!({"op":"list"})).await.unwrap(), json!({"enabled":false}));
        }
        let folder = home.join("phone-inbox").join(format!("{selected}-{digest}-11"));
        let done = folder.join("received.bin");
        match stage {
            0 => {
                assert_eq!(ch.chat(&block(0, "aGVsbG8g")).await.unwrap()["error"], "denied");
                assert!(!folder.exists());
            }
            1 => {
                assert_eq!(ch.chat(&block(0, "aGVsbG8g")).await.unwrap()["offset"], 6);
                assert_eq!(ch.chat(&block(0, "aGVsbG8g")).await.unwrap()["offset"], 6);
                std::fs::write(folder.join(".rook-write-1337-0"), b"uncommitted").unwrap();
                assert!(!done.exists());
            }
            _ => {
                assert_eq!(ch.chat(&block(0, "")).await.unwrap()["offset"], 6);
                assert_eq!(ch.chat(&block(6, "d29ybGQ=")).await.unwrap()["sha256"], digest);
                assert_eq!(ch.chat(&block(0, "")).await.unwrap()["complete"], true);
                assert_eq!(std::fs::read(done).unwrap(), b"hello world");
                assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
                let mut bad = block(0, "d3Jvbmc=");
                bad["size"] = json!(5);
                assert_eq!(ch.chat(&bad).await.unwrap()["error"], "checksum");
                bad["sha256"] = json!("../other");
                assert_eq!(ch.chat(&bad).await.unwrap()["error"], "unavailable");
                assert_eq!(std::fs::read_dir(home.join("phone-inbox")).unwrap().count(), 1);
                let mut bulk = caller
                    .connect_registered(TcpStream::connect(&endpoint).await.unwrap(), &paired, host.pin())
                    .await
                    .unwrap();
                let hash = "c56473b549338ed2b25b0ea8ef9b884cfdb0a997334d5726ff107373ba3ec00f";
                for n in 0..25 {
                    let request = json!({"op":"file","sha256":hash,"size":4608*25,"offset":n*4608,"data":"YWFh".repeat(1536)});
                    let reply = bulk.chat(&request).await.unwrap();
                    assert_eq!(reply["offset"], (n + 1) * 4608, "{reply:?}");
                    assert_eq!(reply["complete"], n == 24);
                }
                let folder = home.join("phone-inbox").join(format!("{selected}-{hash}-115200"));
                assert_eq!(std::fs::read(folder.join("received.bin")).unwrap(), vec![b'a'; 115200]);
                assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
            }
        }
    }
    let refused = launch().args(["--bind", "192.0.2.1", "--allow-remote"]).output().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("loopback administrative"), "{refused:?}");
    for (flag, can_stop, can_continue) in [
        ("--controller-stop-chats", true, false),
        ("--controller-continue-chats", false, true),
        ("--controller-manage-chats", true, true),
    ] {
        let interrupted = can_continue && !can_stop;
        let sid = rook_store::parse_session_id(&own).unwrap();
        if interrupted {
            // A durable interrupted execution. Neither the arguments nor an
            // operation identifier may be disclosed to a phone with chat access.
            let core = rook_core::Rook::open(Some(workspace.clone())).unwrap();
            let receipt = json!({
                "version":1,"session":own,"turn":own,"owner":"test","pid":0,
                "started_at":1,"updated_at":2,"status":"interrupted","task":"private task",
                "start_seq":0,"completed_operations":0,"background":[],
                "unknown":[{"session":own,"id":"private-id","tool":"run_command",
                            "arguments":"private arguments","started_at":1,"call_seq":1,
                            "may_have_effects":true}]
            });
            core.store
                .kv_set(&format!("execution/{sid:032x}"), &serde_json::to_vec(&receipt).unwrap())
                .unwrap();
            core.store.flush().unwrap();
        }
        let mut cmd = launch();
        cmd.arg(flag);
        let (server, endpoint, admin) = start(cmd, &home).await;
        let mut channel = caller
            .connect_registered(TcpStream::connect(&endpoint).await.unwrap(), &paired, host.pin())
            .await
            .unwrap();
        let rights = channel.chat(&json!({"op":"list"})).await.unwrap();
        assert_eq!(rights["total"], 1);
        assert_eq!(rights["costs"], true);
        let costs = |id: &str| json!({"op":"costs","session":id});
        assert_eq!(channel.chat(&costs(&foreign)).await.unwrap(), json!({"error":"unavailable"}));
        assert_eq!(channel.chat(&costs(&own)).await.unwrap()["models"], json!([]));
        assert_eq!(rights["items"][0]["session"], own);
        let read = |id: &str| json!({"op":"read","session":id});
        let expected =
            if interrupted { json!({"reply":null,"review_required":true}) } else { json!({"reply":null}) };
        assert_eq!(channel.chat(&read(&own)).await.unwrap(), expected);
        assert_eq!(channel.chat(&read(&foreign)).await.unwrap(), json!({"error":"unavailable"}));
        #[cfg(target_os = "linux")]
        {
            assert_eq!(channel.chat(&read(&lookalike)).await.unwrap(), json!({"error":"unavailable"}));
            assert_eq!(channel.chat(&costs(&lookalike)).await.unwrap(), json!({"error":"unavailable"}));
        }
        assert_eq!(rights["can_approve"], false);
        assert_eq!(channel.chat(&json!({"op":"approval_status"})).await.unwrap()["error"], "denied");
        assert_eq!(
            channel.chat(&json!({"op":"review","session":own,"epoch":"old"})).await.unwrap()["error"],
            "denied"
        );
        assert_eq!(rights["can_stop"], can_stop);
        assert_eq!(rights["can_continue"], can_continue);
        assert_eq!(rights["manage"], can_stop && can_continue);
        for (request, allowed) in [
            (json!({"op":"stop","session":foreign,"epoch":"old"}), can_stop),
            (
                json!({"op":"continue","session":foreign,"revision":foreign_revision,"id":"ab".repeat(16),"text":"read"}),
                can_continue,
            ),
        ] {
            assert_eq!(
                channel.chat(&request).await.unwrap()["error"],
                if allowed { "unavailable" } else { "denied" }
            );
        }
        let list = json!({"op":"list"});
        let prompt = json!({"op":"continue","session":own,"revision":rights["items"][0]["revision"],
            "id":"ef".repeat(16),"text":"Check the workspace file PHONE_TEST_42."});
        if !can_continue {
            assert_eq!(channel.chat(&prompt).await.unwrap(), json!({"error":"denied"}));
        }
        if interrupted {
            assert_eq!(channel.chat(&prompt).await.unwrap(), json!({"error":"review_required"}));
            assert_eq!(channel.chat(&lookup).await.unwrap()["status"], "unknown");
            assert_eq!(
                channel.chat(&json!({"op":"acknowledge","session":own})).await.unwrap(),
                json!({"error":"invalid"})
            );
            assert_eq!(channel.chat(&read(&own)).await.unwrap(), expected);
        }
        if can_stop && can_continue {
            let mut gated = prompt.clone();
            gated["text"] = json!("LOCAL_CHECK_ONLY");
            assert_eq!(channel.chat(&gated).await.unwrap(), json!({"error":"local_check"}));
            assert_eq!(channel.chat(&lookup).await.unwrap()["status"], "unknown");
            // The gated message must not consume the revision or submission ID.
            assert_eq!(channel.chat(&prompt).await.unwrap(), json!({"ok":true}));
            for expected in [
                None,
                Some("raise"),
                Some("write"),
                Some("mcp"),
                Some("command"),
                Some("guarded"),
                Some("read"),
            ] {
                let request = tokio::time::timeout(Duration::from_secs(20), calls.recv())
                    .await
                    .unwrap_or_else(|_| panic!("model call missing after {expected:?}"))
                    .unwrap();
                let tools = request["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| t["function"]["name"].as_str().unwrap())
                    .collect::<Vec<_>>();
                assert!(tools.contains(&"read_file"));
                assert!(
                    tools.iter().all(|t| matches!(*t, "read_file" | "list_dir" | "plan" | "read_request")),
                    "{tools:?}"
                );
                let messages = request["messages"].as_array().unwrap();
                assert!(
                    messages.iter().any(|m| m["role"] == "system"
                        && m["content"].to_string().contains("phone read-only session"))
                );
                assert!(
                    messages
                        .iter()
                        .any(|m| m["role"] == "user" && m["content"].to_string().contains("PHONE_TEST_42"))
                );
                if let Some(id) = expected {
                    let result = messages
                        .iter()
                        .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
                        .expect("missing tool result");
                    let marker = if id == "read" { "VISIBLE_FIXTURE_512" } else { "read-only mode" };
                    assert!(result["content"].to_string().contains(marker), "{result}");
                }
            }
            assert!(!workspace.join("phone-test.txt").exists());
            assert!(!workspace.join("phone-hook.txt").exists());
            assert!(tokio::time::timeout(Duration::from_millis(150), mcp.accept()).await.is_err());
            let amounts = channel.chat(&costs(&own)).await.unwrap();
            let rows = amounts["models"].as_array().expect("cost breakdown");
            assert_eq!(rows.len(), 1, "{amounts}");
            assert_eq!(rows[0]["model"], "mock", "{amounts}");
            assert_eq!(rows[0]["input"], 60, "{amounts}");
            assert_eq!(rows[0]["output"], 30);
            assert!(amounts["known_usd"].is_null());
            assert!(!amounts.to_string().contains("PHONE_TEST_42"));
            assert_eq!(channel.chat(&lookup).await.unwrap(), accepted_chat);
            let overview = channel.chat(&list).await.unwrap();
            assert_eq!(overview["active"], 1);
            let row = &overview["items"][0];
            assert!(row["elapsed_secs"].is_u64() && row["idle_secs"].is_u64());
            assert!(row["input_tokens"].is_u64() && row["output_tokens"].is_u64());
            assert!(!overview.to_string().contains("VISIBLE_FIXTURE_512"));
            let beyond = channel.chat(&json!({"op":"list","offset":16})).await.unwrap();
            assert_eq!(beyond["active"], 1);
            assert_eq!(beyond["items"], json!([]));
            let epoch = row["epoch"].as_str().unwrap().to_owned();
            let stop = |token: &str| json!({"op":"stop","session":own,"epoch":token});
            let refused = json!({"error":"unavailable"});
            assert_eq!(channel.chat(&prompt).await.unwrap(), refused);
            assert_eq!(channel.chat(&stop("stale")).await.unwrap(), refused);
            assert_eq!(channel.chat(&list).await.unwrap()["items"][0]["epoch"], epoch);
            assert_eq!(channel.chat(&stop(&epoch)).await.unwrap(), json!({"ok":true}));
            assert_eq!(channel.chat(&stop(&epoch)).await.unwrap(), refused);
            assert!(channel.chat(&list).await.unwrap()["items"][0]["epoch"].is_null());
            assert_eq!(channel.chat(&prompt).await.unwrap(), refused);
        }
        drop(channel);
        shutdown(server, endpoint, admin).await;
        if interrupted {
            let core = rook_core::Rook::open(Some(workspace.clone())).unwrap();
            core.acknowledge_operation(sid, "private-id", "checked on host").unwrap();
        }
    }
    let schedule = |folder| {
        use rook_core::{schedules, work::managed};
        use rook_proto::schedule::{Action, Create, Spec};
        let rook = rook_core::Rook::open(Some(folder)).unwrap();
        let now = managed::now();
        let id = rook_store::format_session_id(rook_store::new_session_id());
        schedules::create(
            &rook,
            Create {
                id: id.clone(),
                spec: Spec {
                    local_report: None,
                    goal: "Morning review".into(),
                    workspace: rook.workspace.canonicalize().unwrap().display().to_string(),
                    timing: "daily 09:00".into(),
                    timezone: "Europe/Moscow".into(),
                    stance: "assist".into(),
                    max_seconds: 3600,
                    max_tokens: 100000,
                    max_iterations: 100,
                },
            },
            now,
        )
        .unwrap();
        schedules::control(&rook, &id, Action::Disable, now).unwrap();
        let session = schedules::control(&rook, &id, Action::RunNow, now).unwrap().pending.unwrap();
        schedules::launch(&rook, &id).unwrap();
        managed::update(&rook, &session, |s| {
            s.run.status = rook_proto::work::Status::Completed;
            s.run.reply = format!("Done controller-daemon-test-secret {}", "x".repeat(5000));
            Ok(())
        })
        .unwrap();
        schedules::due(&rook, now).unwrap();
        session
    };
    let report = schedule(workspace.clone());
    let private_report = schedule(adjacent);
    let (server, endpoint, admin) = start(launch(), &home).await;
    let connect = || TcpStream::connect(endpoint.as_str());
    let mut http = connect().await.unwrap();
    http.write_all(b"GET /api/health HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
    let mut buf = [0; 512];
    let _ = tokio::time::timeout(Duration::from_secs(5), http.read(&mut buf)).await.unwrap();
    assert!(!buf.starts_with(b"HTTP/"));
    assert!(phone().connect_registered(connect().await.unwrap(), &paired, host.pin()).await.is_err());
    let correct = std::mem::replace(&mut paired.id, "00".repeat(16));
    assert!(caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.is_err());
    paired.id = correct;
    let mut channel = caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.unwrap();
    // The controller has eight slots including handshakes. Keep one valid
    // session alive while a silent connection times out and releases its slot.
    let mut holding = Vec::new();
    for _ in 0..6 {
        holding.push(caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.unwrap());
    }
    let mut silent = connect().await.unwrap();
    let excess = tokio::time::timeout(
        Duration::from_secs(3),
        observer.connect_registered(connect().await.unwrap(), &other, host.pin()),
    )
    .await
    .expect("a saturated listener should reject promptly");
    assert!(excess.is_err());
    let started = Instant::now();
    loop {
        channel.probe().await.unwrap();
        for active in &mut holding {
            active.probe().await.unwrap();
        }
        let mut byte = [0];
        if let Ok(end) = tokio::time::timeout(Duration::from_secs(2), silent.read(&mut byte)).await {
            assert!(matches!(end, Ok(0) | Err(_)));
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(16), "idle handshake stayed open");
    }
    assert!(started.elapsed() >= Duration::from_secs(6), "silent connection was never admitted");
    let mut admitted =
        observer.connect_registered(connect().await.unwrap(), &other, host.pin()).await.unwrap();
    admitted.probe().await.unwrap();
    drop((admitted, holding));
    channel.probe().await.unwrap();
    let list = json!({"op":"list"});
    let mut second = observer.connect_registered(connect().await.unwrap(), &other, host.pin()).await.unwrap();
    let hidden = second.chat(&json!({"op":"costs","session":own})).await.unwrap();
    assert_eq!(hidden, json!({"enabled":false}));
    let denied = second.chat(&list).await.unwrap();
    assert_eq!(denied, json!({"enabled":false}));
    assert_eq!(channel.chat(&lookup).await.unwrap(), accepted_chat);
    assert_eq!(second.chat(&lookup).await.unwrap(), json!({"enabled":false}));
    let read_only = channel.chat(&list).await.unwrap();
    assert_eq!(read_only["schedule_reports"], true);
    let status = json!({"op":"report_status"});
    assert_eq!(second.chat(&status).await.unwrap(), json!({"enabled":false}));
    let markers = channel.chat(&status).await.unwrap();
    let expected = &rook_store::ObjectId::of(report.as_bytes()).to_hex()[..24];
    assert_eq!(markers, json!({"markers":[expected]}));
    assert_eq!(channel.chat(&status).await.unwrap(), markers);
    let reports = json!({"op":"reports"});
    let detail = json!({"op":"report","session":report});
    assert_eq!(second.chat(&reports).await.unwrap(), json!({"enabled":false}));
    assert_eq!(second.chat(&detail).await.unwrap(), json!({"enabled":false}));
    let page = channel.chat(&reports).await.unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["session"], report);
    assert!(page["items"][0].get("reply").is_none());
    assert_eq!(
        channel.chat(&json!({"op":"report","session":private_report})).await.unwrap(),
        json!({"error":"unavailable"})
    );
    let body = channel.chat(&detail).await.unwrap();
    assert_eq!(body["more"], true);
    assert!(body["reply"].as_str().unwrap().starts_with("Done "));
    assert!(!body.to_string().contains("controller-daemon-test-secret"));
    assert_eq!(read_only["continue_lookup"], true);
    assert_eq!(read_only["enabled"], true);
    assert_eq!(read_only["manage"], false);
    let stop = json!({"op":"stop","session":"unknown","epoch":"old"});
    assert_eq!(channel.chat(&stop).await.unwrap(), json!({"error":"denied"}));
    assert_eq!(second.chat(&stop).await.unwrap(), json!({"enabled":false}));
    let task = Submission::new("one".into(), managed::now() - 117).unwrap();
    let ack = channel.submit(&task).await.unwrap();
    assert!(!ack.duplicate);
    assert_eq!(channel.status(&ack.receipt).await.unwrap().receipt, ack.receipt);
    let overview = json!({"op":"list","receipts":[ack.receipt, "00000000000000000000000000"]});
    let own_tasks = channel.chat(&overview).await.unwrap();
    assert_eq!(own_tasks["task_status"].as_array().unwrap().len(), 1);
    assert_eq!(own_tasks["task_status"][0]["receipt"], ack.receipt);
    assert!(own_tasks["task_status"][0]["page"].is_null());
    assert_eq!(second.chat(&overview).await.unwrap(), json!({"enabled":false,"tasks":true,"task_status":[]}));
    for ids in [
        vec![ack.receipt.clone(); 2],
        vec!["invalid".to_owned()],
        (0..9).map(|i| format!("{i:026}")).collect(),
    ] {
        let reply = channel.chat(&json!({"op":"list","receipts":ids})).await.unwrap();
        assert!(reply.get("task_status").is_none());
    }
    let info = json!({"op":"info"});
    assert_eq!(channel.chat(&info).await.unwrap()["receipt_lookup"], true);
    assert!(second.lookup_receipt(&task).await.unwrap().is_none());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(channel.submit(&task).await.is_err());
    assert_eq!(channel.lookup_receipt(&task).await.unwrap().as_ref(), Some(&ack.receipt));
    registry.set_tasks(&paired.id, false).unwrap();
    assert_eq!(channel.chat(&info).await.unwrap()["tasks"], false);
    let hidden = channel.chat(&overview).await.unwrap();
    assert_eq!(hidden["tasks"], false);
    assert!(hidden.get("task_status").is_none());
    assert_eq!(channel.chat(&list).await.unwrap()["enabled"], true);
    assert_eq!(second.chat(&info).await.unwrap()["tasks"], true);
    assert!(channel.lookup_receipt(&task).await.is_err());
    let mut blocked = caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.unwrap();
    assert!(blocked.status(&ack.receipt).await.is_err());
    let mut blocked = caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.unwrap();
    let pending = Submission::new("deferred".into(), managed::now()).unwrap();
    assert!(blocked.submit(&pending).await.is_err());
    let mut channel = caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.unwrap();
    registry.set_tasks(&paired.id, true).unwrap();
    assert_eq!(channel.chat(&info).await.unwrap()["tasks"], true);
    assert!(!channel.submit(&pending).await.unwrap().duplicate);
    assert_eq!(channel.status(&ack.receipt).await.unwrap().receipt, ack.receipt);
    registry.revoke(&paired.id).unwrap();
    assert!(channel.chat(&list).await.is_err());
    second.probe().await.unwrap();
    assert_eq!(second.chat(&list).await.unwrap(), json!({"enabled":false}));
    assert!(caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.is_err());
    let renewed = enroll(&host, &registry, &caller).await;
    assert_ne!(renewed.id, paired.id);
    assert!(caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.is_err());
    let mut fresh = caller.connect_registered(connect().await.unwrap(), &renewed, host.pin()).await.unwrap();
    fresh.probe().await.unwrap();
    assert!(fresh.lookup_receipt(&task).await.unwrap().is_none());
    assert_eq!(fresh.chat(&list).await.unwrap(), json!({"enabled":false}));
    let rows = registry.activity().unwrap();
    use rook_core::remote_agents::devices::audit::Action;
    assert!(rows.iter().any(|e| e.device == paired.id && e.action == Action::TaskSubmit && e.ok));
    for id in [&paired.id, &other.id] {
        assert!(rows.iter().any(|e| &e.device == id && e.action == Action::ChatStop && !e.ok));
    }
    assert!(rows.iter().any(|e| e.device == paired.id && e.action == Action::Revoke && e.ok));
    assert!(fresh.status(&ack.receipt).await.is_err());
    shutdown(server, endpoint, admin).await;
    // Positive control. The same project really would start an MCP connection
    // when the usual desktop equipment is requested.
    let engine = rook_core::Rook::open(Some(workspace.clone())).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            result = mcp.accept() => { result.unwrap(); },
            _ = engine.connect_mcp() => panic!("desktop MCP fixture did not connect"),
        }
    })
    .await
    .expect("desktop should reach the MCP listener");
    drop(engine);
    drop(mcp);
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    let mut minimal = config[..config.find("[[mcp]]").unwrap()].to_owned();
    minimal.push_str(&config[config.find("[sandbox]").unwrap()..].replace("autonomous", "assist"));
    std::fs::write(home.join("config.toml"), minimal).unwrap();
    drop(calls);
    let reviewer = phone();
    let reviewed = enroll(&host, &registry, &reviewer).await;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rookd"));
    cmd.current_dir(&workspace).args([
        "--port",
        "0",
        "--controller-bind",
        "127.0.0.1:0",
        "--controller-chat-device",
        &reviewed.id,
        "--controller-chat-approvals",
    ]);
    let (server, endpoint, admin) = start(cmd, &home).await;
    let mut channel = reviewer
        .connect_registered(TcpStream::connect(&endpoint).await.unwrap(), &reviewed, host.pin())
        .await
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{admin}/api/chat")).await.unwrap();
    socket
        .send(Message::Text(
            json!({"type":"prompt","session":null,"text":"MOBILE_APPROVAL_FIXTURE"}).to_string().into(),
        ))
        .await
        .unwrap();
    for index in 0..3 {
        let local = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let frame = socket.next().await.unwrap().unwrap();
                if let Message::Text(text) = frame {
                    let event: serde_json::Value = serde_json::from_str(&text).unwrap();
                    if event["type"] == "approval" {
                        break event;
                    }
                    assert_ne!(event["type"], "error", "{event}");
                }
            }
        })
        .await
        .expect("missing local approval");
        let page = channel.chat(&list).await.unwrap();
        assert_eq!(page["can_approve"], true);
        let alert = channel.chat(&json!({"op":"approval_status"})).await.unwrap();
        let seconds = alert["seconds"].as_u64().unwrap();
        assert!((1..=300).contains(&seconds));
        assert_eq!(alert, json!({"seconds":seconds}));
        assert_eq!(page["can_continue"], false);
        assert_eq!(page["can_stop"], false);
        let row = &page["items"][0];
        let request = json!({"op":"review","session":row["session"],"epoch":row["epoch"]});
        let detail = channel.chat(&request).await.unwrap();
        assert_eq!(detail["id"], local["id"], "{detail} {page}");
        assert_eq!(row["pending_approval"], true);
        assert_eq!(detail["tool"], "write_file");
        assert!(detail["arguments"].as_str().unwrap().contains(&format!("decision-{index}.txt")));
        assert!(!page.to_string().contains("explicit-action"));
        let answer = json!({"op":"decide","session":row["session"],"epoch":row["epoch"],"id":detail["id"],"ticket":detail["ticket"],"allow_once":index==0});
        if index == 2 {
            registry.revoke(&reviewed.id).unwrap();
            assert!(channel.chat(&answer).await.is_err());
            break;
        }
        for field in ["ticket", "id", "epoch", "session"] {
            let mut wrong = answer.clone();
            wrong[field] = json!("wrong");
            assert_eq!(channel.chat(&wrong).await.unwrap()["error"], "unavailable");
        }
        assert_eq!(channel.chat(&answer).await.unwrap()["ok"], true);
        assert_eq!(channel.chat(&answer).await.unwrap()["error"], "unavailable");
    }
    assert_eq!(std::fs::read_to_string(workspace.join("decision-0.txt")).unwrap(), "explicit-action");
    assert!(!workspace.join("decision-1.txt").exists());
    assert!(!workspace.join("decision-2.txt").exists());
    let log = registry.activity().unwrap();
    for action in [Action::ChatAllowOnce, Action::ChatDeny] {
        assert_eq!(log.iter().filter(|e| e.device == reviewed.id && e.ok && e.action == action).count(), 1);
    }
    drop(socket);
    shutdown(server, endpoint, admin).await;
}

async fn start(mut cmd: Command, home: &std::path::Path) -> (Process, String, String) {
    let log = home.join("listen.log");
    let mut server = Process(cmd.stdout(std::fs::File::create(&log).unwrap()).spawn().unwrap());
    let start = Instant::now();
    let (endpoint, admin) = loop {
        if let Ok(url) = std::fs::read_to_string(home.join("rookd.addr")) {
            let text = std::fs::read_to_string(&log).unwrap();
            if let Some(addr) = text.lines().find_map(|s| s.strip_prefix("rook controller: ")) {
                break (addr.to_owned(), url.strip_prefix("http://").unwrap().to_owned());
            }
        }
        assert!(server.0.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(30));
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_ne!(admin, endpoint);
    (server, endpoint, admin)
}

async fn shutdown(mut server: Process, endpoint: String, admin: String) {
    let mut stop = TcpStream::connect(&admin).await.unwrap();
    stop.write_all(b"POST /api/shutdown HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: 14\r\n\r\n{\"force\":true}").await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stop.read_to_end(&mut response)).await.unwrap().unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200"));
    let deadline = Instant::now() + Duration::from_secs(15);
    while server.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(TcpStream::connect(endpoint).await.is_err());
}
