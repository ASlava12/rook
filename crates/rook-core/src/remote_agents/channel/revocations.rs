//! One revocation per mutually authenticated connection. No route credentials,
//! task requests or registration list are exchanged on this protocol.
use super::super::devices::sync::{Notice, Peer};
use super::*;
use tokio::net::TcpStream;
pub(super) const PROTOCOL: &[u8] = b"rook-revoke/1";

pub(super) async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    registry: Registry,
    host: Pin,
    peer: Pin,
) -> io::Result<()> {
    let notice: Notice =
        serde_json::from_slice(&read_frame(&mut stream, 256).await?).map_err(|_| denied())?;
    let seq = notice.seq;
    tokio::task::spawn_blocking(move || registry.apply_notice(host, peer, notice))
        .await
        .map_err(io::Error::other)??;
    stream.write_u64(seq).await?;
    stream.flush().await?;
    stream.shutdown().await
}

fn permitted(address: &str, automatic: Option<Option<&str>>) -> bool {
    let (Some(peer), Some(local)) = (address.strip_prefix("iroh:"), automatic) else { return true };
    let Some(local) = local else { return false };
    let relay = |value: &str| value.split_once('@').map(|(_, r)| r.to_owned());
    relay(peer) == relay(local)
}

impl Identity {
    pub async fn sync_revocations(self: &Arc<Self>) -> io::Result<usize> {
        self.push_notices(Registry::operator(), None).await
    }

    /// Automatic retries are restricted to the operator's active network.
    /// An explicit manual sync may use all separately preconfigured routes.
    pub async fn sync_revocations_for(self: &Arc<Self>, network: Option<&str>) -> io::Result<usize> {
        self.push_notices(Registry::operator(), Some(network)).await
    }

    async fn push_notices(
        self: &Arc<Self>,
        registry: Registry,
        automatic: Option<Option<&str>>,
    ) -> io::Result<usize> {
        let host = self.pin();
        let snapshot = registry.clone();
        let peers =
            tokio::task::spawn_blocking(move || snapshot.trusted(host)).await.map_err(io::Error::other)??;
        let mut work = tokio::task::JoinSet::new();
        let slots = Arc::new(tokio::sync::Semaphore::new(3));
        for peer in peers.into_iter().filter(|p| !p.pending.is_empty() && permitted(&p.address, automatic)) {
            let slots = slots.clone();
            let identity = self.clone();
            let registry = registry.clone();
            work.spawn(async move {
                let p2p = peer.address.starts_with("iroh:");
                let _permit = if p2p { slots.acquire().await.ok() } else { None };
                let limit = if p2p { Duration::from_secs(36) } else { LIMIT };
                let mut delivered = 0;
                for notice in peer.pending.iter().take(8) {
                    if !matches!(
                        timeout(limit, identity.send_notice(&registry, &peer, notice)).await,
                        Ok(Ok(()))
                    ) {
                        break;
                    }
                    delivered += 1;
                }
                delivered
            });
        }
        let mut delivered = 0;
        while let Some(done) = work.join_next().await {
            delivered += done.map_err(io::Error::other)?;
        }
        Ok(delivered)
    }

