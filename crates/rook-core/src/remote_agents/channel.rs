//! Controller TLS over an already connected stream. No listener or fallback.
//! Task admission is opt-in and separate from probe-only streams.
pub mod enrollment;
mod registered;
pub mod request;
mod revocations;
use registered::Engine;
use request::{Accepted, Lookup, LookupReply, Query, Submission, TaskAction, TaskView, WireQuery};
#[cfg(windows)]
const DISCOVERY_READER: u8 = 5;
const SESSIONS: u8 = 6;
pub type SessionResponse =
    std::pin::Pin<Box<dyn std::future::Future<Output = io::Result<serde_json::Value>> + Send>>;
pub trait SessionAccess: Send + Sync {
    fn request(&self, grant: ChatGrant, workspace: std::path::PathBuf, body: Vec<u8>) -> SessionResponse;
}
const QUERY: u8 = 4;
const MAX_QUERY: usize = 512;
const MAX_VIEW: usize = 32768;
const SUBMIT: u8 = 3;
const MAX_REQUEST: usize = 65536;
const MAX_ACK: usize = 256;
const COMMANDS_PER_CHANNEL: usize = 32;

async fn read_frame<S: AsyncRead + Unpin>(io: &mut S, limit: usize) -> io::Result<Vec<u8>> {
    let len = io.read_u32().await? as usize;
    if !(1..=limit).contains(&len) {
        return Err(denied());
    }
    let mut bytes = vec![0; len];
    io.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn write_frame<S: AsyncWrite + Unpin>(io: &mut S, bytes: &[u8]) -> io::Result<()> {
    io.write_u32(u32::try_from(bytes.len()).map_err(|_| denied())?).await?;
    io.write_all(bytes).await?;
    io.flush().await
}
#[cfg(any(windows, target_os = "linux"))]
mod local;
use super::{
    devices::{ChatGrant, Registry, audit::Action as AuditAction},
    pairing::Pin,
};
use rustls::pki_types::{PrivateKeyDer, ServerName};
use sha2::{Digest, Sha256};
use std::io;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Duration, timeout};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::{self, RootCertStore};

fn server_config(
    identity: &Identity,
    peer: CertificateDer<'static>,
    protocol: &[u8],
) -> io::Result<rustls::ServerConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(peer).map_err(io::Error::other)?;

    server_with_roots(identity, roots, protocol)
}

fn server_with_roots(
    identity: &Identity,
    roots: RootCertStore,
    protocol: &[u8],
) -> io::Result<rustls::ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier =
        rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .map_err(io::Error::other)?;

    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.cert.clone()], identity.key.clone_key())
        .map_err(io::Error::other)?;

    config.alpn_protocols = vec![protocol.to_vec()];
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;

    Ok(config)
}

fn client_config(
    identity: &Identity,
    peer: CertificateDer<'static>,
    protocol: &[u8],
) -> io::Result<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let mut roots = RootCertStore::empty();
    roots.add(peer).map_err(io::Error::other)?;

    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_client_auth_cert(vec![identity.cert.clone()], identity.key.clone_key())
        .map_err(io::Error::other)?;

    config.alpn_protocols = vec![protocol.to_vec()];
    config.resumption = rustls::client::Resumption::disabled();
    config.enable_early_data = false;

    Ok(config)
}

const PROTOCOL: &[u8] = b"rook-controller/1";
const NAME: &str = "controller.rook.invalid";
const LIMIT: Duration = Duration::from_secs(10);
const PING: u8 = 1;
const PONG: u8 = 2;

pub struct Identity {
    cert: CertificateDer<'static>,
    key: zeroize::Zeroizing<PrivateKeyDer<'static>>,
}

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "controller authentication failed")
}

fn fingerprint(cert: &CertificateDer<'_>) -> Pin {
    Sha256::digest(cert.as_ref()).into()
}

