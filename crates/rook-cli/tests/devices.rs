use std::process::Command;

#[test]
fn devices_use_operator_home_and_allow_exact_revocation_with_broken_config() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let workspace = home.join("project");
    let local = home.join("controllers");
    std::fs::create_dir_all(workspace.join(".rook/controllers")).unwrap();
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(home.join("config.toml"), "invalid").unwrap();
    let id = "a".repeat(32);
    let records = serde_json::json!([{"id":id,"route":"home","policy":"b".repeat(64),
        "host":"1".repeat(64),"phone":"2".repeat(64)}]);
    std::fs::write(workspace.join(".rook/controllers/devices.json"), records.to_string()).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rook"))
            .env("ROOK_HOME", home)
            .env("ROOK_CONFIG_DIR", home)
            .current_dir(&workspace)
            .args(["--json", "devices"])
            .args(args)
            .output()
            .unwrap()
    };
    let list = || {
        let out = run(&["list"]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["devices"].clone()
    };
    assert_eq!(list(), serde_json::json!([]));
    std::fs::write(local.join("devices.json"), records.to_string()).unwrap();
    assert!(!run(&["revoke", &id[..8]]).status.success());
    let row = &list()[0];
    assert_eq!(row["id"], id);
    assert!(row.get("policy").is_none());
    let out = run(&["revoke", &id]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["revoked"], id);
    assert_eq!(list(), serde_json::json!([]));
    let activity = run(&["activity", "--limit", "1"]);
    assert!(activity.status.success());
    let data: serde_json::Value = serde_json::from_slice(&activity.stdout).unwrap();
    let entry = &data["activity"][0];
    assert_eq!(entry["action"], "revoke");
    assert_eq!(entry["device"], id);
    assert_eq!(entry["ok"], true);
    assert_eq!(entry.as_object().unwrap().len(), 4);
    for limit in ["0", "257"] {
        assert!(!run(&["activity", "--limit", limit]).status.success());
    }
    // Corruption of local history must neither leak its contents nor block revocation.
    std::fs::write(local.join("activity.json"), "sensitive-test-string").unwrap();
    let broken = run(&["activity"]);
    assert!(!broken.status.success() && broken.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&broken.stderr).contains("sensitive-test-string"));
    std::fs::write(local.join("devices.json"), records.to_string()).unwrap();
    assert!(run(&["revoke", &id]).status.success());
    assert_eq!(list(), serde_json::json!([]));
    assert!(!run(&["revoke", &id]).status.success());
}

#[cfg(windows)]
#[test]
fn operator_identity_survives_restart_and_is_never_silently_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let workspace = home.join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let path = home.join("controllers/identity.dpapi");
    let run = |init: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rook"));
        cmd.env("ROOK_HOME", home)
            .env("ROOK_CONFIG_DIR", home)
            .current_dir(&workspace)
            .args(["--json", "devices", "identity"]);
        if init {
            cmd.arg("--init");
        }
        cmd.output().unwrap()
    };
    let missing = run(false);
    assert!(!missing.status.success() && missing.stdout.is_empty());
    assert!(!path.exists());
    let pin = |init| {
        let out = run(init);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(body.as_object().unwrap().len(), 1);
        let pin = body["pin"].as_str().unwrap();
        assert_eq!(hex::decode(pin).unwrap().len(), 32);
        pin.to_owned()
    };
    let original = std::thread::scope(|scope| {
        let first = scope.spawn(|| pin(true));
        let second = pin(true);
        assert_eq!(first.join().unwrap(), second);
        second
    });
    let encrypted = std::fs::read(&path).unwrap();
    assert!(!encrypted.is_empty());
    assert!(!encrypted.windows(18).any(|s| s == b"rook-controller-v1"));
    assert_eq!(pin(false), original);
    assert_eq!(pin(true), original);
    assert_eq!(std::fs::read(&path).unwrap(), encrypted);
    for broken in [encrypted[..16].to_vec(), vec![1; 16385]] {
        std::fs::write(&path, &broken).unwrap();
        for init in [false, true] {
            let out = run(init);
            assert!(!out.status.success() && out.stdout.is_empty());
            assert_eq!(std::fs::read(&path).unwrap(), broken);
        }
    }
}

