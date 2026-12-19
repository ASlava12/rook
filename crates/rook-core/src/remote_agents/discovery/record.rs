//! Per-registration BEP 44 mutable item. Only the publisher signs.
//! A verified address is a connection hint. Always authenticate the
//! controller channel separately against the original pinned certificate.
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    digest,
    signature::{self, Ed25519KeyPair, KeyPair},
};
use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
};
use zeroize::Zeroizing;

#[cfg(windows)]
pub mod local;

const LIFETIME: u64 = 300;
const FUTURE: u64 = 30;
const BODY: usize = 19; // family, padded address, big-endian port
const SIZE: usize = 12 + BODY + 16; // nonce, encrypted body, authentication tag

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid or expired discovery record")
}

pub struct Binding {
    pub host: [u8; 32],
    pub registration: [u8; 16],
}

impl Binding {
    fn aad(&self, sequence: u64, key: &[u8; 32]) -> Aad<Vec<u8>> {
        Aad::from(
            [b"rook-discovery-v1".as_slice(), &self.host, &self.registration, key, &sequence.to_be_bytes()]
                .concat(),
        )
    }
}

/// Public wire fields. The sequence is the publication time in Unix seconds.
pub struct Record {
    pub key: [u8; 32],
    pub sequence: u64,
    pub signature: [u8; 64],
    pub value: Vec<u8>,
}

/// Generate independently for every registration. Never send this to a reader.
pub struct Publisher {
    signing: Ed25519KeyPair,
    last: Option<u64>,
    secret: Zeroizing<[u8; 32]>,
}

/// Only transfer through an authenticated channel to the paired controller.
pub struct Reader {
    key: [u8; 32],
    secret: Zeroizing<[u8; 32]>,
}

fn cipher(secret: &[u8; 32]) -> io::Result<LessSafeKey> {
    UnboundKey::new(&aead::CHACHA20_POLY1305, secret).map(LessSafeKey::new).map_err(|_| invalid())
}

// BEP 44 unsalted string value, without enclosing dictionary delimiters.
fn signed(sequence: u64, value: &[u8]) -> Vec<u8> {
    let mut bytes = format!("3:seqi{sequence}e1:v{}:", value.len()).into_bytes();
    bytes.extend_from_slice(value);
    bytes
}

impl Publisher {
    pub fn generate() -> io::Result<Self> {
        let mut seed = Zeroizing::new([0; 32]);
        let mut secret = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *seed).map_err(|e| io::Error::other(e.to_string()))?;
        getrandom::fill(&mut *secret).map_err(|e| io::Error::other(e.to_string()))?;
        let signing = Ed25519KeyPair::from_seed_unchecked(&*seed).map_err(|_| invalid())?;
        Ok(Self { signing, secret, last: None })
    }

    pub fn reader(&self) -> Reader {
        Reader {
            key: self.signing.public_key().as_ref().try_into().expect("Ed25519 public key"),
            secret: self.secret.clone(),
        }
    }

    /// Issue at most one update per second. Retries reuse the same Record.
    pub fn seal(&mut self, addr: SocketAddr, now: u64, binding: &Binding) -> io::Result<Record> {
        if self.last.is_some_and(|last| last >= now)
            || now > i64::MAX as u64
            || !super::valid_address(&addr.to_string())
        {
            return Err(invalid());
        }
        let mut body = vec![0; BODY];
        match addr {
            SocketAddr::V4(v4) => {
                body[0] = 4;
                body[1..5].copy_from_slice(&v4.ip().octets());
            }
            SocketAddr::V6(v6) if v6.scope_id() == 0 && v6.flowinfo() == 0 => {
                body[0] = 6;
                body[1..17].copy_from_slice(&v6.ip().octets());
            }
            _ => return Err(invalid()),
        }
        body[17..].copy_from_slice(&addr.port().to_be_bytes());
        let key: [u8; 32] = self.signing.public_key().as_ref().try_into().map_err(|_| invalid())?;
        let mut nonce = [0; 12];
        getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;
        cipher(&self.secret)?
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), binding.aad(now, &key), &mut body)
            .map_err(|_| invalid())?;
        let value = [nonce.as_slice(), &body].concat();
        let signature = self.signing.sign(&signed(now, &value)).as_ref().try_into().map_err(|_| invalid())?;
        self.last = Some(now);
        Ok(Record { key, sequence: now, signature, value })
    }
}

