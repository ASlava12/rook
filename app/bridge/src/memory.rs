//! Single-use project memory transfer. No controller socket, workspace paths,
//! commands or shared authority with the mobile protocol.
use anyhow::{Context, Result, ensure};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, endpoint::presets};
use std::time::Duration;
use tokio::time::timeout;

const PROTOCOL: &[u8] = b"rook-memory/1";
const MAX: usize = 8 * 1024 * 1024;

// Distinct negotiation prevents a pull or offer from silently opting in
// to the opposite direction. Both peers verify the space before reading stdin.
const BOTH: &[u8] = b"rook-memory-duplex/1";

pub async fn duplex(
    ep: &Endpoint,
    addr: EndpointAddr,
    listener: bool,
    space: &[u8],
    source: impl Future<Output = Result<Vec<u8>>>,
) -> Result<Vec<u8>> {
    ensure!(space.len() == 64, "invalid space");
    let conn = if listener {
        loop {
            let incoming = ep.accept().await.context("listener closed")?;
            let Ok(Ok(conn)) = timeout(Duration::from_secs(5), incoming.into_future()).await else {
                continue;
            };
            if conn.remote_id() == addr.id && conn.alpn() == BOTH {
                break conn;
            }
            conn.close(1u32.into(), b"denied");
        }
    } else {
        ep.connect(addr, BOTH).await?
    };
    let (mut tx, mut rx) = if listener {
        timeout(Duration::from_secs(6), conn.accept_bi()).await??
    } else {
        conn.open_bi().await?
    };
    let mut remote = [0; 64];
    if !listener {
        tx.write_all(space).await?;
    }
    timeout(Duration::from_secs(6), rx.read_exact(&mut remote)).await??;
    ensure!(remote == space, "space mismatch");
    if listener {
        tx.write_all(space).await?;
    }
    let data = source.await.inspect_err(|_| conn.close(2u32.into(), b"cancelled"))?;
    ensure!(!data.is_empty() && data.len() <= MAX, "invalid snapshot size");
    // Simultaneous reads are essential for snapshots larger than flow control windows.
    let send = async {
        tx.write_all(&data).await?;
        tx.finish()?;
        ensure!(tx.stopped().await?.is_none(), "receiver stopped");
        Ok::<(), anyhow::Error>(())
    };
    let receive = async {
        let bytes = rx.read_to_end(MAX).await?;
        ensure!(
            !bytes.is_empty() && !bytes.contains(&b'\n') && !bytes.contains(&b'\r'),
            "expected single-line snapshot"
        );
        Ok::<_, anyhow::Error>(bytes)
    };
    let (_, bytes) = tokio::try_join!(send, receive)?;
    Ok(bytes)
}

async fn publish(
    ep: &Endpoint,
    peer: EndpointId,
    space: &[u8],
    source: impl Future<Output = Result<Vec<u8>>>,
) -> Result<()> {
    loop {
        let incoming = ep.accept().await.context("listener closed")?;
        let Ok(Ok(conn)) = timeout(Duration::from_secs(5), incoming.into_future()).await else { continue };
        if conn.remote_id() != peer {
            conn.close(1u32.into(), b"denied");
            continue;
        }
        let (mut tx, mut rx) = timeout(Duration::from_secs(6), conn.accept_bi()).await??;
        ensure!(rx.read_to_end(64).await? == space, "space mismatch");
        // Poll the parent only after the remote identity and requested space match.
        let data = source.await.inspect_err(|_| conn.close(2u32.into(), b"cancelled"))?;
        ensure!(!data.is_empty() && data.len() <= MAX, "invalid snapshot size");
        tx.write_all(&data).await?;
        tx.finish()?;
        ensure!(tx.stopped().await?.is_none(), "receiver stopped");
        return Ok(());
    }
}

// A truncated stdin (e.g. the desktop exited) must never be treated as a snapshot.
#[cfg(any(windows, target_os = "linux"))]
async fn parent_snapshot() -> Result<Vec<u8>> {
    use std::io::{Read, Write};
    println!("REQUEST");
    std::io::stdout().flush()?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new().name("memory-stdin".into()).spawn(move || {
        let data = (|| -> Result<Vec<u8>> {
            let mut input = std::io::stdin().lock();
            let mut length = [0; 4];
            input.read_exact(&mut length)?;
            let n = u32::from_be_bytes(length) as usize;
            ensure!((1..=MAX).contains(&n), "invalid size");
            let mut data = vec![0; n];
            input.read_exact(&mut data)?;
            Ok(data)
        })();
        let _ = tx.send(data);
    })?;
    timeout(Duration::from_secs(12), rx).await??
}

async fn pull(ep: &Endpoint, addr: EndpointAddr, space: &[u8]) -> Result<Vec<u8>> {
    let conn = ep.connect(addr, PROTOCOL).await?;
    let (mut tx, mut rx) = conn.open_bi().await?;
    tx.write_all(space).await?;
    tx.finish()?;
    let data = rx.read_to_end(MAX).await?;
    ensure!(!data.is_empty(), "empty snapshot");
    Ok(data)
}

