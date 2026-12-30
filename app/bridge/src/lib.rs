//! Carry opaque Rook mTLS frames over an authenticated iroh connection.
//! The only upstream is the operator's fixed controller, never a peer-provided address.
#[cfg(any(windows, target_os = "linux", test))]
pub mod memory;
use anyhow::{Result, ensure};
use iroh::{
    Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl, SecretKey,
    address_lookup::{PkarrResolver, pkarr::dht::DhtAddressLookup},
    endpoint::presets,
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::timeout,
};
const ALPN: &[u8] = b"rook-mtls/1";
const MAX_CONNECTIONS: usize = 8;
const MAX_PER_PEER: usize = 4;
const CONNECT: Duration = Duration::from_secs(22);

/// Authority only. No userinfo, paths or query strings go into QR codes or logon entries.
pub fn private_relay(raw: &str) -> Result<RelayUrl> {
    let authority = raw.strip_prefix("https://").ok_or_else(|| anyhow::anyhow!("expected HTTPS relay"))?;
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    ensure!(
        host.len() <= 253
            && host.split('.').all(|label| (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
        "invalid relay hostname"
    );
    if let Some(port) = port {
        let n = port.parse::<u16>()?;
        ensure!(n != 0 && n.to_string() == port, "invalid port");
    }
    let url: RelayUrl = raw.parse()?;
    ensure!(
        url.host_str().is_some_and(|parsed| parsed.trim_end_matches('.').eq_ignore_ascii_case(host)),
        "ambiguous relay hostname"
    );
    Ok(url)
}

/// No public discovery, default relay map or fallback bootstrap on this path.
pub async fn private_endpoint(key: Option<SecretKey>, relay: RelayUrl) -> Result<Endpoint> {
    Ok(private_builder(key, relay).bind().await?)
}
fn private_mode(relay: RelayUrl) -> RelayMode {
    RelayMode::Custom(RelayMap::from(relay))
}
pub fn private_builder(key: Option<SecretKey>, relay: RelayUrl) -> iroh::endpoint::Builder {
    let mut builder =
        Endpoint::builder(presets::Minimal).clear_address_lookup().relay_mode(private_mode(relay));
    if let Some(key) = key {
        builder = builder.secret_key(key).alpns(vec![ALPN.to_vec()]);
    }
    builder
}

pub fn destination(value: &str) -> Result<(EndpointAddr, Option<RelayUrl>)> {
    let (id, relay) = match value.split_once('@') {
        Some((id, url)) => (id, Some(private_relay(url)?)),
        None => (value, None),
    };
    ensure!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()), "invalid endpoint");
    let mut addr = EndpointAddr::new(id.parse()?);
    if let Some(url) = &relay {
        addr = addr.with_relay_url(url.clone());
    }
    Ok((addr, relay))
}

pub async fn endpoint(key: Option<SecretKey>, bootstrap: Option<SocketAddr>) -> Result<Endpoint> {
    let mut dht = DhtAddressLookup::builder();
    if let Some(addr) = bootstrap {
        ensure!(addr.is_ipv4() && addr.port() != 0, "expected IPv4:port");
        let mut b = mainline::DhtBuilder::default();
        b.bootstrap(&[addr]);
        dht = dht.dht_builder(b);
    }
    let builder = if let Some(key) = key {
        Endpoint::builder(presets::N0).secret_key(key).alpns(vec![ALPN.to_vec()]).address_lookup(dht)
    } else {
        Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Default)
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(dht.no_publish())
    };
    Ok(builder.bind().await?)
}