impl Reader {
    /// SHA-1 is the Mainline routing convention. Only the pinned Ed25519
    /// public key can validate a record returned at this location.
    pub fn target(&self) -> [u8; 20] {
        digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &self.key).as_ref().try_into().expect("SHA1 length")
    }

    /// Pass the most recent accepted sequence for this registration.
    pub fn open(&self, r: &Record, now: u64, binding: &Binding, minimum: u64) -> io::Result<SocketAddr> {
        if r.key != self.key
            || r.value.len() != SIZE
            || r.sequence > i64::MAX as u64
            || r.sequence < minimum
            || r.sequence > now.saturating_add(FUTURE)
            || now.saturating_sub(r.sequence) >= LIFETIME
        {
            return Err(invalid());
        }
        signature::UnparsedPublicKey::new(&signature::ED25519, self.key)
            .verify(&signed(r.sequence, &r.value), &r.signature)
            .map_err(|_| invalid())?;
        let (nonce, encrypted) = r.value.split_first_chunk::<12>().ok_or_else(invalid)?;
        let mut buf = Zeroizing::new(encrypted.to_vec());
        let body = cipher(&self.secret)?
            .open_in_place(Nonce::assume_unique_for_key(*nonce), binding.aad(r.sequence, &r.key), &mut buf)
            .map_err(|_| invalid())?;
        let port = u16::from_be_bytes([body[17], body[18]]);
        let addr = match body[0] {
            4 if body[5..17] == [0; 12] => {
                SocketAddr::from((Ipv4Addr::new(body[1], body[2], body[3], body[4]), port))
            }
            6 => SocketAddr::from((
                Ipv6Addr::from(<[u8; 16]>::try_from(&body[1..17]).map_err(|_| invalid())?),
                port,
            )),
            _ => return Err(invalid()),
        };
        if !super::valid_address(&addr.to_string()) {
            return Err(invalid());
        }
        Ok(addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io, net::SocketAddr};

    const NOW: u64 = 1_700_000_000;
    const B: Binding = Binding { host: [0x11; 32], registration: [0x22; 16] };
    const V4: &str = "203.0.113.7:6881";
    const V6: &str = "[2001:db8::1]:6881";

    fn sa(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    fn sealed(s: &str, now: u64) -> io::Result<(Reader, Record)> {
        let mut p = Publisher::generate()?;
        let rec = p.seal(sa(s), now, &B)?;
        Ok((p.reader(), rec))
    }

    #[test]
    fn ipv4_roundtrip() -> io::Result<()> {
        let (r, rec) = sealed(V4, NOW)?;
        assert_eq!(rec.sequence, NOW);
        assert_eq!(r.open(&rec, NOW, &B, NOW)?, sa(V4));
        Ok(())
    }

    #[test]
    fn ipv6_roundtrip() -> io::Result<()> {
        let (r, rec) = sealed(V6, NOW)?;
        assert_eq!(r.open(&rec, NOW, &B, NOW)?, sa(V6));
        Ok(())
    }

    #[test]
    fn wrong_host_binding_rejected() -> io::Result<()> {
        let (r, rec) = sealed(V4, NOW)?;
        let mut b = B;
        b.host[0] ^= 1;
        assert!(r.open(&rec, NOW, &b, 0).is_err());
        Ok(())
    }

    #[test]
    fn wrong_registration_binding_rejected() -> io::Result<()> {
        let (r, rec) = sealed(V4, NOW)?;
        let mut b = B;
        b.registration[15] ^= 1;
        assert!(r.open(&rec, NOW, &b, 0).is_err());
        Ok(())
    }

    #[test]
    fn other_publisher_rejected() -> io::Result<()> {
        let (_, rec) = sealed(V4, NOW)?;
        let other = Publisher::generate()?.reader();
        assert!(other.open(&rec, NOW, &B, 0).is_err());
        Ok(())
    }

    #[test]
    fn flipped_value_bit_rejected() -> io::Result<()> {
        let (r, mut rec) = sealed(V4, NOW)?;
        let last = rec.value.len() - 1;
        rec.value[last] ^= 0x80;
        assert!(r.open(&rec, NOW, &B, 0).is_err());
        Ok(())
    }

    #[test]
    fn flipped_signature_bit_rejected() -> io::Result<()> {
        let (r, mut rec) = sealed(V4, NOW)?;
        rec.signature[0] ^= 1;
        assert!(r.open(&rec, NOW, &B, 0).is_err());
        let (_, mut rec2) = sealed(V4, NOW)?;
        rec2.signature[63] ^= 0x80;
        assert!(r.open(&rec2, NOW, &B, 0).is_err());
        Ok(())
    }

    #[test]
    fn minimum_rejects_older_sequence() -> io::Result<()> {
        let (r, rec) = sealed(V4, NOW - 1)?;
        assert!(r.open(&rec, NOW, &B, NOW).is_err());
        assert_eq!(r.open(&rec, NOW, &B, NOW - 1)?, sa(V4));
        Ok(())
    }

    #[test]
    fn expires_after_300s() -> io::Result<()> {
        let (r, rec) = sealed(V4, NOW)?;
        assert_eq!(r.open(&rec, NOW + 299, &B, 0)?, sa(V4));
        assert!(r.open(&rec, NOW + 300, &B, 0).is_err());
        Ok(())
    }

    #[test]
    fn rejects_more_than_30s_in_future() -> io::Result<()> {
        let (r, rec) = sealed(V4, NOW + 30)?;
        assert_eq!(r.open(&rec, NOW, &B, 0)?, sa(V4));
        let (r, rec) = sealed(V4, NOW + 31)?;
        assert!(r.open(&rec, NOW, &B, 0).is_err());
        Ok(())
    }

    #[test]
    fn bep44_mutable_test_vector_one() {
        // https://www.bittorrent.org/beps/bep_0044.html#test-1-mutable
        let key = hex::decode("77ff84905a91936367c01360803104f92432fcd904a43511876df5cdf3e7e548").unwrap();
        let sig = hex::decode(concat!(
            "305ac8aeb6c9c151fa120f120ea2cfb923564e11552d06a5d856091e5e853cff",
            "1260d3f39e4999684aa92eb73ffd136e6f4f3ecbfda0ce53a1608ecd7ae21f01"
        ))
        .unwrap();
        let reader = Reader { key: key.try_into().unwrap(), secret: Zeroizing::new([0; 32]) };
        assert_eq!(hex::encode(reader.target()), "4a533d47ec9c7d95b1ad75f576cffc641853b750");
        signature::UnparsedPublicKey::new(&signature::ED25519, reader.key)
            .verify(&signed(1, b"Hello World!"), &sig)
            .unwrap();
    }

    #[test]
    fn rejects_non_endpoints_and_changed_sequence() -> io::Result<()> {
        let mut p = Publisher::generate()?;
        for addr in ["127.0.0.1:0", "0.0.0.0:1234", "[::]:1234", "[ff02::1]:4321"] {
            assert!(p.seal(sa(addr), NOW, &B).is_err());
        }
        let mut record = p.seal(sa(V4), NOW, &B)?;
        record.sequence += 1;
        assert!(p.reader().open(&record, NOW, &B, 0).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn lookup_selects_latest_verified_record_over_a_forged_newer_one() -> io::Result<()> {
        use super::super::{Mode, Settings};
        use tokio::net::UdpSocket;
        let mut publisher = Publisher::generate()?;
        let reader = publisher.reader();
        let now = crate::work::managed::now();
        let old = publisher.seal(sa(V4), now - 15, &B)?;
        let current = publisher.seal(sa(V6), now - 5, &B)?;
        assert!(publisher.seal(sa(V4), now - 5, &B).is_err());
        assert!(publisher.seal(sa(V4), now - 6, &B).is_err());
        let mut forged = publisher.seal(sa(V4), now - 4, &B)?;
        forged.sequence = now;
        let mut cfg = Settings { mode: Mode::Custom, ..Default::default() };
        let mut workers = Vec::new();
        for r in [current, old, forged] {
            let socket = UdpSocket::bind("127.0.0.1:0").await?;
            cfg.bootstrap.push(socket.local_addr()?.to_string());
            let target = reader.target();
            workers.push(tokio::spawn(async move {
                for _ in 0..2 {
                    let mut buf = [0; 512];
                    let (n, peer) = socket.recv_from(&mut buf).await.unwrap();
                    let args = buf[..n].strip_prefix(b"d1:ad2:id20:").unwrap();
                    let key = args[20..].strip_prefix(b"6:target20:").unwrap();
                    assert_eq!(&key[..20], &target);
                    let tx =
                        key[20..].strip_prefix(b"e1:q3:get1:t8:").unwrap().strip_suffix(b"1:y1:qe").unwrap();
                    let packet = [
                        b"d1:rd2:id20:123456789012345678901:k32:".as_slice(),
                        &r.key,
                        format!("3:seqi{}e3:sig64:", r.sequence).as_bytes(),
                        &r.signature,
                        b"5:token1:x1:v47:",
                        &r.value,
                        b"e1:t8:",
                        tx,
                        b"1:y1:re",
                    ]
                    .concat();
                    socket.send_to(&packet, peer).await.unwrap();
                }
            }));
        }
        assert_eq!(cfg.resolve_host(&reader, &B, 0).await.unwrap(), (sa(V6), now - 5));
        assert!(cfg.resolve_host(&reader, &B, now - 3).await.is_err());
        for worker in workers {
            worker.await.unwrap();
        }
        Ok(())
    }
}
