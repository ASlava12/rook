//! Host companion for Flutter and Linux terminals. No administrative network API.
#[cfg(not(any(windows, target_os = "linux")))]
fn main() {}

#[cfg(any(windows, target_os = "linux"))]
fn main() -> anyhow::Result<()> {
    host::main()
}

#[cfg(any(windows, target_os = "linux"))]
mod host {
    use anyhow::{Context, Result, ensure};
    use rook_core::remote_agents::{channel::Identity, devices::Registry};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::{io::Write, net::SocketAddr, time::Duration};
    use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};

    fn send(msg: serde_json::Value) -> Result<()> {
        println!("{msg}");
        std::io::stdout().flush()?;
        Ok(())
    }

    fn setup(root: &str) -> Result<()> {
        let path = rook_core::paths::config_file();
        let original = std::fs::read_to_string(&path)?;
        let config = rook_core::Config::load_from(path.clone())?;
        ensure!(
            !config.inbound.enabled
                && !config.remote_agents.enabled
                && config.inbound.routes.is_empty()
                && config.remote_agents.routes.is_empty(),
            "Use an existing route or configure a new route in config.toml"
        );
        let project = std::fs::canonicalize(root)?;
        ensure!(project.is_dir(), "Choose a project directory");
        let folder = serde_json::to_string(project.to_str().context("Unsupported path")?)?;
        let text = format!(
            "{original}\n[remote_agents]\nenabled=true\nroutes=['phone']\n[inbound]\nenabled=true\n[inbound.routes.phone]\nworkspace={folder}\nsecret='rook_mobile_link'\ntask='Handle the paired owner request in text within this project. Report what you did and any blockers.'\nautonomous=false\nmax_iterations=12\nmax_tokens=65536\nmax_seconds=600\n"
        );
        let dir = path.parent().context("Missing config directory")?;
        let mut next = tempfile::NamedTempFile::new_in(dir)?;
        next.write_all(text.as_bytes())?;
        next.as_file().sync_all()?;
        let parsed = rook_core::Config::load_from(next.path().to_owned())
            .context("Configure your existing inbound and remote_agents sections manually")?;
        ensure!(
            parsed.remote_agents.errors().is_empty() && parsed.inbound.errors().is_empty(),
            "Invalid route"
        );
        let mut vault = rook_core::Vault::load()?;
        let name = "rook_mobile_link";
        let mut key = String::new();
        std::io::stdin().read_line(&mut key)?;
        let key = key.trim();
        ensure!(key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()), "Invalid key");
        ensure!(std::fs::read_to_string(&path)? == original, "Configuration changed");
        if !vault.named().iter().any(|entry| entry.name == name) {
            vault.keep(name, key)?;
        }
        next.persist(&path)?;
        Ok(())
    }

    pub fn main() -> Result<()> {
        let mut args = std::env::args().skip(1);
        let mode = args.next().context("Expected routes, setup or pair")?;
        if mode == "routes" {
            let path = rook_core::paths::config_file();
            let config = rook_core::Config::load_from(path.clone())?;
            let rows=config.inbound.routes.iter().filter(|(k,_)|
                config.remote_agents.enabled && config.inbound.enabled && config.remote_agents.routes.contains(*k))
                .map(|(name,r)|json!({"route":name,"workspace":r.workspace,"autonomous":r.autonomous,"task":r.task}))
                .collect::<Vec<_>>();
            return send(json!({"routes":rows,"path":path,"inbox":rook_core::paths::home().join("phone-inbox")}));
        }
        if mode == "setup" {
            return setup(&args.next().context("Select a folder")?);
        }
        ensure!(mode == "pair", "Unknown operation");
        let addr: SocketAddr = args.next().context("Missing IP")?.parse()?;
        ensure!(
            addr.is_ipv4() && !addr.ip().is_unspecified() && !addr.ip().is_multicast() && addr.port() != 0,
            "Choose a specific interface"
        );
        let route = args.next().context("Missing route")?;
        let registry = Registry::operator();
        let host = Identity::operator()?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            let (offer, invite) = host.invite(&registry, &route)?;
            let listener = TcpListener::bind(addr).await?;
            send(json!({"invite":invite.expose()}))?;
            let (pending, tasks) = timeout(Duration::from_secs(300), async {
                let (mut socket, _) = listener.accept().await?;
                drop(listener);
                // Public DER only. The invite is sent inside pinned mutual TLS.
                let mut der = vec![0; socket.read_u16().await? as usize];
                ensure!((1..=4096).contains(&der.len()), "Invalid phone identity");
                socket.read_exact(&mut der).await?;
                let pending = offer.receive(socket, &der).await?;
                let pin = hex::encode(Sha256::digest(&der));
                send(json!({"fingerprint":pin}))?;
                let input = tokio::task::spawn_blocking(|| {
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line).map(|_| line)
                })
                .await??;
                let (suffix, permission) = input.trim().split_once(' ').context("Missing task permission")?;
                ensure!(suffix == &pin[56..], "Registration declined");
                ensure!(matches!(permission, "on" | "off"), "Invalid task permission");
                Ok::<_, anyhow::Error>((pending, permission == "on"))
            })
            .await??;
            let (device, receipt) = pending.confirm_with_tasks(tasks)?;
            let confirmed = receipt.send_confirmed().await.with_context(|| {
                format!("Phone receipt not confirmed. Registration saved. Check it before retrying or revoke with rook devices revoke {}",device.id)
            })?;
            send(json!({"registered":device.id,"confirmed":confirmed}))
        })
    }
}