    async fn send_notice(&self, registry: &Registry, peer: &Peer, n: &Notice) -> io::Result<()> {
        if let Some(descriptor) = peer.address.strip_prefix("iroh:") {
            // Never fall back to another network when a private tunnel fails.
            #[cfg(any(windows, target_os = "linux"))]
            {
                use std::process::Stdio;
                let exe = std::env::current_exe()?
                    .with_file_name(format!("rook-bridge{}", std::env::consts::EXE_SUFFIX));
                let mut command = tokio::process::Command::new(exe);
                #[cfg(windows)]
                command.creation_flags(0x08000000);
                let mut child = command
                    .args(["revocation-pipe", descriptor])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()?;
                let socket = tokio::io::join(
                    child.stdout.take().ok_or_else(denied)?,
                    child.stdin.take().ok_or_else(denied)?,
                );
                let result = self.exchange_notice(registry, peer, n, socket).await;
                let _ = child.kill().await;
                return result;
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = descriptor;
                return Err(io::Error::other("P2P bridge unavailable"));
            }
        }
        let socket =
            TcpStream::connect(peer.address.parse::<std::net::SocketAddr>().map_err(|_| denied())?).await?;
        self.exchange_notice(registry, peer, n, socket).await
    }
    async fn exchange_notice<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        registry: &Registry,
        peer: &Peer,
        n: &Notice,
        socket: S,
    ) -> io::Result<()> {
        let cert = CertificateDer::from(peer.certificate()?);
        let pin = fingerprint(&cert);
        let connector = TlsConnector::from(Arc::new(client_config(self, cert, PROTOCOL)?));
        let mut stream =
            connector.connect(ServerName::try_from(NAME).map_err(io::Error::other)?, socket).await?;
        verify(stream.get_ref().1, pin, PROTOCOL)?;
        let snapshot = registry.clone();
        let host = self.pin();
        let current =
            tokio::task::spawn_blocking(move || snapshot.trusted(host)).await.map_err(io::Error::other)??;
        if !current
            .iter()
            .any(|p| p.pin == peer.pin && p.address == peer.address && p.pending.first() == Some(n))
        {
            return Err(denied());
        }
        write_frame(&mut stream, &serde_json::to_vec(n).map_err(io::Error::other)?).await?;
        if stream.read_u64().await? != n.seq {
            return Err(denied());
        }
        let (r, p, n) = (registry.clone(), peer.clone(), n.clone());
        tokio::task::spawn_blocking(move || r.acknowledge(&p, &n)).await.map_err(io::Error::other)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_agents::devices::tests::{configure, registry};
    use tokio::net::TcpListener;
    fn identity() -> Arc<Identity> {
        let c = rcgen::generate_simple_self_signed(vec![NAME.to_owned()]).unwrap();
        Arc::new(Identity::new(
            c.cert.der().clone(),
            rustls::pki_types::PrivatePkcs8KeyDer::from(c.key_pair.serialize_der()).into(),
        ))
    }
    fn enroll(reg: &Registry, pc: &Identity, phone: &Identity) -> String {
        let (mut pending, qr) = reg.begin(pc.pin(), "home").unwrap();
        pending.claim(qr.expose(), phone.pin()).unwrap();
        pending.confirm_certificate(phone.public_certificate(), false).unwrap().id
    }
    #[test]
    fn background_delivery_respects_local_discovery_mode() {
        let id = "ab".repeat(32);
        let remote = format!("iroh:{id}");
        let private = format!("{remote}@https://example.org:443");
        assert!(permitted("127.0.0.1:9030", Some(None)));
        assert!(!permitted(&remote, Some(None)));
        assert!(!permitted(&private, Some(None)));
        assert!(permitted(&remote, Some(Some(&id))));
        assert!(!permitted(&private, Some(Some(&id))));
        let network = format!("{id}@https://example.org:443");
        assert!(!permitted(&remote, Some(Some(&network))));
        assert!(permitted(&private, Some(Some(&network))));
        assert!(!permitted(&private, Some(Some("id@https://other.example"))));
        assert!(permitted(&private, None));
    }

    #[tokio::test]
    async fn offline_restart_delivery_and_duplicate_after_pairing() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let (ra, rb) = (registry(a.path()), registry(b.path()));
        configure(&ra, a.path());
        configure(&rb, b.path());
        let (one, two, phone, other) = (identity(), identity(), identity(), identity());
        let id = enroll(&ra, &one, &phone);
        let target = enroll(&rb, &two, &phone);
        let unaffected = enroll(&rb, &two, &other);
        assert_ne!(target, id);
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        drop(socket);
        assert!(ra.trust_revoker(one.pin(), other.pin(), two.public_certificate(), addr).is_err());
        assert!(ra.trust_revoker(one.pin(), phone.pin(), phone.public_certificate(), addr).is_err());
        ra.trust_revoker(one.pin(), two.pin(), two.public_certificate(), addr).unwrap();
        rb.trust_revoker(two.pin(), one.pin(), one.public_certificate(), addr).unwrap();
        // A registered phone cannot use the revocation ALPN. A trusted
        // revoker cannot enter the task protocol, even with a known device ID.
        for (client, protocol) in [(&phone, PROTOCOL), (&one, b"rook-registered/1".as_slice())] {
            let (a, b) = tokio::io::duplex(8192);
            let drain = Default::default();
            let serve = two.accept_controller(a, rb.clone(), &drain);
            let try_role = async {
                let connector =
                    TlsConnector::from(Arc::new(client_config(client, two.cert.clone(), protocol).unwrap()));
                let mut stream = connector.connect(ServerName::try_from(NAME).unwrap(), b).await.unwrap();
                if protocol == PROTOCOL {
                    let n = Notice { seq: 1, phone: hex::encode(other.pin()) };
                    let _ = write_frame(&mut stream, &serde_json::to_vec(&n).unwrap()).await;
                } else {
                    let _ = stream.write_all(&hex::decode(&target).unwrap()).await;
                }
            };
            let (result, _) = tokio::join!(serve, try_role);
            assert!(result.is_err());
        }
        ra.revoke(&id).unwrap();
        assert_eq!(one.push_notices(ra.clone(), None).await.unwrap(), 0);
        let ra = registry(a.path());
        let queued = ra.trusted(one.pin()).unwrap()[0].pending[0].clone();
        assert_eq!(rb.list().unwrap().len(), 2);
        let listener = TcpListener::bind(addr).await.unwrap();
        let serve = async {
            let (stream, _) = listener.accept().await.unwrap();
            assert!(two.accept_controller(stream, rb.clone(), &Default::default()).await.unwrap().is_none());
        };
        let (sent, _) = timeout(Duration::from_secs(12), async {
            tokio::join!(one.push_notices(ra.clone(), None), serve)
        })
        .await
        .unwrap();
        assert_eq!(sent.unwrap(), 1);
        assert_eq!(ra.revocation_peers().unwrap()[0].pending, 0);
        assert_eq!(rb.revocation_peers().unwrap()[0].pending, 0);
        let rb = registry(b.path());
        let left = rb.list().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, unaffected);
        assert!(!left[0].tasks);
        assert!(rb.authorize(&target, two.pin(), phone.pin()).is_err());
        let repaired = enroll(&rb, &two, &phone);
        rb.apply_notice(two.pin(), one.pin(), queued.clone()).unwrap();
        assert!(rb.authorize(&repaired, two.pin(), phone.pin()).is_ok());
        rb.forget_revoker(&hex::encode(one.pin())).unwrap();
        assert!(rb.apply_notice(two.pin(), one.pin(), queued).is_err());
    }
}
