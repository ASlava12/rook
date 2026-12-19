//! Windows operator identity. Only the DPAPI ciphertext reaches disk.
use super::*;
use rook_contain::{files::RecoveryFiles, user_protection};
use std::path::Path;
use zeroize::Zeroizing;

const FILE: &str = "identity.dpapi";
const MAGIC: &[u8] = b"rook-controller-v1\0";
const LIMIT_BYTES: usize = 16384;

impl Identity {
    /// Read only. Missing or corrupt data never triggers an implicit rotation.
    pub fn operator() -> io::Result<Self> {
        load(&crate::paths::home())
    }

    /// Explicit initialization, safe to repeat across racing clients.
    pub fn initialize_operator() -> io::Result<Self> {
        initialize(&crate::paths::home())
    }
}

fn initialize(home: &Path) -> io::Result<Identity> {
    crate::paths::private_dir(home)?;
    let dir = RecoveryFiles::open(home, Path::new("controllers"), true)?;
    let path = Path::new(FILE);
    if !dir.exists(path)? {
        let generated = rcgen::generate_simple_self_signed(vec![NAME.to_owned()])
            .map_err(|_| io::Error::other("cannot generate controller identity"))?;
        let cert = generated.cert.der().as_ref();
        let key = Zeroizing::new(generated.key_pair.serialize_der());
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAGIC.len() + 2 + cert.len() + key.len()));
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&u16::try_from(cert.len()).map_err(|_| denied())?.to_be_bytes());
        bytes.extend_from_slice(cert);
        bytes.extend_from_slice(&key);
        let protected = user_protection::protect(&bytes)?;
        if protected.len() > LIMIT_BYTES {
            return Err(denied());
        }
        // A concurrent winner owns the identity. Never return the losing candidate.
        dir.write_new(path, &protected)?;
    }
    load(home)
}

fn load(home: &Path) -> io::Result<Identity> {
    let dir = RecoveryFiles::open(home, Path::new("controllers"), false)?;
    let encrypted = dir.read(Path::new(FILE), LIMIT_BYTES)?;
    let bytes = user_protection::unprotect(&encrypted)?;
    let payload = bytes.strip_prefix(MAGIC).ok_or_else(denied)?;
    let (size, body) = payload.split_first_chunk::<2>().ok_or_else(denied)?;
    let (cert, secret) = body.split_at_checked(u16::from_be_bytes(*size) as usize).ok_or_else(denied)?;
    let cert = CertificateDer::from(cert.to_vec());
    let key = PrivateKeyDer::from(rustls::pki_types::PrivatePkcs8KeyDer::from(secret.to_vec()));
    let identity = Identity::new(cert, key);
    rustls::sign::CertifiedKey::from_der(
        vec![identity.cert.clone()],
        identity.key.clone_key(),
        &rustls::crypto::ring::default_provider(),
    )
    .and_then(|parsed| parsed.keys_match())
    .map_err(|_| denied())?;
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_agents::devices::tests::{configure, registry};

    #[tokio::test]
    async fn stored_identity_can_pair_then_authenticate_after_reload() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let reg = registry(home.path());
        configure(&reg, home.path());
        let host = initialize(home.path()).unwrap();
        let phone = initialize(other.path()).unwrap();
        let (offer, qr) = host.invite(&reg, "home").unwrap();
        let (a, b) = tokio::io::duplex(8192);
        let server = async {
            let pending = offer.receive(a, phone.public_certificate()).await.unwrap();
            let (_, receipt) = pending.confirm().unwrap();
            receipt.send().await.unwrap();
        };
        let (_, reply) = tokio::join!(server, phone.pair(b, qr.expose()));
        let peer = reply.unwrap();
        let pin = host.pin();
        drop(host);
        drop(phone);
        let restarted = load(home.path()).unwrap();
        let caller = load(other.path()).unwrap();
        let (a, b) = tokio::io::duplex(8192);
        let client = async {
            let mut probe = caller.connect(b, peer.certificate, pin).await.unwrap();
            probe.probe().await.unwrap();
            reg.revoke(&peer.id).unwrap();
            assert!(probe.probe().await.is_err());
        };
        let (result, ()) = tokio::join!(restarted.serve(a, caller.cert.clone(), &reg, &peer.id), client);
        assert!(result.is_err());
    }
}
