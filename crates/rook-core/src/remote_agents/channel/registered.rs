//! Select the registration from the authenticated leaf, never from a
//! plaintext device identifier. No daemon read lock is held across network I/O.
use super::*;
use crate::{Rook, drain::Control};
use tokio::sync::RwLock;

const REGISTERED: &[u8] = b"rook-registered/1";

#[derive(Clone)]
pub(super) enum Engine {
    Standalone(Arc<Rook>),
    Daemon(Arc<RwLock<Rook>>, Arc<Control>),
}
impl Engine {
    pub(super) fn with<T>(&self, f: impl FnOnce(&Rook) -> crate::Result<T>) -> crate::Result<T> {
        match self {
            Self::Standalone(engine) => f(engine),
            Self::Daemon(engine, drain) => {
                let _permit = drain.request()?;
                let guard = engine
                    .try_read()
                    .map_err(|_| crate::CoreError::Other("controller engine busy".into()))?;
                f(&guard)
            }
        }
    }
}

impl Identity {
    /// Confirm the expected registration inside TLS before sending any task.
    pub async fn connect_registered<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: S,
        paired: &enrollment::PairedHost,
        expected: Pin,
    ) -> io::Result<Controller<S>> {
        let mut id = [0; 16];
        hex::decode_to_slice(&paired.id, &mut id).map_err(|_| denied())?;
        if expected == self.pin() || fingerprint(&paired.certificate) != expected {
            return Err(denied());
        }
        let connector =
            TlsConnector::from(Arc::new(client_config(self, paired.certificate.clone(), REGISTERED)?));
        let stream = timeout(LIMIT, async {
            let mut stream =
                connector.connect(ServerName::try_from(NAME).map_err(io::Error::other)?, io).await?;
            verify(stream.get_ref().1, expected, REGISTERED)?;
            stream.write_all(&id).await?;
            stream.flush().await?;
            Ok::<_, io::Error>(stream)
        })
        .await??;
        let mut client = Controller::new(stream);
        client.probe().await?;
        Ok(client)
    }

    /// Obtain the reader key only from the registered, pinned host. The server
    /// chooses the registration from the authenticated connection.
    #[cfg(windows)]
    pub async fn provision_discovery<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: S,
        paired: &enrollment::PairedHost,
        expected: Pin,
    ) -> io::Result<()> {
        let mut channel = self.connect_registered(io, paired, expected).await?;
        let mut stream = channel.stream.take().ok_or_else(denied)?;
        let mut keys = zeroize::Zeroizing::new([0; 64]);
        timeout(LIMIT, async {
            stream.write_u8(DISCOVERY_READER).await?;
            stream.flush().await?;
            stream.read_exact(&mut *keys).await
        })
        .await??;
        crate::remote_agents::discovery::record::local::install_reader(
            expected,
            self.pin(),
            &paired.id,
            &keys,
        )
    }

    /// Take a fresh trust snapshot per connection. Recheck the selected
    /// registration after the handshake and on every subsequent command.
    pub async fn serve_registered<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: S,
        engine: Arc<RwLock<Rook>>,
        drain: Arc<Control>,
    ) -> io::Result<()> {
        if drain.active() {
            return Err(denied());
        }
        let host = self.pin();
        let devices =
            timeout(LIMIT, tokio::task::spawn_blocking(move || Registry::operator().certificates(host)))
                .await?
                .map_err(io::Error::other)??;
        if devices.is_empty() {
            return Err(denied());
        }
        let mut roots = RootCertStore::empty();
        let mut owners = std::collections::BTreeMap::new();
        for (id, der) in devices {
            let cert = CertificateDer::from(der);
            owners.insert(fingerprint(&cert), id);
            roots.add(cert).map_err(io::Error::other)?;
        }
        let acceptor = TlsAcceptor::from(Arc::new(server_with_roots(self, roots, REGISTERED)?));
        let mut stream = timeout(LIMIT, acceptor.accept(io)).await??;
        let state = stream.get_ref().1;
        let leaf = state.peer_certificates().and_then(|c| c.first()).ok_or_else(denied)?;
        let peer = fingerprint(leaf);
        let id = owners.get(&peer).ok_or_else(denied)?;
        verify(state, peer, REGISTERED)?;
        let mut presented = [0; 16];
        timeout(LIMIT, stream.read_exact(&mut presented)).await??;
        if &hex::encode(presented) != id || drain.active() {
            return Err(denied());
        }
        self.process(stream, peer, &Registry::operator(), id, Some(Engine::Daemon(engine, drain))).await
    }
}