fn verify(connection: &rustls::CommonState, expected: Pin, protocol: &[u8]) -> io::Result<()> {
    if connection.alpn_protocol() != Some(protocol)
        || connection.protocol_version() != Some(rustls::ProtocolVersion::TLSv1_3)
        || !matches!(connection.peer_certificates(),Some([leaf]) if fingerprint(leaf)==expected)
    {
        return Err(denied());
    }
    Ok(())
}

async fn registry_authorize(registry: &Registry, id: &str, host: Pin, peer: Pin) -> io::Result<String> {
    let registry = registry.clone();
    let id = id.to_owned();
    timeout(LIMIT, tokio::task::spawn_blocking(move || registry.authorize(&id, host, peer)))
        .await?
        .map_err(io::Error::other)?
}

impl Identity {
    pub fn new(cert: CertificateDer<'static>, key: PrivateKeyDer<'static>) -> Self {
        Self { cert, key: zeroize::Zeroizing::new(key) }
    }
    pub fn pin(&self) -> Pin {
        fingerprint(&self.cert)
    }

    /// The expected host pin originates from the local scan. Do not send the
    /// client certificate to a host supplied only by discovery.
    pub async fn connect<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: S,
        host: CertificateDer<'static>,
        expected: Pin,
    ) -> io::Result<Controller<S>> {
        if fingerprint(&host) != expected || expected == self.pin() {
            return Err(denied());
        }
        let connector = TlsConnector::from(Arc::new(client_config(self, host, PROTOCOL)?));
        let stream =
            timeout(LIMIT, connector.connect(ServerName::try_from(NAME).map_err(io::Error::other)?, io))
                .await??;
        verify(stream.get_ref().1, expected, PROTOCOL)?;
        Ok(Controller::new(stream))
    }

    /// Serve one bounded probe channel. Pin the registration before the
    /// handshake and recheck it after authentication and on every operation.
    pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: S,
        phone: CertificateDer<'static>,
        registry: &Registry,
        id: &str,
    ) -> io::Result<()> {
        self.serve_inner(io, phone, registry, id, None).await
    }

    /// The caller supplies the operator's engine. The device may only submit
    /// data to the registered handler. Ordinary inbound supervision starts work.
    #[doc(hidden)]
    pub async fn serve_tasks<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: S,
        phone: CertificateDer<'static>,
        id: &str,
        engine: Arc<crate::Rook>,
    ) -> io::Result<()> {
        self.serve_inner(io, phone, &Registry::operator(), id, Some(Engine::Standalone(engine))).await
    }

    async fn serve_inner<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: S,
        phone: CertificateDer<'static>,
        registry: &Registry,
        id: &str,
        engine: Option<Engine>,
    ) -> io::Result<()> {
        let host = self.pin();
        let peer = fingerprint(&phone);
        if id.len() != 32 {
            return Err(denied());
        }
        registry_authorize(registry, id, host, peer).await?;
        let acceptor = TlsAcceptor::from(Arc::new(server_config(self, phone, PROTOCOL)?));
        let stream = timeout(LIMIT, acceptor.accept(io)).await??;
        verify(stream.get_ref().1, peer, PROTOCOL)?;
        self.process(stream, peer, registry, id, engine).await
    }

    async fn process<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut stream: tokio_rustls::server::TlsStream<S>,
        peer: Pin,
        registry: &Registry,
        id: &str,
        engine: Option<Engine>,
    ) -> io::Result<()> {
        let host = self.pin();
        let authorize = || registry_authorize(registry, id, host, peer);
        authorize().await?;
        let mut snapshot: Option<crate::inbound::ResultSnapshot> = None;
        for _ in 0..COMMANDS_PER_CHANNEL {
            let command = timeout(LIMIT, async {
                loop {
                    match timeout(Duration::from_secs(2), stream.read_u8()).await {
                        Ok(data) => return data,
                        Err(_) => {
                            authorize().await?;
                        }
                    }
                }
            })
            .await??;
            #[cfg(windows)]
            if command == DISCOVERY_READER && matches!(&engine, Some(Engine::Daemon(..))) {
                authorize().await?;
                let registration = id.to_owned();
                let keys = timeout(
                    LIMIT,
                    tokio::task::spawn_blocking(move || {
                        crate::remote_agents::discovery::record::local::reader_packet(
                            host,
                            peer,
                            &registration,
                        )
                    }),
                )
                .await?
                .map_err(io::Error::other)??;
                authorize().await?;
                timeout(LIMIT, async {
                    stream.write_all(&*keys).await?;
                    stream.flush().await
                })
                .await??;
                continue;
            }
            if command == SESSIONS {
                let Some(Engine::Daemon(core, drain, access)) = &engine else { return Err(denied()) };
                let frame = timeout(LIMIT, read_frame(&mut stream, 8192)).await??;
                let route = authorize().await?;
                let _permit = drain.request().map_err(|_| denied())?;
                let (workspace, limit) = {
                    let guard = core.read().await;
                    let mut registration = [0u8; 16];
                    hex::decode_to_slice(id, &mut registration).map_err(|_| denied())?;
                    registry.validate_registration(&registration, &route, &guard.config)?;
                    let rule = guard.config.inbound.routes.get(&route).ok_or_else(denied)?;
                    if frame.len() > guard.config.remote_agents.request_bytes {
                        return Err(denied());
                    }
                    (
                        std::fs::canonicalize(&rule.workspace)?,
                        MAX_VIEW.min(guard.config.remote_agents.response_bytes),
                    )
                };
                let response = if let Some(handler) = access {
                    timeout(
                        LIMIT,
                        handler.request(
                            ChatGrant { registry: registry.clone(), registration: id.to_owned(), route },
                            workspace,
                            frame,
                        ),
                    )
                    .await??
                } else {
                    serde_json::json!({"enabled":false})
                };
                let bytes = crate::persistence::encode_with_limit(&response, limit).map_err(|_| denied())?;
                authorize().await?;
                timeout(LIMIT, write_frame(&mut stream, &bytes)).await??;
                continue;
            }
            if matches!(command, SUBMIT | QUERY) {
                let engine = engine.as_ref().ok_or_else(denied)?.clone();
                let (limit, max_reply) = engine
                    .with(|engine| {
                        let (limit, max_reply) = if command == SUBMIT {
                            (engine.config.inbound.body_bytes.min(MAX_REQUEST), MAX_ACK)
                        } else {
                            (MAX_QUERY, MAX_VIEW)
                        };
                        Ok((limit.min(engine.config.remote_agents.request_bytes), max_reply))
                    })
                    .map_err(|_| denied())?;
                let frame = timeout(LIMIT, read_frame(&mut stream, limit)).await??;
                let route = authorize().await?;
                let registration = id.to_owned();
                let audit = registry.clone();
                let (bytes, next_snapshot) = timeout(
                    LIMIT,
                    tokio::task::spawn_blocking(move || {
                        engine.with(|engine| {
                            if frame.len() > engine.config.remote_agents.request_bytes
                                || (command == SUBMIT && frame.len() > engine.config.inbound.body_bytes)
                            {
                                return Err(crate::CoreError::Other(
                                    "controller frame exceeds configured limit".into(),
                                ));
                            }
                            let limit = max_reply.min(engine.config.remote_agents.response_bytes);
                            if command == SUBMIT {
                                let request: Submission = serde_json::from_slice(&frame)?;
                                let result = engine.receive_controller(&route, &registration, &request);
                                audit.record(&registration, AuditAction::TaskSubmit, result.is_ok());
                                let ack = result?;
                                Ok((crate::persistence::encode_with_limit(&ack, limit)?, None))
                            } else {
                                let query = match serde_json::from_slice::<WireQuery>(&frame)? {
                                    WireQuery::Task(query) => query,
                                    WireQuery::Lookup(key) => {
                                        let reply =
                                            engine.lookup_controller_receipt(&route, &registration, key)?;
                                        return Ok((
                                            crate::persistence::encode_with_limit(
                                                &reply,
                                                limit.min(MAX_ACK),
                                            )?,
                                            snapshot,
                                        ));
                                    }
                                };
                                let action = match &query.action {
                                    TaskAction::Cancel => Some(AuditAction::TaskCancel),
                                    TaskAction::Result { offset: 0, .. } => Some(AuditAction::TaskResult),
                                    _ => None,
                                };
                                let result =
                                    engine.controller_task(&route, &registration, query, &mut snapshot);
                                if let Some(action) = action {
                                    audit.record(&registration, action, result.is_ok());
                                }
                                let view = result?;
                                Ok((crate::persistence::encode_with_limit(&view, limit)?, snapshot))
                            }
                        })
                    }),
                )
                .await?
                .map_err(io::Error::other)?
                .map_err(|_| denied())?;
                authorize().await?;
                // Task access can change while a result page is being assembled.
                if !registry.tasks_enabled(id)? {
                    return Err(denied());
                }
                snapshot = next_snapshot;
                timeout(LIMIT, write_frame(&mut stream, &bytes)).await??;
                continue;
            }
            if command != PING {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "unknown controller command"));
            }
            authorize().await?;
            timeout(LIMIT, async {
                stream.write_u8(PONG).await?;
                stream.flush().await
            })
            .await??;
        }
        timeout(LIMIT, stream.shutdown()).await?
    }
}

