//! Only explicit local revocations leave the host. A remote notice never
//! grants permissions, creates registrations, or propagates to a third host.
use super::*;
use std::net::SocketAddr;

const MAX_PEERS: usize = 16;
const BACKLOG: usize = 128;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Book {
    pub devices: Vec<Device>,
    pub(super) peers: Vec<Peer>,
    pub(super) sequence: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Peer {
    host: String,
    pub pin: String,
    pub address: String,
    cert: String,
    received: u64,
    pub pending: Vec<Notice>,
    missed: u64,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Notice {
    pub seq: u64,
    pub phone: String,
}

#[derive(Serialize)]
pub struct PeerStatus {
    pub pin: String,
    pub address: String,
    pub pending: usize,
    pub missed: u64,
}

impl Peer {
    pub fn certificate(&self) -> io::Result<Vec<u8>> {
        STANDARD.decode(&self.cert).map_err(|_| invalid("invalid revocation peer certificate"))
    }
}
fn valid_address(address: &str) -> bool {
    let Some(value) = address.strip_prefix("iroh:") else {
        return address.parse::<SocketAddr>().is_ok_and(|addr| {
            addr.port() != 0
                && !addr.ip().to_canonical().is_unspecified()
                && !addr.ip().to_canonical().is_multicast()
        });
    };
    let (id, relay) = value.split_once('@').map_or((value, None), |(id, url)| (id, Some(url)));
    if !is_hex(id, 64) || id.bytes().all(|b| b == b'0') {
        return false;
    }
    let Some(raw) = relay else { return true };
    let Some(authority) = raw.strip_prefix("https://") else { return false };
    let (host, port) = authority.split_once(':').map_or((authority, None), |(h, p)| (h, Some(p)));
    if host.len() > 253
        || !host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || port.is_some_and(|p| !p.parse::<u16>().is_ok_and(|n| n > 0 && n.to_string() == p))
    {
        return false;
    }
    reqwest::Url::parse(raw).is_ok_and(|url| url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(host)))
}

impl Book {
    pub fn legacy(&self) -> bool {
        self.peers.is_empty() && self.sequence == 0
    }
    pub fn validate(&self) -> io::Result<()> {
        check(&self.devices)?;
        if self.peers.len() > MAX_PEERS {
            return Err(invalid("too many revocation peers"));
        }
        for (i, p) in self.peers.iter().enumerate() {
            if !is_hex(&p.host, 64)
                || !is_hex(&p.pin, 64)
                || p.host == p.pin
                || !valid_address(&p.address)
                || p.cert.len() > 5464
                || hex::encode(Sha256::digest(p.certificate()?)) != p.pin
                || self.peers[..i].iter().any(|q| q.pin == p.pin)
                || self.devices.iter().any(|d| d.phone == p.pin)
                || p.pending.len() > BACKLOG
                || p.pending.iter().any(|n| !is_hex(&n.phone, 64) || n.seq == 0 || n.seq > self.sequence)
                || p.pending.windows(2).any(|w| w[0].seq >= w[1].seq)
            {
                return Err(invalid("invalid or conflicting revocation peer"));
            }
        }
        Ok(())
    }
    pub fn enqueue(&mut self, device: &Device) {
        if self.peers.is_empty() {
            return;
        }
        self.sequence = self.sequence.saturating_add(1);
        for p in &mut self.peers {
            if p.host != device.host {
                continue;
            }
            // Never delay local revocation behind an offline peer.
            if self.sequence == u64::MAX || p.pending.len() >= BACKLOG {
                p.missed = p.missed.saturating_add(1);
                continue;
            }
            p.pending.push(Notice { seq: self.sequence, phone: device.phone.clone() });
        }
    }
}

impl Registry {
    pub fn trust_revoker(&self, host: Pin, pin: Pin, cert: &[u8], address: SocketAddr) -> io::Result<()> {
        self.trust_revoker_at(host, pin, cert, address.to_string())
    }

    pub fn trust_revoker_at(&self, host: Pin, pin: Pin, cert: &[u8], address: String) -> io::Result<()> {
        if !valid_address(&address) {
            return Err(invalid("expected controller IP:port, iroh:ID or iroh:ID@https://relay"));
        }
        if cert.is_empty() || cert.len() > 4096 || pin == host || Sha256::digest(cert)[..] != pin {
            return Err(invalid("check the peer certificate and fingerprint"));
        }
        tokio_rustls::rustls::RootCertStore::empty()
            .add(tokio_rustls::rustls::pki_types::CertificateDer::from(cert))
            .map_err(io::Error::other)?;
        let host = hex::encode(host);
        let pin = hex::encode(pin);
        self.edit_book(|b| {
            if let Some(p) = b.peers.iter_mut().find(|p| p.pin == pin) {
                if p.host != host {
                    return Err(invalid("host identity changed; remove old trust first"));
                }
                p.address = address;
            } else {
                b.peers.push(Peer {
                    host,
                    pin,
                    address,
                    cert: STANDARD.encode(cert),
                    pending: vec![],
                    received: 0,
                    missed: 0,
                });
            }
            Ok(())
        })
    }

    pub fn forget_revoker(&self, pin: &str) -> io::Result<()> {
        self.edit_book(|b| {
            let i = b
                .peers
                .iter()
                .position(|p| p.pin == pin)
                .ok_or_else(|| invalid("unknown revocation peer"))?;
            b.peers.remove(i);
            Ok(())
        })
    }

    pub fn revocation_peers(&self) -> io::Result<Vec<PeerStatus>> {
        Ok(self
            .book()?
            .peers
            .into_iter()
            .map(|p| PeerStatus {
                pin: p.pin,
                address: p.address,
                pending: p.pending.len(),
                missed: p.missed,
            })
            .collect())
    }

    pub(crate) fn trusted(&self, host: Pin) -> io::Result<Vec<Peer>> {
        let host = hex::encode(host);
        Ok(self.book()?.peers.into_iter().filter(|p| p.host == host).collect())
    }

    pub(crate) fn apply_notice(&self, host: Pin, peer: Pin, n: Notice) -> io::Result<()> {
        if !is_hex(&n.phone, 64) || n.seq == 0 {
            return Err(invalid("invalid revocation notice"));
        }
        let host = hex::encode(host);
        let peer = hex::encode(peer);
        let removed = self.edit_book(|b| {
            let p = b
                .peers
                .iter_mut()
                .find(|p| p.pin == peer && p.host == host)
                .ok_or_else(|| invalid("untrusted revoker"))?;
            if n.seq <= p.received {
                return Ok(None);
            }
            p.received = n.seq;
            Ok(b.devices
                .iter()
                .position(|d| d.host == host && d.phone == n.phone)
                .map(|i| b.devices.remove(i).id))
        })?;
        if let Some(id) = removed {
            self.record(&id, audit::Action::PeerRevoke, true);
        }
        Ok(())
    }

    pub(crate) fn acknowledge(&self, p: &Peer, n: &Notice) -> io::Result<()> {
        self.edit_book(|b| {
            let current = b
                .peers
                .iter_mut()
                .find(|q| q.pin == p.pin && q.host == p.host)
                .ok_or_else(|| invalid("untrusted revoker"))?;
            if current.pending.first() == Some(n) {
                current.pending.remove(0);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revocation_addresses_reject_ambiguous_destinations() {
        let endpoint = format!("iroh:{}", "12".repeat(32));
        assert!(valid_address(&endpoint));
        assert!(valid_address(&format!("{endpoint}@https://relay.example:443")));
        assert!(valid_address("[::1]:9030"));
        for suffix in [
            "@",
            "@http://foo",
            "@https://127.1",
            "@https://host:00",
            "@https://user@host",
            "@https://host/path",
            "@https://host?key=value",
            "@https://-host",
            "@https://host:65536",
            "@https://host@https://other",
        ] {
            assert!(!valid_address(&format!("{endpoint}{suffix}")), "{suffix}");
        }
        for bad in ["0.0.0.0:9030", "127.0.0.1:0", "iroh:", "iroh:ff", "localhost:9030", "[::]:9030"] {
            assert!(!valid_address(bad));
        }
    }
}
