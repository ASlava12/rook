use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::task::JoinSet;

const MAX_CLIENTS: usize = 8;

pub(crate) async fn start(
    state: Arc<crate::AppState>,
    addr: SocketAddr,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    if addr.ip().is_unspecified() || addr.ip().is_multicast() || addr.ip().to_canonical().is_unspecified() {
        anyhow::bail!("controller bind address must be a specific unicast IP");
    }

    // Loaded exactly once; never log identity material or its error details.
    let identity = tokio::task::spawn_blocking(rook_core::remote_agents::channel::Identity::operator)
        .await
        .map_err(|_| anyhow::anyhow!("identity load task failed"))?
        .map_err(|_| {
            anyhow::anyhow!("controller identity unavailable. Initialize with rook devices identity --init")
        })?;
    let identity = Arc::new(identity);

    let listener = TcpListener::bind(addr).await?;
    println!("rook controller: {}", listener.local_addr()?);

    Ok(tokio::spawn(async move {
        // Owned by this task: aborting the parent drops the set and aborts clients.
        let mut clients: JoinSet<()> = JoinSet::new();
        loop {
            tokio::select! {
                joined = clients.join_next(), if !clients.is_empty() => {
                    let _ = joined;
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            // Drain rejects new work but keeps the loop alive.
                            if state.drain.active() || clients.len() >= MAX_CLIENTS {
                                drop(stream);
                                continue;
                            }
                            let identity = identity.clone();
                            let rook = state.rook.clone();
                            let drain = state.drain.clone();
                            clients.spawn(async move {
                                let _ = identity.serve_registered(stream, rook, drain).await;
                            });
                        }
                        Err(_) => {
                            // Back off so transient accept failures cannot spin.
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
            }
        }
    }))
}