/// No access to the underlying stream before mutual authentication.
pub struct Controller<S> {
    stream: Option<tokio_rustls::client::TlsStream<S>>,
    remaining: usize,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Controller<S> {
    fn new(stream: tokio_rustls::client::TlsStream<S>) -> Self {
        Self { stream: Some(stream), remaining: COMMANDS_PER_CHANNEL }
    }

    /// The initial registered probe uses one command. Open a new authenticated
    /// channel at zero, even when the previous operation succeeded.
    pub fn remaining_commands(&self) -> usize {
        if self.stream.is_some() { self.remaining } else { 0 }
    }

    // Only a successful exchange restores the stream. Cancellation or an
    // unexpected response permanently discards it, including any late bytes.
    fn finish(&mut self, stream: tokio_rustls::client::TlsStream<S>) {
        self.remaining -= 1;
        if self.remaining > 0 {
            self.stream = Some(stream);
        }
    }

    /// Reuse the same submission after a lost reply. An I/O error cannot
    /// distinguish a rejected request from a persisted task with a lost ACK.
    pub async fn submit(&mut self, request: &Submission) -> io::Result<Accepted> {
        request.validate(crate::work::managed::now())?;
        let bytes = serde_json::to_vec(request)?;
        if bytes.len() > MAX_REQUEST {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "submission too large"));
        }
        self.exchange(SUBMIT, &bytes, MAX_ACK, |frame| {
            let reply: Accepted = serde_json::from_slice(frame)?;
            if rook_store::parse_session_id(&reply.receipt).is_none() {
                return Err(denied());
            }
            Ok(reply)
        })
        .await
    }

    /// One bounded controller chat operation. The server independently checks
    /// the authenticated registration on every command.
    pub async fn chat(&mut self, request: &serde_json::Value) -> io::Result<serde_json::Value> {
        let bytes = serde_json::to_vec(request)?;
        if bytes.len() > 8192 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "chat request too large"));
        }
        self.exchange(SESSIONS, &bytes, MAX_VIEW, |frame| Ok(serde_json::from_slice(frame)?)).await
    }

    /// Look up the retained receipt without submitting or restarting the task.
    /// A missing record cannot prove the original request never ran.
    pub async fn lookup_receipt(&mut self, request: &Submission) -> io::Result<Option<String>> {
        let key = Lookup { request_id: request.request_id.clone(), expires_at: request.expires_at };
        let frame = serde_json::to_vec(&key)?;
        if frame.len() > MAX_QUERY {
            return Err(denied());
        }
        self.exchange(QUERY, &frame, MAX_ACK, |bytes| {
            let reply: LookupReply = serde_json::from_slice(bytes)?;
            if reply.request_id != key.request_id
                || reply.expires_at != key.expires_at
                || reply.receipt.as_ref().is_some_and(|id| rook_store::parse_session_id(id).is_none())
            {
                return Err(denied());
            }
            Ok(reply.receipt)
        })
        .await
    }

    pub async fn status(&mut self, receipt: &str) -> io::Result<TaskView> {
        self.query(receipt, TaskAction::Status).await
    }

    pub async fn cancel(&mut self, receipt: &str) -> io::Result<TaskView> {
        self.query(receipt, TaskAction::Cancel).await
    }

    pub async fn result(
        &mut self,
        receipt: &str,
        offset: usize,
        source: Option<&str>,
    ) -> io::Result<TaskView> {
        if source.is_some_and(|s| s.len() != 64) || (offset != 0 && source.is_none()) {
            return Err(denied());
        }
        self.query(receipt, TaskAction::Result { offset, source: source.map(str::to_owned) }).await
    }

    async fn query(&mut self, receipt: &str, action: TaskAction) -> io::Result<TaskView> {
        if rook_store::parse_session_id(receipt).is_none() {
            return Err(denied());
        }
        let request = Query { receipt: receipt.to_owned(), action };
        let bytes = serde_json::to_vec(&request)?;
        if bytes.len() > MAX_QUERY {
            return Err(denied());
        }
        self.exchange(QUERY, &bytes, MAX_VIEW, |frame| {
            let reply: TaskView = serde_json::from_slice(frame)?;
            if reply.receipt != receipt
                || reply.page.is_some() != matches!(request.action, TaskAction::Result { .. })
            {
                return Err(denied());
            }
            if let (Some(page), TaskAction::Result { offset, source }) = (&reply.page, &request.action) {
                let end = offset.checked_add(page.text.len()).ok_or_else(denied)?;
                if page.offset != *offset
                    || page.text.len() > 4096
                    || end > page.total_bytes
                    || page.next_offset != (end < page.total_bytes).then_some(end)
                    || (page.next_offset.is_some() && end == *offset)
                    || rook_store::ObjectId::from_hex(&page.source).is_none()
                    || source.as_ref().is_some_and(|s| s != &page.source)
                {
                    return Err(denied());
                }
            }
            Ok(reply)
        })
        .await
    }

    async fn exchange<T>(
        &mut self,
        command: u8,
        bytes: &[u8],
        limit: usize,
        parse: impl FnOnce(&[u8]) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut stream = self.stream.take().ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        let reply = timeout(LIMIT, async {
            stream.write_u8(command).await?;
            write_frame(&mut stream, bytes).await?;
            let frame = read_frame(&mut stream, limit).await?;
            parse(&frame)
        })
        .await??;
        self.finish(stream);
        Ok(reply)
    }

    pub async fn probe(&mut self) -> io::Result<()> {
        // A cancelled or timed-out exchange must drop its stream. Otherwise
        // a delayed pong could be mistaken for the next probe's reply.
        let mut stream = self.stream.take().ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        timeout(LIMIT, async {
            stream.write_u8(PING).await?;
            stream.flush().await?;
            if stream.read_u8().await? != PONG {
                return Err(denied());
            }
            Ok(())
        })
        .await??;
        self.finish(stream);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::devices::tests::{configure, registry};
    use super::*;
    use tokio::net::{TcpListener, TcpStream};

    fn identity() -> Identity {
        let cert = rcgen::generate_simple_self_signed(vec![NAME.to_string()]).unwrap();
        Identity::new(
            cert.cert.der().clone(),
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
        )
    }

    async fn register(reg: &Registry, host: &Identity, phone: &Identity) -> enrollment::PairedHost {
        let (offer, qr) = host.invite(reg, "home").unwrap();
        let (a, b) = tokio::io::duplex(8192);
        let server = async {
            let pending = offer.receive(a, phone.public_certificate()).await.unwrap();
            assert!(reg.list().unwrap().is_empty());
            let (device, receipt) = pending.confirm().unwrap();
            receipt.send().await.unwrap();
            device
        };
        let (device, reply) = tokio::join!(server, phone.pair(b, qr.expose()));
        let peer = reply.unwrap();
        assert_eq!(peer.id, device.id);
        assert_eq!(peer.certificate.as_ref(), host.public_certificate());
        peer
    }

    #[tokio::test]
    async fn wrong_phone_or_stale_invitation_cannot_register() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let host = identity();
        let phone = identity();
        let other = identity();
        let (_, old) = host.invite(&reg, "home").unwrap();
        for wrong_phone in [true, false] {
            let (offer, qr) = host.invite(&reg, "home").unwrap();
            let (a, b) = tokio::io::duplex(8192);
            let caller = if wrong_phone { &other } else { &phone };
            let payload = if wrong_phone { qr.expose() } else { old.expose() };
            let (pending, reply) =
                tokio::join!(offer.receive(a, phone.public_certificate()), caller.pair(b, payload));
            assert!(pending.is_err() && reply.is_err());
            assert!(reg.list().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn cancel_before_confirm_and_lost_receipt_have_distinct_outcomes() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let host = identity();
        let phone = identity();
        for approved in [false, true] {
            let (offer, qr) = host.invite(&reg, "home").unwrap();
            let (a, b) = tokio::io::duplex(8192);
            let server = async {
                let pending = offer.receive(a, phone.public_certificate()).await.unwrap();
                if approved {
                    let (device, receipt) = pending.confirm().unwrap();
                    drop(receipt);
                    assert_eq!(reg.list().unwrap()[0].id, device.id);
                }
            };
            let (_, reply) = tokio::join!(server, phone.pair(b, qr.expose()));
            assert!(reply.is_err());
            assert_eq!(reg.list().unwrap().len(), usize::from(approved));
        }
    }

    #[tokio::test]
    async fn substituted_and_oversized_certificates_get_no_client_bytes() {
        let host = identity();
        let phone = identity();
        let other = identity();
        let (_, qr) = crate::remote_agents::pairing::issue(host.pin(), "home").unwrap();
        for der in [other.public_certificate(), &[], &[1; 4097][..]] {
            let (mut fake, b) = tokio::io::duplex(8192);
            fake.write_u16(der.len() as u16).await.unwrap();
            if der.len() <= 4096 {
                fake.write_all(der).await.unwrap();
            }
            let err =
                timeout(Duration::from_secs(1), phone.pair(b, qr.expose())).await.unwrap().err().unwrap();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            let mut buf = [0; 1];
            assert_eq!(fake.read(&mut buf).await.unwrap(), 0);
        }
    }

    #[tokio::test]
    async fn live_tcp_probe_fails_after_revocation_even_if_same_phone_pairs_again() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let host = identity();
        let phone = identity();
        let paired = register(&reg, &host, &phone).await;
        let id = paired.id;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = async {
            let (tcp, _) = listener.accept().await.unwrap();
            host.serve(tcp, phone.cert.clone(), &reg, &id).await
        };
        let client = async {
            let tcp = TcpStream::connect(addr).await.unwrap();
            let mut channel = phone.connect(tcp, paired.certificate, host.pin()).await.unwrap();
            channel.probe().await.unwrap();
            reg.revoke(&id).unwrap();
            assert_ne!(register(&reg, &host, &phone).await.id, id);
            assert!(channel.probe().await.is_err());
        };
        let (result, ()) = tokio::join!(server, client);
        assert_eq!(result.unwrap_err().to_string(), "unknown controller");
    }

    #[tokio::test]
    async fn wrong_phone_or_host_certificate_cannot_exchange_probes() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let host = identity();
        let phone = identity();
        let other = identity();
        let id = register(&reg, &host, &phone).await.id;
        for (server, client) in [(&host, &other), (&other, &phone)] {
            let (a, b) = tokio::io::duplex(8192);
            let task = server.serve(a, phone.cert.clone(), &reg, &id);
            let call = async {
                let mut channel = client.connect(b, host.cert.clone(), host.pin()).await?;
                channel.probe().await
            };
            let (accepted, reply) = tokio::join!(task, call);
            assert!(accepted.is_err() && reply.is_err());
        }
        let (a, _b) = tokio::io::duplex(8192);
        assert!(phone.connect(a, other.cert.clone(), host.pin()).await.is_err());
    }

    #[tokio::test]
    async fn interrupted_probes_cannot_reuse_late_replies() {
        let host = identity();
        let phone = identity();
        tokio::time::pause();
        for cancel in [true, false] {
            let (a, b) = tokio::io::duplex(8192);
            let acceptor =
                TlsAcceptor::from(Arc::new(server_config(&host, phone.cert.clone(), PROTOCOL).unwrap()));
            let (server, client) =
                tokio::join!(acceptor.accept(a), phone.connect(b, host.cert.clone(), host.pin()));
            let mut server = server.unwrap();
            let mut client = client.unwrap();
            if cancel {
                tokio::select! {
                    byte = server.read_u8() => assert_eq!(byte.unwrap(),PING),
                    _ = client.probe() => panic!("probe should still be waiting for pong"),
                }
            } else {
                assert_eq!(client.probe().await.unwrap_err().kind(), io::ErrorKind::TimedOut);
            }
            assert_eq!(client.probe().await.unwrap_err().kind(), io::ErrorKind::NotConnected);
        }
    }

    #[tokio::test]
    async fn client_and_server_exhaust_the_same_command_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let host = identity();
        let phone = identity();
        let id = register(&reg, &host, &phone).await.id;
        let (a, b) = tokio::io::duplex(8192);
        let client = async {
            let mut channel = phone.connect(b, host.cert.clone(), host.pin()).await.unwrap();
            for left in (1..=COMMANDS_PER_CHANNEL).rev() {
                assert_eq!(channel.remaining_commands(), left);
                channel.probe().await.unwrap();
            }
            assert_eq!(channel.remaining_commands(), 0);
            assert_eq!(channel.probe().await.unwrap_err().kind(), io::ErrorKind::NotConnected);
        };
        let (result, ()) = tokio::join!(host.serve(a, phone.cert.clone(), &reg, &id), client);
        result.unwrap();
    }

    #[tokio::test]
    async fn revoked_idle_stream_closes_without_another_command() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let host = identity();
        let phone = identity();
        let id = register(&reg, &host, &phone).await.id;
        let (a, b) = tokio::io::duplex(8192);
        let server = host.serve(a, phone.cert.clone(), &reg, &id);
        let client = async {
            let mut channel = phone.connect(b, host.cert.clone(), host.pin()).await.unwrap();
            channel.probe().await.unwrap();
            reg.revoke(&id).unwrap();
            channel
        };
        let (result, _open_channel) = tokio::join!(server, client);
        assert_eq!(result.unwrap_err().to_string(), "unknown controller");
    }

    #[tokio::test]
    async fn silent_peer_is_bounded_and_plaintext_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let host = identity();
        let phone = identity();
        let id = register(&reg, &host, &phone).await.id;
        let (a, mut b) = tokio::io::duplex(8192);
        b.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        let error = host.serve(a, phone.cert.clone(), &reg, &id).await.unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::TimedOut);
        let (a, _b) = tokio::io::duplex(8192);
        tokio::time::pause();
        let error = phone.connect(a, host.cert.clone(), host.pin()).await.err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
