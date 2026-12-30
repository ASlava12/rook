use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::task::JoinSet;

const MAX_CLIENTS: usize = 8;

pub(crate) async fn start(
    state: Arc<crate::AppState>,
    addr: SocketAddr,
    device: Option<String>,
    file_device: Option<String>,
    rights: crate::chat::mobile::Rights,
    peer: Option<String>,
) -> anyhow::Result<tokio::task::JoinHandle<()>> {
    if addr.ip().is_unspecified() || addr.ip().is_multicast() || addr.ip().to_canonical().is_unspecified() {
        anyhow::bail!("controller bind address must be a specific unicast IP");
    }

    if device
        .iter()
        .chain(file_device.iter())
        .any(|s| s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        anyhow::bail!("expected a registration ID from rook devices list");
    }
    // Loaded exactly once; never log identity material or its error details.
    let identity = tokio::task::spawn_blocking(rook_core::remote_agents::channel::Identity::operator)
        .await
        .map_err(|_| anyhow::anyhow!("identity load task failed"))?
        .map_err(|_| {
            anyhow::anyhow!("controller identity unavailable. Initialize with rook devices identity --init")
        })?;
    let identity = Arc::new(identity);

    let network = peer.clone();
    let access = Some({
        Arc::new(crate::chat::mobile::Access { state: state.clone(), device, file_device, rights, peer })
            as Arc<dyn rook_core::remote_agents::channel::SessionAccess>
    });
    let listener = TcpListener::bind(addr).await?;
    println!("rook controller: {}", listener.local_addr()?);

    Ok(tokio::spawn(async move {
        // Owned by this task: aborting the parent drops the set and aborts clients.
        let mut clients: JoinSet<()> = JoinSet::new();
        let sync = async {
            loop {
                if !state.drain.active() {
                    let _ = identity.sync_revocations_for(network.as_deref()).await;
                }
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        };
        tokio::pin!(sync);
        loop {
            tokio::select! {
                _ = &mut sync => break,
                joined = clients.join_next(), if !clients.is_empty() => {
                    let _ = joined;
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _peer)) => {
                            // A finished handler may still be queued when accept wins select.
                            // Count live clients so the next connection can reuse its slot.
                            while clients.try_join_next().is_some() {}
                            // Drain rejects new work but keeps the loop alive.
                            if state.drain.active() || clients.len() >= MAX_CLIENTS {
                                drop(stream);
                                continue;
                            }
                            let identity = identity.clone();
                            let rook = state.rook.clone();
                            let drain = state.drain.clone();
                            let access=access.clone();
                            clients.spawn(async move {
                                let _ = identity.serve_with_sessions(stream, rook, drain,access).await;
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
