//! Isolate operator config, credentials and the actual inbound store in a child.
use rook_core::{
    Config, Rook, Vault,
    inbound::Request,
    remote_agents::{
        channel::{
            Identity,
            request::{ResultDownload, Submission},
        },
        devices::Registry,
    },
    work::managed,
};
use std::sync::Arc;
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;

#[derive(Default)]
struct InFlight {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
    first: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl rook_llm::Provider for InFlight {
    fn id(&self) -> &str {
        "fixture/revoked"
    }
    fn context_window(&self) -> usize {
        32768
    }
    async fn complete(&self, _: rook_llm::Request) -> rook_llm::Result<rook_llm::Response> {
        if !self.first.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.reached.notify_one();
            self.release.notified().await;
        }
        Ok(rook_llm::Response {
            message: rook_llm::Message::assistant("Reviewed the attached text."),
            stop_reason: rook_llm::StopReason::EndTurn,
            usage: Default::default(),
            model: self.id().into(),
        })
    }
}

fn identity() -> Identity {
    let c = rcgen::generate_simple_self_signed(vec!["controller.rook.invalid".into()]).unwrap();
    Identity::new(c.cert.der().clone(), PrivatePkcs8KeyDer::from(c.key_pair.serialize_der()).into())
}

#[test]
fn authenticated_submission_survives_restart() {
    if std::env::var_os("ROOK_CONTROLLER_TASK_TEST").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("operator");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .env("ROOK_HOME", &home)
            .env("ROOK_CONFIG_DIR", &home)
            .env("ROOK_CONTROLLER_TASK_TEST", "1")
            .current_dir(tmp.path())
            .args(["--exact", "authenticated_submission_survives_restart", "--nocapture"])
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

async fn run() {
    let home = std::env::current_dir().unwrap().join("operator");
    std::fs::create_dir(&home).unwrap();
    // macOS may expose the same temporary directory through /var and /private/var.
    let expected = home.canonicalize().unwrap();
    assert_eq!(rook_core::paths::home().canonicalize().unwrap(), expected);
    assert_eq!(rook_core::paths::config_dir().canonicalize().unwrap(), expected);
    let workspace = home.join("project");
    std::fs::create_dir(&workspace).unwrap();
    let path = serde_json::to_string(&workspace).unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!(
            r#"
[remote_agents]
enabled=true
routes=["review"]
[inbound]
enabled=true
[inbound.routes.review]
workspace={path}
secret="review_key"
task="Review the attached text without modifying files."
"#
        ),
    )
    .unwrap();
    let secret = "local-controller-test-key-123456";
    Vault::load().unwrap().keep("review_key", secret).unwrap();
    let open = || {
        Arc::new(Rook::from_parts(
            rook_store::Store::open(home.join("store")).unwrap(),
            Config::load().unwrap(),
            rook_skills::Environment::bare("test", "test", "0.23.2"),
            rook_skills::SkillIndex::default(),
            workspace.clone(),
        ))
    };
    let registry = Registry::operator();
    let host = identity();
    let phone = identity();
    let (offer, qr) = host.invite(&registry, "review").unwrap();
    let (a, b) = tokio::io::duplex(8192);
    let approve = async {
        let pending = offer.receive(a, phone.public_certificate()).await.unwrap();
        let (_, receipt) = pending.confirm().unwrap();
        assert!(!receipt.send_confirmed().await.unwrap(), "v1 cannot acknowledge delivery");
    };
    let (_, paired) = tokio::join!(approve, phone.pair(b, qr.expose()));
    let paired = paired.unwrap();
    let request = Submission::new(format!("example {secret}"), managed::now()).unwrap();
    let second = Submission::new("second".into(), managed::now()).unwrap();
    let first_id = {
        let engine = open();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Forward the handshake and request. Disconnect on the first encrypted
        // reply after the client enters submit, before any acknowledgement arrives.
        let (a, upstream) = tokio::io::duplex(8192);
        let (downstream, b) = tokio::io::duplex(8192);
        let submitting = std::cell::Cell::new(false);
        let relay = async {
            let (mut from_server, mut to_server) = tokio::io::split(upstream);
            let (mut from_client, mut to_client) = tokio::io::split(downstream);
            let mut buf = [0; 8192];
            tokio::select! {
                _=tokio::io::copy(&mut from_client,&mut to_server)=>panic!("request stream ended before receipt"),
                _=async {
                    loop {
                        let n=from_server.read(&mut buf).await.unwrap();
                        assert!(n>0);
                        if submitting.get(){break;}
                        to_client.write_all(&buf[..n]).await.unwrap();
                    }
                }=>{}
            }
        };
        let client = async {
            let mut channel = phone.connect(b, paired.certificate.clone(), host.pin()).await.unwrap();
            submitting.set(true);
            assert!(channel.submit(&request).await.is_err());
        };
        tokio::join!(
            async {
                let _ = host
                    .serve_tasks(a, phone.public_certificate().to_vec().into(), &paired.id, engine.clone())
                    .await;
            },
            client,
            relay
        );
        let id = engine.pending_events().unwrap().pop().unwrap();
        let sid = rook_store::parse_session_id(&id).unwrap();
        let event = engine.store.events(sid, 0, 1).unwrap().remove(0);
        let raw = engine.store.get_range(&event.record.body, 0, 65536).unwrap();
        let source = String::from_utf8(raw).unwrap();
        assert!(source.contains("example") && !source.contains(secret));
        assert_eq!(engine.pending_events().unwrap(), std::slice::from_ref(&id));
        id
    };
    let engine = open();
    let (a, b) = tokio::io::duplex(8192);
    let client = async {
        let mut channel = phone.connect(b, paired.certificate.clone(), host.pin()).await.unwrap();
        // A restart lost the acknowledgement, not the durable admission.
        assert_eq!(channel.lookup_receipt(&request).await.unwrap().as_ref(), Some(&first_id));
        assert!(channel.lookup_receipt(&second).await.unwrap().is_none());
        let mut altered = serde_json::to_value(&request).unwrap();
        altered["expires_at"] = 1.into();
        let wrong: Submission = serde_json::from_value(altered).unwrap();
        assert!(channel.lookup_receipt(&wrong).await.unwrap().is_none());
        assert_eq!(engine.pending_events().unwrap(), std::slice::from_ref(&first_id));
        let replay = channel.submit(&request).await.unwrap();
        assert!(replay.duplicate);
        assert_eq!(replay.receipt, first_id);
        let other = channel.submit(&second).await.unwrap();
        assert!(!other.duplicate);
        let mut changed = serde_json::to_value(&request).unwrap();
        changed["text"] = "different".into();
        assert!(channel.submit(&serde_json::from_value(changed).unwrap()).await.is_err());
        other.receipt
    };
    let (result, other) = tokio::join!(
        host.serve_tasks(a, phone.public_certificate().to_vec().into(), &paired.id, engine.clone()),
        client
    );
    assert!(result.is_err());
    assert_eq!(engine.pending_events().unwrap().len(), 2);
    registry.set_tasks(&paired.id, false).unwrap();
    assert!(engine.event_workspace(&first_id).is_err());
    assert!(engine.launch_event(&first_id).is_err());
    assert_eq!(engine.pending_events().unwrap().len(), 2);
    registry.set_tasks(&paired.id, true).unwrap();
    let run = engine.launch_event(&first_id).unwrap();
    assert_eq!(run["run"], engine.launch_event(&first_id).unwrap()["run"]);
    use rook_proto::work::Status;
    let run_id = run["run"]["id"].as_str().unwrap();
    // A second authenticated device on the same operator route may not
    // inspect or control receipts belonging to the original registration.
    let guest = identity();
    let (offer, qr) = host.invite(&registry, "review").unwrap();
    let (a, b) = tokio::io::duplex(8192);
    let approve = async {
        let pending = offer.receive(a, guest.public_certificate()).await.unwrap();
        let (device, receipt) = pending.confirm_with_tasks(false).unwrap();
        assert!(!device.tasks);
        assert!(registry.list().unwrap().iter().any(|d| d.id == device.id && !d.tasks));
        receipt.send().await.unwrap();
    };
    let (_, guest_pair) = tokio::join!(approve, guest.pair(b, qr.expose()));
    let guest_pair = guest_pair.unwrap();
    registry.set_tasks(&guest_pair.id, true).unwrap();
    let denied = async |op| {
        let (a, b) = tokio::io::duplex(8192);
        let client = async {
            let mut channel = guest.connect(b, guest_pair.certificate.clone(), host.pin()).await.unwrap();
            channel.probe().await.unwrap();
            match op {
                0 => channel.status(&first_id).await,
                1 => channel.cancel(&other).await,
                _ => channel.result(&first_id, 0, None).await,
            }
        };
        let (server, response) = tokio::join!(
            host.serve_tasks(a, guest.public_certificate().to_vec().into(), &guest_pair.id, engine.clone()),
            client
        );
        assert!(server.is_err() && response.is_err());
    };
    denied(0).await;
    denied(1).await;
    assert_eq!(engine.pending_events().unwrap(), std::slice::from_ref(&other));
    let reply = format!("{}{}{}", "x".repeat(4090), secret, "ёж🦀".repeat(1300));
    managed::update(&engine, run_id, |saved| {
        saved.run.status = Status::Completed;
        saved.run.reply = reply.clone();
        Ok(())
    })
    .unwrap();
    denied(2).await;
    // Lose the transport after the first page. Keep only the client cursor.
    let mut download = ResultDownload::new(host.pin(), &first_id, reply.len() + 128).unwrap();
    let (a, b) = tokio::io::duplex(32768);
    let first_page = async {
        let mut channel = phone.connect(b, paired.certificate.clone(), host.pin()).await.unwrap();
        let mut wrong = ResultDownload::new(phone.pin(), &first_id, 32768).unwrap();
        assert!(wrong.advance(&mut channel).await.is_err());
        assert!(!download.advance(&mut channel).await.unwrap());
        assert!(download.result().is_none());
        assert!(download.received() > 0);
        channel
    };
    let mut disconnected = tokio::select! {
        channel = first_page => channel,
        _ = host.serve_tasks(a, phone.public_certificate().to_vec().into(), &paired.id, engine.clone()) => panic!("host stopped before first page"),
    };
    let saved = download.received();
    assert!(download.advance(&mut disconnected).await.is_err());
    assert_eq!(download.received(), saved);
    let (a, b) = tokio::io::duplex(32768);
    let owner = async {
        let mut channel = phone.connect(b, paired.certificate.clone(), host.pin()).await.unwrap();
        let status = channel.status(&first_id).await.unwrap();
        assert_eq!(status.status, Some(Status::Completed));
        assert!(status.page.is_none());
        assert_eq!(channel.status(&other).await.unwrap().status, None);
        while !download.advance(&mut channel).await.unwrap() {}
        assert_eq!(download.result().unwrap(), reply.replace(secret, "${secret}"));
        let offset = saved;
        let pending = channel
            .submit(&Submission::new("cancel before launch".into(), managed::now()).unwrap())
            .await
            .unwrap();
        for _ in 0..2 {
            assert_eq!(channel.cancel(&pending.receipt).await.unwrap().status, Some(Status::Cancelled));
        }
        assert!(engine.launch_event(&pending.receipt).unwrap()["run"].is_null());
        let next =
            channel.submit(&Submission::new("stop run".into(), managed::now()).unwrap()).await.unwrap();
        engine.launch_event(&next.receipt).unwrap();
        for _ in 0..2 {
            assert_eq!(channel.cancel(&next.receipt).await.unwrap().status, Some(Status::Cancelled));
        }
        assert!(channel.result(&first_id, offset, Some(&"0".repeat(64))).await.is_err());
    };
    let _ = tokio::join!(
        host.serve_tasks(a, phone.public_certificate().to_vec().into(), &paired.id, engine.clone()),
        owner
    );
    let managed_key = format!("work/managed/{run_id}");
    let companion_key = format!("work/inbound-reply/{run_id}");

    // Only lengths/booleans are asserted so failures never dump megabytes of text.
    let inline_reply_len = || -> Option<usize> {
        let raw = engine.store.kv_get(&managed_key).unwrap().unwrap();
        assert!(raw.len() <= 8 * 1024 * 1024, "managed doc blew the 8 MiB budget");
        let doc: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        doc.pointer("/run/reply").and_then(|v| v.as_str()).map(str::len)
    };
    let companion_present = || engine.store.kv_get(&companion_key).unwrap().is_some();

    // 1) 200 KiB stays inline, no companion.
    let small = "a".repeat(200 * 1024);
    managed::update(&engine, run_id, |s| {
        s.run.reply = small.clone();
        Ok(())
    })
    .unwrap();
    assert_eq!(inline_reply_len(), Some(small.len()), "200 KiB reply not inline");
    assert!(!companion_present(), "unexpected companion for inline reply");

    // Metadata and the JSON delimiters count against the original bound.
    let encoded = engine.store.kv_get(&managed_key).unwrap().unwrap();
    let boundary = 8 * 1024 * 1024 - encoded.len() + small.len();
    managed::update(&engine, run_id, |s| {
        s.run.reply = "a".repeat(boundary);
        Ok(())
    })
    .unwrap();
    assert_eq!(inline_reply_len(), Some(boundary));
    assert!(!companion_present());
    managed::update(&engine, run_id, |s| {
        s.run.reply.push('b');
        Ok(())
    })
    .unwrap();
    assert!(companion_present());
    assert_eq!(managed::read(&engine, run_id).unwrap().run.reply.len(), boundary + 1);

    // 2) 1.5 MiB of NULs escapes to \u0000 (6x) => >8 MiB JSON, must spill.
    let huge = "\0".repeat(1_572_864);
    managed::update(&engine, run_id, |s| {
        s.run.reply = huge.clone();
        Ok(())
    })
    .unwrap();
    assert!(managed::read(&engine, run_id).unwrap().run.reply == huge);
    assert!(companion_present(), "oversized reply did not spill to companion");
    let raw = engine.store.kv_get(&managed_key).unwrap().unwrap();
    assert!(raw.len() <= 8 * 1024 * 1024, "managed doc blew the 8 MiB budget");
    let _: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        engine.store.kv_get(&companion_key).unwrap().unwrap().len(),
        huge.len(),
        "companion payload length mismatch"
    );

    // 3) Back to inline: companion is deleted.
    managed::update(&engine, run_id, |s| {
        s.run.reply = small.clone();
        Ok(())
    })
    .unwrap();
    assert_eq!(inline_reply_len(), Some(small.len()), "reply did not return inline");
    assert!(!companion_present(), "companion not cleaned up after shrinking");
    // A cached page must not outlive the version or the current masking key.
    let large = format!("{}{}{}", "x".repeat(4090), secret, "\0".repeat(1_500_000));
    let body_key = companion_key;
    for change_key in [true, false] {
        managed::update(&engine, run_id, |s| {
            s.run.reply = large.clone();
            Ok(())
        })
        .unwrap();
        assert!(engine.store.kv_get(&body_key).unwrap().unwrap() == large.as_bytes());
        let (a, b) = tokio::io::duplex(32768);
        let owner = async {
            let mut channel = phone.connect(b, paired.certificate.clone(), host.pin()).await.unwrap();
            let first = channel.result(&first_id, 0, None).await.unwrap().page.unwrap();
            assert!(first.text.ends_with("${secr"));
            if change_key {
                Vault::load().unwrap().keep("review_key", "a-different-controller-secret").unwrap();
            } else {
                managed::update(&engine, run_id, |s| {
                    s.run.reply.push('z');
                    Ok(())
                })
                .unwrap();
            }
            assert!(
                channel.result(&first_id, first.next_offset.unwrap(), Some(&first.source)).await.is_err()
            );
        };
        let _ = tokio::join!(
            host.serve_tasks(a, phone.public_certificate().to_vec().into(), &paired.id, engine.clone()),
            owner
        );
        Vault::load().unwrap().keep("review_key", secret).unwrap();
    }
    let bytes = engine.store.kv_get(&body_key).unwrap().unwrap();
    engine.store.kv_set(&body_key, b"mismatched").unwrap();
    assert!(managed::read(&engine, run_id).is_err());
    engine.store.kv_update(&[], &[&body_key]).unwrap();
    assert!(managed::read(&engine, run_id).is_err());
    engine.store.kv_set(&body_key, &bytes).unwrap();
    let (a, b) = tokio::io::duplex(8192);
    let submit = async {
        let mut channel = phone.connect(b, paired.certificate.clone(), host.pin()).await.unwrap();
        channel
            .submit(&Submission::new("LOCAL_REVIEW_ONLY".into(), managed::now()).unwrap())
            .await
            .unwrap()
            .receipt
    };
    let (_, started) = tokio::join!(
        host.serve_tasks(a, phone.public_certificate().to_vec().into(), &paired.id, engine.clone()),
        submit
    );
    let launch = engine.launch_event(&started).unwrap();
    let generation = launch["run"]["generation"].as_str().unwrap().to_string();
    let running = launch["run"]["id"].as_str().unwrap();
    let provider = Arc::new(InFlight::default());
    let mut step = Box::pin(managed::advance(
        &engine,
        running,
        |session| Ok(rook_core::agent::AgentLoop::new(&engine, provider.clone(), session)),
        |_| {},
    ));
    tokio::select! {
        result=&mut step=>panic!("step ended before the provider was reached: {result:?}"),
        _=provider.reached.notified()=>{},
        _=tokio::time::sleep(std::time::Duration::from_secs(8))=>panic!("provider not reached"),
    }
    registry.revoke(&paired.id).unwrap();
    let jobs =
        |device: String| engine.event_request(Request::ControllerJobs { device, after: None }).unwrap();
    let cancel = |device: String, id: &str, generation: Option<String>| {
        engine.event_request(Request::CancelControllerJob { device, id: id.into(), generation })
    };
    let report = jobs(paired.id.clone());
    assert!(!report.to_string().contains("LOCAL_REVIEW_ONLY"));
    assert!(report["jobs"].as_array().unwrap().iter().any(|r| r["id"] == started
        && r["can_cancel"] == true
        && r["active"] == true
        && r["status"] == "running"));
    assert_eq!(jobs("00".repeat(16))["jobs"], serde_json::json!([]));
    assert!(cancel("00".repeat(16), &started, Some(generation.clone())).is_err());
    assert!(cancel(paired.id.clone(), &started, None).is_err());
    assert!(cancel(paired.id.clone(), &started, Some(first_id.clone())).is_err());
    for _ in 0..2 {
        assert_eq!(
            cancel(paired.id.clone(), &started, Some(generation.clone())).unwrap()["status"],
            "cancelled"
        );
    }
    assert!(managed::read(&engine, running).unwrap().active.is_some());
    provider.release.notify_one();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(8), step).await.unwrap().unwrap().status,
        Status::Cancelled
    );
    assert!(managed::read(&engine, running).unwrap().active.is_none());
    assert!(engine.event_workspace(&other).is_err());
    assert!(engine.launch_event(&other).is_err());
    assert_eq!(managed::list(&engine).unwrap().len(), 3);
    assert!(cancel("00".repeat(16), &other, None).is_err());
    assert_eq!(cancel(paired.id.clone(), &other, None).unwrap()["state"], "cancelled");
    assert!(engine.event_request(Request::Forget { id: other }).is_err());
    engine.store.kv_set(&body_key, b"damaged").unwrap();
    assert!(managed::read(&engine, run_id).is_err());
    managed::forget(&engine, run_id).unwrap();
    assert!(engine.store.kv_get(&body_key).unwrap().is_none());

    // Revoke between the handler reading a chat and the TLS layer returning it.
    // The test must actually reach the handler, not just fail authentication.
    use rook_core::remote_agents::{
        channel::{SessionAccess, SessionResponse},
        devices::ChatGrant,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    struct RevokeDuringRead(AtomicBool);
    impl SessionAccess for RevokeDuringRead {
        fn request(&self, grant: ChatGrant, _: std::path::PathBuf, body: Vec<u8>) -> SessionResponse {
            assert_eq!(body, br#"{"op":"list"}"#);
            let response = serde_json::json!({"enabled":true, "items":[{"title":"private"}]});
            Registry::operator().revoke(grant.id()).unwrap();
            self.0.store(true, Ordering::SeqCst);
            Box::pin(async move { Ok(response) })
        }
    }
    let handler = Arc::new(RevokeDuringRead(AtomicBool::new(false)));
    let core = Arc::new(tokio::sync::RwLock::new(Arc::into_inner(engine).unwrap()));
    let (a, b) = tokio::io::duplex(8192);
    let read = async {
        let mut channel = guest.connect_registered(b, &guest_pair, host.pin()).await.unwrap();
        channel.chat(&serde_json::json!({"op":"list"})).await
    };
    let (server, response) =
        tokio::join!(host.serve_with_sessions(a, core, Arc::default(), Some(handler.clone())), read);
    assert!(handler.0.load(Ordering::SeqCst));
    assert!(server.is_err());
    assert!(response.is_err());
}
