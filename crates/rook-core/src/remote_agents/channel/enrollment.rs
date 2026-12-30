//! Local two-way scan followed by a dedicated mutual TLS exchange.
//! The sole cleartext frame is the public computer certificate.
use super::*;
use crate::remote_agents::{
    devices::{Device, Enrollment},
    pairing::{Invitation, SIZE, WINDOW},
};
use zeroize::Zeroizing;

const CERT_MAX: usize = 4096;
const PAIR: &[u8] = b"rook-pair/1";
const PAIR_ACK: &[u8] = b"rook-pair/2";

async fn send_cert<S: AsyncWrite + Unpin>(io: &mut S, cert: &CertificateDer<'_>) -> io::Result<()> {
    let der = cert.as_ref();
    let len = u16::try_from(der.len()).map_err(|_| denied())?;
    if len == 0 || der.len() > CERT_MAX {
        return Err(denied());
    }
    io.write_all(&len.to_be_bytes()).await?;
    io.write_all(der).await?;
    io.flush().await
}

async fn receive_cert<S: AsyncRead + Unpin>(
    io: &mut S,
    expected: Pin,
) -> io::Result<CertificateDer<'static>> {
    let mut hdr = [0u8; 2];
    io.read_exact(&mut hdr).await?;
    let len = u16::from_be_bytes(hdr) as usize;
    if len == 0 || len > CERT_MAX {
        return Err(denied());
    }
    let mut buf = vec![0u8; len];
    io.read_exact(&mut buf).await?;
    let cert = CertificateDer::from(buf);
    if fingerprint(&cert) != expected {
        return Err(denied());
    }
    Ok(cert)
}

pub struct Offer<'a> {
    identity: &'a Identity,
    enrollment: Enrollment<'a>,
}

/// Persist the public host certificate and registration ID alongside the
/// original scanned host pin on the controller.
pub struct PairedHost {
    pub certificate: CertificateDer<'static>,
    pub id: String,
}

impl Identity {
    /// Public DER for the local return scan. Never encode the private key.
    pub fn public_certificate(&self) -> &[u8] {
        self.cert.as_ref()
    }

    pub fn invite<'a>(&'a self, registry: &'a Registry, route: &str) -> io::Result<(Offer<'a>, Invitation)> {
        let (enrollment, qr) = registry.begin(self.pin(), route)?;
        Ok((Offer { identity: self, enrollment }, qr))
    }

    /// The phone sends the invitation only after verifying the scanned host.
    pub async fn pair<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut io: S,
        payload: &str,
    ) -> io::Result<PairedHost> {
        let expected = Invitation::scan(payload).map_err(|_| denied())?;
        if expected == self.pin() {
            return Err(denied());
        }
        let (mut stream, certificate) = timeout(LIMIT, async {
            let certificate = receive_cert(&mut io, expected).await?;
            let connector = TlsConnector::from(Arc::new(client_config(self, certificate.clone(), PAIR)?));
            let mut stream =
                connector.connect(ServerName::try_from(NAME).map_err(io::Error::other)?, io).await?;
            verify(stream.get_ref().1, expected, PAIR)?;
            stream.write_all(payload.as_bytes()).await?;
            stream.flush().await?;
            Ok::<_, io::Error>((stream, certificate))
        })
        .await??;
        let mut id = [0; 16];
        timeout(WINDOW, stream.read_exact(&mut id)).await??;
        Ok(PairedHost { certificate, id: hex::encode(id) })
    }
}

impl<'a> Offer<'a> {
    /// Supply the certificate scanned directly from the phone by the owner.
    /// Dropping this offer or a pending confirmation cancels enrollment.
    pub async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
        mut self,
        mut io: S,
        scanned: &[u8],
    ) -> io::Result<Pending<'a, S>> {
        if scanned.is_empty() || scanned.len() > CERT_MAX {
            return Err(denied());
        }
        let phone = CertificateDer::from(scanned.to_vec());
        let pin = fingerprint(&phone);
        if pin == self.identity.pin() {
            return Err(denied());
        }
        let mut config = server_config(self.identity, phone.clone(), PAIR_ACK)?;
        config.alpn_protocols.push(PAIR.to_vec());
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let stream = timeout(LIMIT, async {
            send_cert(&mut io, &self.identity.cert).await?;
            let mut stream = acceptor.accept(io).await?;
            let tls = stream.get_ref().1;
            verify(tls, pin, if tls.alpn_protocol() == Some(PAIR_ACK) { PAIR_ACK } else { PAIR })?;
            let mut payload = Zeroizing::new([0u8; SIZE]);
            stream.read_exact(&mut payload[..]).await?;
            self.enrollment.claim(std::str::from_utf8(&payload[..]).map_err(|_| denied())?, pin)?;
            Ok::<_, io::Error>(stream)
        })
        .await??;
        Ok(Pending { enrollment: self.enrollment, stream, phone })
    }
}

pub struct Pending<'a, S> {
    enrollment: Enrollment<'a>,
    phone: CertificateDer<'static>,
    stream: tokio_rustls::server::TlsStream<S>,
}

impl<S> Pending<'_, S> {
    /// Local owner action. Commit before notifying the phone so an interrupted
    /// receipt cannot hide the registration ID from the operator.
    pub fn confirm(self) -> io::Result<(Device, Receipt<S>)> {
        self.confirm_with_tasks(true)
    }

    /// The local owner selects the grant before the registration becomes visible.
    pub fn confirm_with_tasks(self, tasks: bool) -> io::Result<(Device, Receipt<S>)> {
        let device = self.enrollment.confirm_certificate(self.phone.as_ref(), tasks)?;
        let mut id = [0u8; 16];
        hex::decode_to_slice(&device.id, &mut id).expect("registry generated 16 byte ID");
        Ok((device, Receipt { stream: self.stream, id }))
    }
}

pub struct Receipt<S> {
    stream: tokio_rustls::server::TlsStream<S>,
    id: [u8; 16],
}

impl<S: AsyncRead + AsyncWrite + Unpin> Receipt<S> {
    /// A failed delivery leaves the local registration in place.
    pub async fn send(self) -> io::Result<()> {
        self.send_confirmed().await.map(|_| ())
    }

    /// True only when the phone echoed this registration ID over this TLS
    /// session. This confirms receipt, not persistence in the phone history.
    /// Older clients read the ID and disconnect without returning a receipt.
    pub async fn send_confirmed(mut self) -> io::Result<bool> {
        timeout(LIMIT, async {
            let wants_ack = self.stream.get_ref().1.alpn_protocol() == Some(PAIR_ACK);
            self.stream.write_all(&self.id).await?;
            self.stream.flush().await?;
            if !wants_ack {
                let _ = self.stream.shutdown().await;
                return Ok(false);
            }
            read_ack(&mut self.stream, self.id).await?;
            Ok(true)
        })
        .await?
    }
}

async fn read_ack(stream: &mut (impl AsyncRead + Unpin), id: [u8; 16]) -> io::Result<()> {
    let mut echoed = [0; 16];
    stream.read_exact(&mut echoed).await?;
    if echoed != id {
        return Err(denied());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn pairing_ack_requires_the_complete_matching_registration() {
        let id = [1u8; 16];
        assert!(super::read_ack(&mut &id[..], id).await.is_ok());
        assert!(super::read_ack(&mut &id[..15], id).await.is_err());
        assert!(super::read_ack(&mut &id[..], [2; 16]).await.is_err());
        assert!(super::read_ack(&mut &[][..], id).await.is_err());
    }
}