#[cfg(windows)]
#[test]
fn pairing_rejects_redirection_and_wildcard_before_opening_a_listener() {
    let dir = tempfile::tempdir().unwrap();
    for (bind, reason) in [
        ("127.0.0.1:0", "interactive terminal"),
        ("0.0.0.0:0", "specific local"),
        ("[::ffff:0.0.0.0]:0", "specific local"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_rook"))
            .env("ROOK_HOME", dir.path())
            .env("ROOK_CONFIG_DIR", dir.path())
            .current_dir(dir.path())
            .args(["devices", "pair", "--route", "review", "--bind", bind, "--phone-cert", "missing.der"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(reason), "{err}");
        assert!(!err.contains("rook-pair:v1:"));
        assert!(!dir.path().join("controllers/devices.json").exists());
    }
}

#[cfg(windows)]
#[test]
fn paired_cli_roundtrip() {
    if std::env::var_os("ROOK_CONTROLLER_CLIENT_TEST").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("operator");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .env("ROOK_HOME", &home)
            .env("ROOK_CONFIG_DIR", &home)
            .env("ROOK_CONTROLLER_CLIENT_TEST", "1")
            .current_dir(tmp.path())
            .args(["--exact", "paired_cli_roundtrip", "--nocapture"])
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
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(client_roundtrip());
}

#[cfg(windows)]
async fn client_roundtrip() {
    use rook_core::{
        Config, Rook, Vault,
        remote_agents::{channel::Identity, devices::Registry},
        work::managed,
    };
    use std::{io::Write, process::Stdio, sync::Arc};
    use tokio::{net::TcpListener, sync::RwLock};
    let home = std::env::current_dir().unwrap().join("operator");
    assert_eq!(rook_core::paths::home(), home);
    assert_eq!(rook_core::paths::config_dir(), home);
    std::fs::create_dir(&home).unwrap();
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

    let engine = Arc::new(RwLock::new(Rook::from_parts(
        rook_store::Store::open(home.join("store")).unwrap(),
        Config::load().unwrap(),
        rook_skills::Environment::bare("test", "test", "0.23.2"),
        rook_skills::SkillIndex::default(),
        workspace.clone(),
    )));
    let registry = Registry::operator();
    let host = Identity::initialize_operator().unwrap();
    let client = home.join("client");
    std::fs::create_dir(&client).unwrap();
    let command = |args: &[&str], input: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rook"));
        cmd.current_dir(&client)
            .env("ROOK_HOME", &client)
            .env("ROOK_CONFIG_DIR", &client)
            .args(["--json", "devices"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let data = input.as_bytes().to_vec();
        tokio::task::spawn_blocking(move || {
            let mut child = cmd.spawn().unwrap();
            child.stdin.take().unwrap().write_all(&data).unwrap();
            child.wait_with_output().unwrap()
        })
    };
    let parse = |out: std::process::Output| {
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let init = ["identity", "--init", "--export-cert", "client.der"];
    parse(command(&init, "").await.unwrap());
    assert!(!command(&init, "").await.unwrap().status.success());
    let cert = std::fs::read(client.join("client.der")).unwrap();
    let (offer, invite) = host.invite(&registry, "review").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut join = command(&["join", "--connect", &addr], invite.expose());
    let stream = tokio::select! {
        result=listener.accept()=>result.unwrap().0,
        out=&mut join=>panic!("join failed {out:?}"),
    };
    let (device, receipt) = offer.receive(stream, &cert).await.unwrap().confirm().unwrap();
    receipt.send().await.unwrap();
    let out = join.await.unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains(invite.expose()));
    let paired = parse(out);
    let handle = paired["host"].as_str().unwrap();
    let engine2 = engine.clone();
    let server = tokio::spawn(async move {
        while let Ok((io, _)) = listener.accept().await {
            let _ = host.serve_registered(io, engine2.clone(), Arc::default()).await;
        }
    });
    let action = |args: &[&str], input: &str| {
        let mut all = vec!["control", "--connect", addr.as_str(), "--host", handle];
        all.extend_from_slice(args);
        command(&all, input)
    };
    parse(action(&["probe"], "").await.unwrap());
    assert!(!action(&["provision"], "").await.unwrap().status.success());
    // Each command starts a new process. Only the operator's DPAPI files
    // survive. The UDP node echoes exactly the fields it received.
    let dht = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let config =
        format!("\n[remote_agents.discovery]\nmode='custom'\nbootstrap=['{}']\n", dht.local_addr().unwrap());
    std::fs::OpenOptions::new()
        .append(true)
        .open(home.join("config.toml"))
        .unwrap()
        .write_all(config.as_bytes())
        .unwrap();
    std::fs::write(client.join("config.toml"), config).unwrap();
    let publisher = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rook"));
        cmd.current_dir(&home).args(["--json", "devices", "publish", "--id", &device.id, "--address", &addr]);
        tokio::process::Command::from(cmd)
    };
    let relay = tokio::spawn(async move {
        let mut stored = b"5:nodes0:5:token1:x".to_vec();
        let mut buf = [0; 1201];
        // Lose the first GET. A foreground publisher must recover on its own.
        dht.recv_from(&mut buf).await.unwrap();
        for put in [false, true, false, false] {
            let (n, peer) = dht.recv_from(&mut buf).await.unwrap();
            let args = buf[..n].strip_prefix(b"d1:ad2:id20:").unwrap();
            let tx = args.strip_suffix(b"1:y1:qe").unwrap();
            let (body, tx) = tx.split_at(tx.len() - 8);
            let fields = if put {
                stored = body[20..].strip_suffix(b"e1:q3:put1:t8:").unwrap().to_vec();
                assert!(stored.starts_with(b"1:k32:"));
                &[][..]
            } else {
                assert!(body.ends_with(b"e1:q3:get1:t8:"));
                stored.as_slice()
            };
            let reply =
                [b"d1:rd2:id20:12345678901234567890".as_slice(), fields, b"e1:t8:", tx, b"1:y1:re"].concat();
            dht.send_to(&reply, peer).await.unwrap();
        }
        dht
    });
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut refresh = publisher().arg("--refresh").kill_on_drop(true).stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(refresh.stdout.take().unwrap()).lines();
    let line =
        tokio::time::timeout(Duration::from_secs(15), lines.next_line()).await.unwrap().unwrap().unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["acknowledged"], 1);
    refresh.kill().await.unwrap();
    let resolve = ["control", "--discover", "--host", handle, "probe"];
    assert!(!command(&resolve, "").await.unwrap().status.success());
    for _ in 0..2 {
        assert_eq!(parse(action(&["provision"], "").await.unwrap())["provisioned"], true);
        assert_eq!(parse(command(&resolve, "").await.unwrap())["probe"], "ok");
    }
    let dht = tokio::time::timeout(std::time::Duration::from_secs(5), relay).await.unwrap().unwrap();
    let first = parse(action(&["submit"], "Привет").await.unwrap());
    let id = first["receipt"].as_str().unwrap();
    assert_eq!(parse(action(&["status", id], "").await.unwrap())["receipt"], id);
    let reply = "ёж🦀".repeat(1500);
    {
        let engine = engine.read().await;
        let run = engine.launch_event(id).unwrap();
        managed::update(&engine, run["run"]["id"].as_str().unwrap(), |saved| {
            saved.run.status = rook_proto::work::Status::Completed;
            saved.run.reply = reply.clone();
            Ok(())
        })
        .unwrap();
    }
    assert_eq!(parse(action(&["result", id], "").await.unwrap())["result"], reply);
    // Drop the second page mid-record. The second connection should
    // carry less than the full answer, including TLS framing.
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = proxy.local_addr().unwrap().to_string();
    let interrupted = async |rotate_first: bool| {
        let relay = async {
            use tokio::{
                io::{AsyncReadExt, copy, copy_bidirectional},
                net::TcpStream,
            };
            if rotate_first {
                let (mut client, _) = proxy.accept().await.unwrap();
                let mut upstream = TcpStream::connect(&addr).await.unwrap();
                let (_, received) = copy_bidirectional(&mut client, &mut upstream).await.unwrap();
                assert!(received >= 31 * 4096);
            }
            {
                let (mut client, _) = proxy.accept().await.unwrap();
                let mut upstream = TcpStream::connect(&addr).await.unwrap();
                let (mut cr, mut cw) = client.split();
                let (sr, mut sw) = upstream.split();
                let mut limited = sr.take(8192);
                tokio::select! {
                    sent=copy(&mut limited,&mut cw)=>assert_eq!(sent.unwrap(),8192),
                    _=copy(&mut cr,&mut sw)=>panic!("premature close"),
                }
            }
            let (mut client, _) = proxy.accept().await.unwrap();
            let mut upstream = TcpStream::connect(&addr).await.unwrap();
            let (_, received) = copy_bidirectional(&mut client, &mut upstream).await.unwrap();
            if !rotate_first {
                assert!(received < reply.len() as u64);
            }
        };
        let request = command(&["control", "--connect", &local, "--host", handle, "result", id], "");
        let (out, ()) =
            tokio::time::timeout(std::time::Duration::from_secs(20), async { tokio::join!(request, relay) })
                .await
                .unwrap();
        parse(out.unwrap())
    };
    assert_eq!(interrupted(false).await["result"], reply);
    // Two full registered channels (31 pages each) and a final partial page.
    let unit = "ёж🦀";
    let reply = unit.repeat(2 * 31 * 4096 / unit.len() + 1);
    {
        let engine = engine.read().await;
        let run = engine.launch_event(id).unwrap();
        managed::update(&engine, run["run"]["id"].as_str().unwrap(), |saved| {
            saved.run.reply = reply.clone();
            Ok(())
        })
        .unwrap();
    }
    let long = parse(action(&["result", id], "").await.unwrap());
    assert_eq!(long["receipt"], id);
    assert_eq!(long["result"].as_str().unwrap(), reply);
    // A real disconnect after a planned rotation still has its retry available.
    assert_eq!(interrupted(true).await["result"].as_str().unwrap(), reply);
    const LIMIT: usize = 8 * 1024 * 1024;
    let at_limit = "ёж🦀".repeat(LIMIT / 8);
    assert_eq!(at_limit.len(), LIMIT);
    {
        let engine = engine.read().await;
        let run = engine.launch_event(id).unwrap();
        let run_id = run["run"]["id"].as_str().unwrap();
        managed::update(&engine, run_id, |saved| {
            saved.run.reply = at_limit.clone();
            Ok(())
        })
        .unwrap();
        assert!(
            managed::update(&engine, run_id, |saved| {
                saved.run.reply.push('x');
                Ok(())
            })
            .is_err()
        );
        assert!(managed::read(&engine, run_id).unwrap().run.reply == at_limit);
    }
    let output = action(&["result", id], "").await.unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let actual = parse(output);
    assert!(actual["result"].as_str() == Some(at_limit.as_str()), "8 MiB result changed");
    let second = parse(action(&["submit"], "stop").await.unwrap());
    let pending = second["receipt"].as_str().unwrap();
    parse(action(&["cancel", pending], "").await.unwrap());
    assert!(engine.read().await.launch_event(pending).unwrap()["run"].is_null());
    // Revoke between the GET and its token reply. No PUT may follow.
    let mut pending = publisher().arg("--refresh").kill_on_drop(true).spawn().unwrap();
    let mut buf = [0; 1201];
    let (n, peer) =
        tokio::time::timeout(Duration::from_secs(5), dht.recv_from(&mut buf)).await.unwrap().unwrap();
    let tx = buf[..n].strip_suffix(b"1:y1:qe").unwrap().last_chunk::<8>().unwrap();
    registry.revoke(&device.id).unwrap();
    let token =
        [b"d1:rd2:id20:123456789012345678905:nodes0:5:token1:xe1:t8:".as_slice(), tx, b"1:y1:re"].concat();
    dht.send_to(&token, peer).await.unwrap();
    assert!(!tokio::time::timeout(Duration::from_secs(4), pending.wait()).await.unwrap().unwrap().success());
    assert_eq!(dht.try_recv(&mut buf).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert!(!publisher().output().await.unwrap().status.success());
    assert!(!action(&["probe"], "").await.unwrap().status.success());
    server.abort();
}

#[cfg(windows)]
#[test]
fn revoker_cli_requires_an_independent_pin_and_preserves_pending_on_restart() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let cmd = |home: &std::path::Path, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rook"))
            .env("ROOK_HOME", home)
            .env("ROOK_CONFIG_DIR", home)
            .args(["--json", "devices"])
            .args(args)
            .output()
            .unwrap()
    };
    let parse = |o: std::process::Output| {
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice::<serde_json::Value>(&o.stdout).unwrap()
    };
    let host = parse(cmd(a.path(), &["identity", "--init"]));
    let path = b.path().join("pc.der");
    let file = path.to_str().unwrap();
    let remote = parse(cmd(b.path(), &["identity", "--init", "--export-cert", file]));
    let pin = remote["pin"].as_str().unwrap();
    let trust = |key: &str| {
        cmd(a.path(), &["trust-revoker", "--cert", file, "--pin", key, "--address", "127.0.0.1:9030"])
    };
    let id = "ab".repeat(16);
    let list = serde_json::json!([{"id":id,"route":"home","policy":"a".repeat(64),"host":host["pin"],"phone":"b".repeat(64)}]);
    std::fs::write(a.path().join("controllers/devices.json"), list.to_string()).unwrap();
    assert!(!trust(&"ab".repeat(32)).status.success());
    parse(trust(pin));
    parse(cmd(a.path(), &["revoke", &id]));
    let rows = parse(cmd(a.path(), &["revokers"]));
    assert_eq!(rows["peers"][0]["pending"], 1);
    assert_eq!(rows["peers"][0]["pin"], pin);
    assert!(rows["peers"][0].get("cert").is_none());
    parse(cmd(a.path(), &["forget-revoker", pin]));
    assert_eq!(parse(cmd(a.path(), &["revokers"]))["peers"], serde_json::json!([]));
}