/// One opaque mTLS exchange over the parent's anonymous pipes.
/// No listening port, local controller socket or phone credentials on this end.
#[cfg(any(windows, target_os = "linux"))]
pub async fn revocation_pipe(ep: &Endpoint, addr: EndpointAddr) -> Result<()> {
    use std::io::Read;
    use tokio::io::AsyncWriteExt;
    let conn = timeout(CONNECT, ep.connect(addr, ALPN)).await??;
    let (mut tx, mut rx) = conn.open_bi().await?;
    // The parent waits for TLS while it holds stdin open. A blocking read
    // owned by Tokio would stall runtime shutdown after an early peer close.
    // This one-shot child owns a separate reader thread until process exit.
    let (feed, mut chunks) = tokio::sync::mpsc::channel(2);
    std::thread::Builder::new().name("revocation-stdin".into()).spawn(move || {
        let mut input = std::io::stdin().lock().take(65536);
        let mut buf = [0; 4096];
        loop {
            match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if feed.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    })?;
    let mut output = tokio::io::stdout();
    let up = async {
        while let Some(bytes) = chunks.recv().await {
            tx.write_all(&bytes).await?;
        }
        tx.finish()?;
        Ok::<(), anyhow::Error>(())
    };
    let down = async {
        let mut buf = [0; 4096];
        let mut left = 65536usize;
        while let Some(n) = rx.read(&mut buf).await? {
            left = left.checked_sub(n).ok_or_else(|| anyhow::anyhow!("revocation response too large"))?;
            output.write_all(&buf[..n]).await?;
            output.flush().await?;
        }
        Ok::<(), anyhow::Error>(())
    };
    timeout(Duration::from_secs(12), async {
        tokio::pin!(down);
        tokio::select! {
            done=&mut down=>done,
            sent=up=>{sent?;down.await},
        }
    })
    .await??;
    Ok(())
}

enum Side {
    Controller,
    Phone,
}

async fn pump(
    mut socket: TcpStream,
    (mut tx, mut rx): (iroh::endpoint::SendStream, iroh::endpoint::RecvStream),
    side: Side,
) -> Result<()> {
    socket.set_nodelay(true)?;
    let (mut input, mut output) = socket.split();
    let up = async {
        tokio::io::copy(&mut input, &mut tx).await?;
        let _ = tx.finish();
        Ok::<_, std::io::Error>(())
    };
    let down = async {
        tokio::io::copy(&mut rx, &mut output).await?;
        tokio::io::AsyncWriteExt::shutdown(&mut output).await
    };
    // A caller may finish writing before reading its response. The controller
    // ending its response, however, always terminates this single-use tunnel.
    timeout(Duration::from_secs(110), async {
        tokio::pin!(up, down);
        tokio::select! {
            result = &mut up => {
                result?;
                if matches!(side, Side::Phone) { down.await?; }
            }
            result = &mut down => {
                result?;
                if matches!(side, Side::Controller) { up.await?; }
            }
        }
        Ok::<_, std::io::Error>(())
    })
    .await??;
    Ok(())
}

#[derive(Default)]
struct PeerLimits(Mutex<HashMap<iroh::EndpointId, Weak<Semaphore>>>);

impl PeerLimits {
    fn reserve(&self, id: iroh::EndpointId) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let mut peers = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // Only permits hold strong references. Bound the table even when
        // ephemeral endpoint IDs change on every login.
        peers.retain(|_, entry| entry.strong_count() != 0);
        let slots = peers.get(&id).and_then(Weak::upgrade).unwrap_or_else(|| {
            let slots = Arc::new(Semaphore::new(MAX_PER_PEER));
            peers.insert(id, Arc::downgrade(&slots));
            slots
        });
        slots.try_acquire_owned().ok()
    }
}

