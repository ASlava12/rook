//! Isolated Android emulator fixture. Only the local Rook controller can be targeted.
use anyhow::{Result, ensure};
use iroh::{Endpoint, RelayMode, endpoint::presets};
use std::{io::Write, net::SocketAddr, time::Duration};

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let target: SocketAddr = std::env::args().nth(1).expect("controller").parse()?;
    ensure!(target.ip().is_loopback() && target.port() != 0);
    let server = Endpoint::builder(presets::Minimal)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")?
        .clear_address_lookup()
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![b"rook-mtls/1".to_vec()])
        .bind()
        .await?;
    let sockets = server.bound_sockets();
    ensure!(sockets.len() == 1 && sockets[0].ip().is_loopback());
    println!("{}@emulator:{}", server.id(), sockets[0].port());
    std::io::stdout().flush()?;
    tokio::time::timeout(Duration::from_secs(300), rook_bridge::serve(server, target)).await??;
    Ok(())
}