/// The relay-only mode must never install direct IP transports or public discovery.
/// Return the builder so the isolated relay test can trust its ephemeral certificate.
pub fn route(
    network: &str,
    key: iroh::SecretKey,
    peer: EndpointId,
    sender: bool,
    both: bool,
) -> Result<(iroh::endpoint::Builder, EndpointAddr)> {
    use std::net::SocketAddr;
    ensure!(peer != key.public(), "select another peer");
    let mut addr = EndpointAddr::new(peer);

    let builder = if let Some(value) = network.strip_prefix("--lan=") {
        let socket: SocketAddr = value.parse()?;
        ensure!(
            socket.port() != 0 && !socket.ip().is_unspecified() && !socket.ip().is_multicast(),
            "invalid address"
        );
        addr = addr.with_ip_addr(socket);
        let b = Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled);
        if sender { b.bind_addr(socket)? } else { b }
    } else if let Some(value) = network.strip_prefix("--relay-only=") {
        let relay = crate::private_relay(value)?;
        addr = addr.with_relay_url(relay.clone());
        crate::private_builder(None, relay).clear_ip_transports()
    } else if let Some(value) = network.strip_prefix("--relay=") {
        let relay = crate::private_relay(value)?;
        addr = addr.with_relay_url(relay.clone());
        crate::private_builder(None, relay)
    } else {
        ensure!(network == "--internet", "network selection required");
        let dht = iroh::address_lookup::pkarr::dht::DhtAddressLookup::builder();
        if sender {
            Endpoint::builder(presets::N0).address_lookup(dht)
        } else {
            Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Default)
                .address_lookup(iroh::address_lookup::PkarrResolver::n0_dns())
                .address_lookup(dht.no_publish())
        }
    };
    let mut builder = builder.secret_key(key);
    if sender {
        builder = builder.alpns(vec![if both { BOTH.to_vec() } else { PROTOCOL.to_vec() }]);
    }
    Ok((builder, addr))
}

#[cfg(any(windows, target_os = "linux"))]
pub async fn exchange(args: &[String], key: iroh::SecretKey) -> Result<()> {
    use std::io::Write;
    let [operation, _, space, peer, network] = args else { anyhow::bail!("invalid memory request") };
    ensure!(space.len() == 64 && space.bytes().all(|c| c.is_ascii_hexdigit()), "invalid space");
    let both = matches!(operation.as_str(), "memory-host" | "memory-join");
    let sender = matches!(operation.as_str(), "memory-offer" | "memory-host");
    ensure!(both || sender || operation == "memory-pull", "invalid operation");
    let peer: EndpointId = peer.parse()?;
    let (builder, addr) = route(network, key, peer, sender, both)?;
    let ep = builder.bind().await?;
    if both {
        println!("READY");
        std::io::stdout().flush()?;
        let limit = if sender { 120 } else { 45 };
        let result = timeout(
            Duration::from_secs(limit),
            duplex(&ep, addr, sender, space.as_bytes(), parent_snapshot()),
        )
        .await;
        ep.close().await;
        let bytes = result??;
        let mut output = std::io::stdout().lock();
        output.write_all(b"DATA ")?;
        output.write_all(&bytes)?;
        output.write_all(b"\n")?;
    } else if sender {
        println!("READY");
        std::io::stdout().flush()?;
        let result =
            timeout(Duration::from_secs(120), publish(&ep, peer, space.as_bytes(), parent_snapshot())).await;
        ep.close().await;
        return result?;
    } else {
        let received = timeout(Duration::from_secs(45), pull(&ep, addr, space.as_bytes())).await??;
        std::io::stdout().lock().write_all(&received)?;
    }
    ep.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn local() -> Result<Endpoint> {
        Ok(Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![PROTOCOL.to_vec()])
            .bind()
            .await?)
    }
    #[test]
    fn relay_only_rejects_bad_addresses_without_fallback() {
        for address in [
            "",
            "http://127.0.0.1",
            "https://127.0.0.1:0",
            "https://name@relay.example",
            "https://relay.example/path",
            "https://relay.example?other=1",
        ] {
            let network = format!("--relay-only={address}");
            assert!(
                route(
                    &network,
                    iroh::SecretKey::generate(),
                    iroh::SecretKey::generate().public(),
                    true,
                    false
                )
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn duplex_checks_both_peers_and_space_before_releasing_large_snapshots() -> Result<()> {
        let host = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![BOTH.to_vec()])
            .bind()
            .await?;
        let target = local().await?;
        let stranger = local().await?;
        let space = [b'a'; 64];
        let private = async { panic!("wrong identity or space requested a snapshot") };
        let transfer = async {
            assert!(pull(&target, host.addr(), &space).await.is_err());
            assert!(duplex(&stranger, host.addr(), false, &space, private).await.is_err());
            duplex(&target, host.addr(), false, &space, async { Ok(vec![b'b'; MAX]) }).await
        };
        let (received, returned) = timeout(Duration::from_secs(20), async {
            tokio::try_join!(
                duplex(&host, target.addr(), true, &space, async { Ok(vec![b'a'; MAX]) }),
                transfer
            )
        })
        .await??;
        assert!(received == vec![b'b'; MAX] && returned == vec![b'a'; MAX]);
        let (a, b) = timeout(Duration::from_secs(10), async {
            tokio::join!(
                duplex(&host, target.addr(), true, &space, async { panic!("wrong space") }),
                duplex(&target, host.addr(), false, &[b'b'; 64], async { panic!("wrong space") })
            )
        })
        .await?;
        assert!(a.is_err() && b.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn only_selected_recipient_and_matching_space_receive_bytes() -> Result<()> {
        let host = local().await?;
        let target = local().await?;
        let stranger = local().await?;
        let transfer = async {
            let denied = pull(&stranger, host.addr(), b"work").await;
            assert!(denied.is_err());
            let bytes = pull(&target, host.addr(), b"work").await?;
            ensure!(bytes == b"notes");
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(15), async {
            tokio::try_join!(publish(&host, target.id(), b"work", async { Ok(b"notes".to_vec()) }), transfer)
        })
        .await??;
        let (send, receive) = timeout(Duration::from_secs(10), async {
            tokio::join!(
                publish(&host, target.id(), b"work", async { panic!("snapshot requested for wrong space") }),
                pull(&target, host.addr(), b"personal")
            )
        })
        .await?;
        ensure!(send.is_err() && receive.is_err());
        Ok(())
    }
}
