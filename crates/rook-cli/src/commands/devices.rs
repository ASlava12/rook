#[cfg(windows)]
mod client;
#[cfg(windows)]
mod pair;
use crate::args::DevicesCmd;
use anyhow::Result;
use rook_core::remote_agents::devices::Registry;

pub(crate) fn run(command: DevicesCmd, json: bool) -> Result<()> {
    let registry = Registry::operator();
    match command {
        #[cfg(windows)]
        DevicesCmd::Identity { init, export_cert } => {
            use anyhow::Context;
            use rook_core::remote_agents::channel::Identity;
            let identity = if init {
                Identity::initialize_operator()
                    .context("Cannot initialize the Windows controller identity")?
            } else {
                Identity::operator().context("Cannot read the Windows controller identity. For first use run rook devices identity --init")?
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
        #[cfg(windows)]
        DevicesCmd::Pair { route, bind, phone_cert } => {
            pair::run(&registry, &route, bind, &phone_cert, json)?
        }
        #[cfg(windows)]
        DevicesCmd::Join { connect } => client::join(connect, json)?,
        #[cfg(windows)]
        DevicesCmd::Publish { id, address, refresh } => client::publish(&id, address, refresh, json)?,
        #[cfg(windows)]
        DevicesCmd::Control { connect, discover: _, host, action } => {
            client::control(connect, &host, action, json)?
        }
        DevicesCmd::List => {
            let devices = registry.list()?;
            if json {
                let rows: Vec<_> = devices
                    .iter()
                    .map(|d| {
                        serde_json::json!({
                            "id":d.id,"route":d.route,"host":d.host,"phone":d.phone
                        })
                    })
                    .collect();
                println!("{}", serde_json::json!({"devices":rows}));
            } else if devices.is_empty() {
                println!("No registered controllers.");
            } else {
                for d in devices {
                    println!("{}  {}  phone {}  host {}", d.id, d.route, d.phone, d.host);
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
