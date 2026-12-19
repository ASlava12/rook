//! Loopback only. No public DNS or bootstrap services are required.
use std::net::UdpSocket;
use std::process::Command;
use std::time::Duration;

#[test]
fn discovery_ignores_project_config_and_probes_only_the_operator_list() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path();
    let workspace = home.join("workspace");
    std::fs::create_dir_all(workspace.join(".rook")).unwrap();
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    server.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    let addr = server.local_addr().unwrap();
    let settings = format!("[remote_agents.discovery]\nmode='custom'\nbootstrap=['{addr}','{addr}']\n");
    std::fs::write(workspace.join(".rook/config.toml"), &settings).unwrap();
    let run = |probe| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rook"));
        command
            .env("ROOK_HOME", home)
            .env("ROOK_CONFIG_DIR", home)
            .current_dir(&workspace)
            .args(["--json", "discovery"]);
        if probe {
            command.arg("--probe");
        }
        command.output().unwrap()
    };
    let disabled = run(true);
    assert!(!disabled.status.success());
    assert!(String::from_utf8_lossy(&disabled.stderr).contains("Discovery is off"));
    std::fs::write(home.join("config.toml"), settings).unwrap();
    let preview = run(false);
    assert!(preview.status.success(), "{}", String::from_utf8_lossy(&preview.stderr));
    let preview: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview["bootstrap"], serde_json::json!([addr.to_string()]));
    assert!(preview["probes"].is_null());
    server.set_nonblocking(true).unwrap();
    assert_eq!(server.recv(&mut [0; 100]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    server.set_nonblocking(false).unwrap();

    let responder = std::thread::spawn(move || {
        let mut buf = [0; 512];
        for good in [true, false] {
            let (n, peer) = server.recv_from(&mut buf).unwrap();
            let rest = buf[..n].strip_prefix(b"d1:ad2:id20:").unwrap();
            let rest = rest[20..].strip_prefix(b"e1:q4:ping1:t8:").unwrap();
            let mut tx = rest.strip_suffix(b"1:y1:qe").unwrap().to_vec();
            assert_eq!(tx.len(), 8);
            if !good {
                tx[0] ^= 1;
            }
            let reply = [b"d1:rd2:id20:01234567890123456789e1:t8:".as_slice(), &tx, b"1:y1:re"].concat();
            server.send_to(&reply, peer).unwrap();
        }
    });
    for good in [true, false] {
        let output = run(true);
        assert_eq!(output.status.success(), good, "{}", String::from_utf8_lossy(&output.stderr));
        let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(body["probes"][0]["status"], if good { "reply" } else { "invalid_reply" });
        assert_eq!(body["probes"].as_array().unwrap().len(), 1);
    }
    responder.join().unwrap();
}

#[test]
fn lookup_follows_only_permitted_contacts_and_stops_on_a_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let socket = || {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        s
    };
    let servers = [socket(), socket(), socket()];
    let blocked = socket();
    let [a, b, c] = servers.each_ref().map(|s| s.local_addr().unwrap());
    let other = blocked.local_addr().unwrap();
    let cfg =
        format!("[remote_agents.discovery]\nmode='custom'\nbootstrap=['{a}']\nallowed_peers=['{b}','{c}']\n");
    std::fs::write(dir.path().join("config.toml"), cfg).unwrap();
    let worker = std::thread::spawn(move || {
        let mut ids = None;
        for (i, s) in servers.iter().enumerate() {
            let mut buf = [0; 512];
            let (n, peer) = s.recv_from(&mut buf).unwrap();
            let rest = buf[..n].strip_prefix(b"d1:ad2:id20:").unwrap();
            let args = rest[20..].strip_prefix(b"6:target20:").unwrap();
            let tx =
                args[20..].strip_prefix(b"e1:q9:find_node1:t8:").unwrap().strip_suffix(b"1:y1:qe").unwrap();
            assert_eq!(tx.len(), 8);
            let pair = (rest[..20].to_vec(), args[..20].to_vec());
            assert_eq!(ids.get_or_insert(pair.clone()), &pair);
            let mut nodes = Vec::new();
            for (id, addr) in [[(2, b), (4, other)], [(3, c), (1, a)], [(1, a), (2, b)]][i] {
                nodes.extend_from_slice(&[id; 20]);
                nodes.extend_from_slice(&[127, 0, 0, 1]);
                nodes.extend_from_slice(&addr.port().to_be_bytes());
            }
            let packet = [
                b"d1:rd2:id20:".as_slice(),
                &[i as u8 + 1; 20],
                b"5:nodes52:",
                &nodes,
                b"e1:t8:",
                tx,
                b"1:y1:re",
            ]
            .concat();
            s.send_to(&packet, peer).unwrap();
        }
    });
    let out = Command::new(env!("CARGO_BIN_EXE_rook"))
        .env("ROOK_HOME", dir.path())
        .env("ROOK_CONFIG_DIR", dir.path())
        .current_dir(dir.path())
        .args(["--json", "discovery", "--lookup"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    worker.join().unwrap();
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        body["lookup"],
        serde_json::json!({"queried":3,"replies":3,"referral_replies":2,"filtered":1})
    );
    blocked.set_nonblocking(true).unwrap();
    assert_eq!(blocked.recv(&mut [0; 512]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}