pub async fn serve(ep: Endpoint, target: SocketAddr) -> Result<()> {
    let peers = Arc::new(PeerLimits::default());
    let mut clients = tokio::task::JoinSet::new();
    loop {
        // Reap completed handlers before counting slots. Dropping this set
        // also cancels all forwarding when the listener is stopped.
        let incoming = tokio::select! {
            biased;
            _ = clients.join_next(), if !clients.is_empty() => continue,
            incoming = ep.accept() => match incoming {
                Some(incoming) => incoming,
                None => break,
            }
        };
        if clients.len() >= MAX_CONNECTIONS {
            incoming.refuse();
            continue;
        }
        let peers = peers.clone();
        clients.spawn(async move {
            let conn = timeout(Duration::from_secs(8), incoming.into_future()).await??;
            // This is a fairness quota on transport identity. Rook still
            // authenticates the device and authorizes every command via mTLS.
            let Some(_permit) = peers.reserve(conn.remote_id()) else {
                conn.close(1u32.into(), b"busy");
                return Ok(());
            };
            let stream = timeout(Duration::from_secs(5), conn.accept_bi()).await??;
            let tcp = timeout(Duration::from_secs(3), TcpStream::connect(target)).await??;
            pump(tcp, stream, Side::Controller).await?;
            let _ = timeout(Duration::from_secs(2), conn.closed()).await;
            conn.close(0u32.into(), b"finished");
            Ok::<_, anyhow::Error>(())
        });
    }
    Ok(())
}

// The loopback port is single-use, short-lived, and never handles plaintext.
pub async fn tunnel(ep: &Endpoint, addr: EndpointAddr) -> Result<u16> {
    Ok(observed_tunnel(ep, addr).await?.0)
}

/// Weak connection view. Never expose the peer address, relay URL or identity.
pub struct RouteSample(iroh::endpoint::ConnectionInfo);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Unknown,
    Direct,
    Relay,
}

impl RouteSample {
    pub fn current(&self) -> Route {
        match self.0.selected_path() {
            Some(path) if path.is_relay() => Route::Relay,
            Some(path) if path.is_ip() => Route::Direct,
            _ => Route::Unknown,
        }
    }
}

pub async fn observed_tunnel(ep: &Endpoint, addr: EndpointAddr) -> Result<(u16, RouteSample)> {
    let conn = timeout(CONNECT, ep.connect(addr, ALPN)).await??;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let sample = RouteSample(conn.to_info());
    let endpoint = ep.clone();
    tokio::spawn(async move {
        let _keep_alive = endpoint;
        let (tcp, _) = timeout(Duration::from_secs(5), listener.accept()).await??;
        pump(tcp, conn.open_bi().await?, Side::Phone).await?;
        conn.close(0u32.into(), b"finished");
        Ok::<_, anyhow::Error>(())
    });
    Ok((port, sample))
}

#[cfg(target_os = "android")]
mod android {
    use super::*;
    use jni::{
        JNIEnv,
        objects::{JObject, JString},
    };
    use std::sync::OnceLock;
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    // Kotlin performs open, TLS and the final sample synchronously on one
    // worker. A thread can own at most one observation and it is never shared.
    thread_local! {
        static LAST: std::cell::RefCell<Option<(u16, RouteSample)>> = const { std::cell::RefCell::new(None) };
    }
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_rook_rook_1app_RookNetwork_route(
        _env: JNIEnv,
        _obj: JObject,
        port: i32,
    ) -> i32 {
        std::panic::catch_unwind(|| {
            LAST.with(|slot| {
                let Some((expected, sample)) = slot.take() else { return 0 };
                if port != i32::from(expected) {
                    return 0;
                }
                match sample.current() {
                    Route::Direct => 1,
                    Route::Relay => 2,
                    Route::Unknown => 0,
                }
            })
        })
        .unwrap_or(0)
    }

