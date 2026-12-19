#![cfg(windows)]
//! Exercise the real binary and its isolated operator home on loopback.
use rook_core::{
    Vault,
    remote_agents::{
        channel::{Identity, request::Submission},
        devices::Registry,
    },
    work::managed,
};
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

async fn run() {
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
[agent]
model="local"
[models.local]
api="openai"
model="mock"
url="http://127.0.0.1:1/v1"
proxy="direct"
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
    let launch = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rookd"));
        cmd.current_dir(&workspace).args(["--port", "0", "--controller-bind", "127.0.0.1:0"]);
        cmd
    };
    let refused = launch().args(["--bind", "192.0.2.1", "--allow-remote"]).output().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("loopback administrative"), "{refused:?}");
    let log = home.join("listen.log");
    let mut server = Process(launch().stdout(std::fs::File::create(&log).unwrap()).spawn().unwrap());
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
    let task = Submission::new("one".into(), managed::now()).unwrap();
    let ack = channel.submit(&task).await.unwrap();
    assert!(!ack.duplicate);
    assert_eq!(channel.status(&ack.receipt).await.unwrap().receipt, ack.receipt);
    registry.revoke(&paired.id).unwrap();
    assert!(channel.probe().await.is_err());
    assert!(caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.is_err());
    let renewed = enroll(&host, &registry, &caller).await;
    assert_ne!(renewed.id, paired.id);
    assert!(caller.connect_registered(connect().await.unwrap(), &paired, host.pin()).await.is_err());
    let mut fresh = caller.connect_registered(connect().await.unwrap(), &renewed, host.pin()).await.unwrap();
    fresh.probe().await.unwrap();
    assert!(fresh.status(&ack.receipt).await.is_err());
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
    assert!(connect().await.is_err());
}
