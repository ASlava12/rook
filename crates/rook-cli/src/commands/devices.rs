#[cfg(windows)]
mod client;
#[cfg(any(windows, target_os = "linux"))]
mod pair;
use crate::args::DevicesCmd;
use anyhow::Result;
use rook_core::remote_agents::devices::Registry;

pub(crate) fn run(command: DevicesCmd, json: bool) -> Result<()> {
    let registry = Registry::operator();
    match command {
        #[cfg(any(windows, target_os = "linux"))]
        DevicesCmd::TrustRevoker { cert, pin, address } => {
            use std::io::Read;
            let mut fingerprint = [0; 32];
            hex::decode_to_slice(&pin, &mut fingerprint)?;
            let mut der = Vec::new();
            std::fs::File::open(cert)?.take(4097).read_to_end(&mut der)?;
            let host = rook_core::remote_agents::channel::Identity::operator()?;
            registry.trust_revoker_at(host.pin(), fingerprint, &der, address.clone())?;
            if json {
                println!("{}", serde_json::json!({"trusted":pin,"address":address}));
            } else {
                println!("Trusted {pin} at {address} for phone revocations only.");
            }
        }
        DevicesCmd::ForgetRevoker { pin } => {
            registry.forget_revoker(&pin.to_ascii_lowercase())?;
            if json {
                println!("{}", serde_json::json!({"removed":pin}));
            } else {
                println!("Removed revocation peer {pin}.");
            }
        }
        DevicesCmd::Revokers => {
            let peers = registry.revocation_peers()?;
            if json {
                println!("{}", serde_json::json!({"peers":peers}));
            } else if peers.is_empty() {
                println!("No trusted revocation peers.");
            } else {
                for p in peers {
                    println!("{}  {}  pending {}  missed {}", p.pin, p.address, p.pending, p.missed);
                }
            }
        }
        #[cfg(any(windows, target_os = "linux"))]
        DevicesCmd::SyncRevocations => {
            let identity = std::sync::Arc::new(rook_core::remote_agents::channel::Identity::operator()?);
            let sent = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(identity.sync_revocations())?;
            let peers = registry.revocation_peers()?;
            let pending: usize = peers.iter().map(|p| p.pending).sum();
            if json {
                println!("{}", serde_json::json!({"delivered":sent,"pending":pending,"peers":peers}));
            } else {
                println!("Delivered {sent}, pending {pending}. Check devices revokers for missed notices.");
            }
        }
        #[cfg(any(windows, target_os = "linux"))]
        DevicesCmd::Identity { init, export_cert } => {
            use anyhow::Context;
            use rook_core::remote_agents::channel::Identity;
            let identity = if init {
                Identity::initialize_operator().context("Cannot initialize the controller identity")?
            } else {
                Identity::operator().context(
                    "Cannot read the controller identity. For first use run rook devices identity --init",
                )?
            };
            if let Some(path) = export_cert {
                use std::io::Write;
                std::fs::File::create_new(&path)
                    .with_context(|| format!("Cannot create {}", path.display()))?
                    .write_all(identity.public_certificate())?;
            }
            let pin = hex::encode(identity.pin());
            if json {
                println!("{}", serde_json::json!({"pin":pin}));
            } else {
                println!("Controller certificate SHA-256  {pin}");
            }
        }
        #[cfg(any(windows, target_os = "linux"))]
        DevicesCmd::Pair { route, bind, phone_cert, tasks } => {
            pair::run(&registry, &route, bind, &phone_cert, json, tasks)?
        }
        #[cfg(windows)]
        DevicesCmd::Join { connect } => client::join(connect, json)?,
        #[cfg(windows)]
        DevicesCmd::Publish { id, address, refresh } => client::publish(&id, address, refresh, json)?,
        #[cfg(windows)]
        DevicesCmd::Control { connect, discover: _, host, action } => {
            client::control(connect, &host, action, json)?
        }
        DevicesCmd::Activity { limit } => {
            let entries: Vec<_> = registry.activity()?.into_iter().rev().take(usize::from(limit)).collect();
            if json {
                println!("{}", serde_json::json!({"activity":entries}));
            } else if entries.is_empty() {
                println!("No controller activity recorded.");
            } else {
                for entry in entries {
                    println!(
                        "{}  {}  {:?}  {}",
                        entry.time,
                        entry.device,
                        entry.action,
                        if entry.ok { "ok" } else { "failed" }
                    );
                }
            }
        }
        DevicesCmd::List => {
            let devices = registry.list()?;
            if json {
                let rows: Vec<_> = devices
                    .iter()
                    .map(|d| {
                        serde_json::json!({
                            "id":d.id,"route":d.route,"host":d.host,"phone":d.phone,"tasks":d.tasks
                        })
                    })
                    .collect();
                println!("{}", serde_json::json!({"devices":rows}));
            } else if devices.is_empty() {
                println!("No registered controllers.");
            } else {
                for d in devices {
                    println!(
                        "{}  {}  phone {}  host {}  tasks {}",
                        d.id,
                        d.route,
                        d.phone,
                        d.host,
                        if d.tasks { "on" } else { "off" }
                    );
                }
            }
        }
        DevicesCmd::Tasks { id, state } => {
            let enabled = state == "on";
            registry.set_tasks(&id, enabled)?;
            if json {
                println!("{}", serde_json::json!({"id":id,"tasks":enabled}));
            } else {
                println!("Controller {id} tasks {state}.");
                if !enabled {
                    println!("Check running tasks separately. This does not cancel them.");
                }
            }
        }
        DevicesCmd::Revoke { id } => {
            registry.revoke(&id)?;
            if json {
                println!("{}", serde_json::json!({"revoked":id}));
            } else {
                println!("Revoked controller {id}.");
            }
        }
    }
    Ok(())
}