    // Never mix address books, relay policies or ephemeral identities between networks.
    static CLIENT: tokio::sync::Mutex<Option<(Option<RelayUrl>, Endpoint)>> =
        tokio::sync::Mutex::const_new(None);
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_rook_rook_1app_RookNetwork_open(
        mut env: JNIEnv,
        _obj: JObject,
        peer: JString,
        application: JObject,
    ) -> i32 {
        let open = || -> Result<u16> {
            static APP: OnceLock<jni::objects::GlobalRef> = OnceLock::new();
            if APP.get().is_none() {
                let vm = env.get_java_vm()?;
                let global = env.new_global_ref(&application)?;
                APP.get_or_init(|| {
                    // SAFETY: exactly once before Hickory starts. The application (not Activity)
                    // is held by this JNI global reference for the lifetime of the process.
                    unsafe {
                        ndk_context::initialize_android_context(
                            vm.get_java_vm_pointer().cast(),
                            global.as_obj().as_raw().cast(),
                        );
                    }
                    global
                });
            }
            let value: String = env.get_string(&peer)?.into();
            // A separate instrumentation build can reach only the AVD host.
            // Never enable discovery or a relay in this fixture.
            #[cfg(feature = "emulator-direct")]
            let (addr, relay) = {
                let (id, port) =
                    value.split_once("@emulator:").ok_or_else(|| anyhow::anyhow!("fixture only"))?;
                let port = port.parse::<u16>()?;
                ensure!(port != 0 && id.len() == 64);
                (
                    EndpointAddr::new(id.parse()?).with_ip_addr(SocketAddr::from(([10, 0, 2, 2], port))),
                    None::<RelayUrl>,
                )
            };
            #[cfg(not(feature = "emulator-direct"))]
            let (addr, relay) = destination(&value)?;
            if RT.get().is_none() {
                let _ = RT
                    .set(tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?);
            }
            RT.get()
                .unwrap()
                .block_on(async {
                    let ep = {
                        let mut cache = CLIENT.lock().await;
                        if let Some((_, ep)) = cache.as_ref().filter(|(network, _)| *network == relay) {
                            ep.clone()
                        } else {
                            cache.take();
                            #[cfg(feature = "emulator-direct")]
                            let ep = Endpoint::builder(presets::Minimal)
                                .clear_address_lookup()
                                .relay_mode(RelayMode::Disabled)
                                .bind()
                                .await?;
                            #[cfg(not(feature = "emulator-direct"))]
                            let ep = match &relay {
                                Some(url) => private_endpoint(None, url.clone()).await?,
                                None => endpoint(None, None).await?,
                            };
                            *cache = Some((relay, ep.clone()));
                            ep
                        }
                    };
                    observed_tunnel(&ep, addr).await
                })
                .map(|(port, sample)| {
                    LAST.with(|slot| slot.replace(Some((port, sample))));
                    port
                })
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(open)).ok().and_then(Result::ok).unwrap_or(0)
            as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[tokio::test]
    async fn private_network_is_isolated() -> Result<()> {
        let id = SecretKey::generate().public();
        let relay = private_relay("https://127.0.0.1:37891")?;
        let (addr, url) = destination(&format!("{id}@https://127.0.0.1:37891"))?;
        assert_eq!(addr, EndpointAddr::new(id).with_relay_url(relay.clone()));
        assert_eq!(url, Some(relay.clone()));
        assert!(destination(&id.to_string())?.1.is_none());
        for bad in [
            "",
            "http://host",
            "https://host:0",
            "https://host:65536",
            "https://127.1",
            "https://u@host",
            "https://host/path",
            "https://host?p=1",
            "https://host#tag",
            "https://bad host",
            "https://host:443@https://other",
        ] {
            assert!(destination(&format!("{id}@{bad}")).is_err(), "{bad}");
        }
        for key in [None, Some(SecretKey::generate())] {
            let ep = private_endpoint(key, relay.clone()).await?;
            assert_eq!(private_mode(relay.clone()).relay_map().urls::<Vec<_>>(), vec![relay.clone()]);
            assert!(ep.address_lookup()?.is_empty());
            ep.close().await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn loopback_no_public_infrastructure() -> Result<()> {
        let server = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await?;
        let client = Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled).bind().await?;
        let target = TcpListener::bind("127.0.0.1:0").await?;
        let addr = server.addr();
        let handle = tokio::spawn(serve(server, target.local_addr()?));
        let (port, sample) = observed_tunnel(&client, addr).await?;
        let mut caller = TcpStream::connect(("127.0.0.1", port)).await?;
        caller.write_all(b"request").await?;
        let (mut host, _) = timeout(Duration::from_secs(6), target.accept()).await??;
        let mut buf = [0; 7];
        host.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"request");
        host.write_all(b"success").await?;
        caller.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"success");
        assert_eq!(sample.current(), Route::Direct);
        handle.abort();
        Ok(())
    }

