//! Windows integration fixture only. Two roles share a temporary directory
//! and an ephemeral local CA. No test trust settings enter the installed bridge.
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
#[tokio::main(worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use iroh::{EndpointAddr, SecretKey};
    use iroh_relay::tls::CaRootsConfig;
    use rook_bridge::{private_builder, private_relay};
    use std::{io::Write, net::SocketAddr, time::Duration};
    let args: Vec<_> = std::env::args().skip(1).collect();
    ensure!(args.len() == 2);
    let path = std::env::current_exe()?.with_file_name("temporary-relay.der");
    match args[0].as_str() {
        "serve" => {
            let target: SocketAddr = args[1].parse()?;
            ensure!(target.ip().is_loopback());
            let (_, url, server) = iroh::test_utils::run_relay_server_with(false).await?;
            let relay = private_relay(url.as_str().trim_end_matches('/'))?;
            let certs = server.certificates().context("missing test relay certificate")?;
            ensure!(certs.len() == 1);
            std::fs::File::create_new(path)?.write_all(certs[0].as_ref())?;
            let host = private_builder(Some(SecretKey::generate()), relay)
                .clear_ip_transports()
                .ca_roots_config(CaRootsConfig::custom(certs))
                .bind()
                .await?;
            host.online().await;
            println!("{}@{}", host.id(), url.as_str().trim_end_matches('/'));
            std::io::stdout().flush()?;
            let _ = tokio::time::timeout(Duration::from_secs(90), rook_bridge::serve(host, target)).await;
            server.shutdown().await?;
        }
        "revocation-pipe" => {
            let (addr, url) = rook_bridge::destination(&args[1])?;
            let relay = url.context("private relay required")?;
            let ip: std::net::IpAddr = relay.host_str().context("host")?.trim_end_matches('.').parse()?;
            ensure!(ip.is_loopback());
            let roots = CaRootsConfig::custom([std::fs::read(path)?.into()]);
            let client = private_builder(None, relay.clone())
                .clear_ip_transports()
                .ca_roots_config(roots)
                .bind()
                .await?;
            ensure!(addr == EndpointAddr::new(addr.id).with_relay_url(relay));
            rook_bridge::revocation_pipe(&client, addr).await?;
        }
        _ => anyhow::bail!("unexpected fixture mode"),
    }
    Ok(())
}