    async fn local_endpoint() -> Result<Endpoint> {
        Ok(Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await?)
    }

    async fn through(
        client: &Endpoint,
        addr: &EndpointAddr,
        target: &TcpListener,
    ) -> Result<(TcpStream, TcpStream)> {
        let port = tunnel(client, addr.clone()).await?;
        let mut caller = TcpStream::connect(("127.0.0.1", port)).await?;
        caller.write_all(b"hello").await?;
        let (mut host, _) = timeout(Duration::from_secs(4), target.accept()).await??;
        let mut buf = [0; 5];
        host.read_exact(&mut buf).await?;
        ensure!(&buf == b"hello");
        Ok((caller, host))
    }

    #[tokio::test]
    async fn quotas_release_slots_and_listener_shutdown_stops_forwarding() -> Result<()> {
        timeout(Duration::from_secs(35), async {
            let server = local_endpoint().await?;
            let addr = server.addr();
            let target = TcpListener::bind("127.0.0.1:0").await?;
            let handler = tokio::spawn(serve(server, target.local_addr()?));
            let (a, b, c) = (local_endpoint().await?, local_endpoint().await?, local_endpoint().await?);
            let mut active = Vec::new();
            for _ in 0..MAX_PER_PEER {
                active.push(through(&a, &addr, &target).await?);
            }
            // Stop the fifth stream before opening a socket at the controller.
            if let Ok(extra) = a.connect(addr.clone(), ALPN).await {
                let reason = timeout(Duration::from_secs(3), extra.closed()).await?;
                assert!(reason.to_string().contains("busy"), "{reason}");
            }
            assert!(timeout(Duration::from_millis(150), target.accept()).await.is_err());
            for _ in MAX_PER_PEER..MAX_CONNECTIONS {
                active.push(through(&b, &addr, &target).await?);
            }
            assert!(timeout(Duration::from_secs(4), c.connect(addr.clone(), ALPN)).await?.is_err());
            let (mut caller, mut host) = active.remove(0);
            host.write_all(b"last response").await?;
            drop(host);
            let mut data = Vec::new();
            timeout(Duration::from_secs(4), caller.read_to_end(&mut data)).await??;
            assert_eq!(data, b"last response");
            // Caller intentionally stays open. Receipt of the response must
            // end the tunnel without waiting for the full traffic timeout.
            tokio::time::sleep(Duration::from_millis(2200)).await;
            active.push(through(&a, &addr, &target).await?);
            let (caller, host) = &mut active[0];
            host.write_all(b"ok").await?;
            let mut reply = [0; 2];
            caller.read_exact(&mut reply).await?;
            assert_eq!(&reply, b"ok");
            handler.abort();
            assert!(handler.await.unwrap_err().is_cancelled());
            for (_, mut host) in active {
                let read = timeout(Duration::from_secs(3), host.read(&mut reply)).await?;
                assert!(matches!(read, Err(_) | Ok(0)));
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn phone_half_close_does_not_discard_the_controller_response() -> Result<()> {
        timeout(Duration::from_secs(15), async {
            let server = local_endpoint().await?;
            let addr = server.addr();
            let target = TcpListener::bind("127.0.0.1:0").await?;
            let handler = tokio::spawn(serve(server, target.local_addr()?));
            let client = local_endpoint().await?;
            let (mut caller, mut host) = through(&client, &addr, &target).await?;
            caller.shutdown().await?;
            assert_eq!(host.read(&mut [0]).await?, 0);
            let payload = vec![47; 32768];
            host.write_all(&payload).await?;
            host.shutdown().await?;
            let mut result = Vec::new();
            caller.read_to_end(&mut result).await?;
            assert_eq!(result, payload);
            handler.abort();
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }
}
