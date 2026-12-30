//! Windows uses DPAPI. Linux requires private, owner-only credential files.
use super::*;
use rook_contain::files::RecoveryFiles;
#[cfg(windows)]
use rook_contain::user_protection;
use std::path::Path;
use zeroize::Zeroizing;

#[cfg(windows)]
const FILE: &str = "identity.dpapi";
#[cfg(target_os = "linux")]
const FILE: &str = "identity.key";

#[cfg(target_os = "linux")]
fn private_home(home: &Path) -> io::Result<()> {
    let meta = home.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(denied());
    }
    rook_contain::files::require_private(&meta)
}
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
    #[cfg(target_os = "linux")]
    private_home(home)?;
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
        #[cfg(windows)]
        let protected = user_protection::protect(&bytes)?;
        #[cfg(target_os = "linux")]
        let protected = bytes;
        if protected.len() > LIMIT_BYTES {
            return Err(denied());
        }
        // A concurrent winner owns the identity. Never return the losing candidate.
        dir.write_new(path, &protected)?;
    }
    load(home)
}

fn load(home: &Path) -> io::Result<Identity> {
    #[cfg(target_os = "linux")]
    private_home(home)?;
    let dir = RecoveryFiles::open(home, Path::new("controllers"), false)?;
    #[cfg(windows)]
    let encrypted = dir.read(Path::new(FILE), LIMIT_BYTES)?;
    #[cfg(windows)]
    let bytes = user_protection::unprotect(&encrypted)?;
    #[cfg(target_os = "linux")]
    let bytes = {
        use std::{io::Read, os::unix::fs::MetadataExt};
        let file = dir.open_regular(Path::new(FILE))?;
        let meta = file.metadata()?;
        rook_contain::files::require_private(&meta)?;
        if meta.nlink() != 1 || meta.len() > LIMIT_BYTES as u64 {
            return Err(denied());
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(LIMIT_BYTES + 1));
        file.take(LIMIT_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > LIMIT_BYTES {
            return Err(denied());
        }
        bytes
    };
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

    #[cfg(target_os = "linux")]
    #[test]
    fn rejects_shared_replaced_or_truncated_credentials_without_rotating() {
        use std::{
            fs,
            os::unix::fs::{PermissionsExt, symlink},
        };
        let parent = tempfile::tempdir().unwrap();
        let home = parent.path().join("operator");
        let pin = initialize(&home).unwrap().pin();
        let path = home.join("controllers").join(FILE);
        let alternate = home.join("alias");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(initialize(&home).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&path, &alternate).unwrap();
        assert!(load(&home).is_err());
        fs::remove_file(&alternate).unwrap();
        fs::rename(&path, &alternate).unwrap();
        symlink(&alternate, &path).unwrap();
        assert!(load(&home).is_err());
        fs::rename(&alternate, &path).unwrap();
        assert_eq!(load(&home).unwrap().pin(), pin);
        fs::write(&path, b"broken").unwrap();
        assert!(initialize(&home).is_err());
        assert_eq!(fs::read(path).unwrap(), b"broken");
    }

    #[tokio::test]
    async fn stored_identity_can_pair_then_authenticate_after_reload() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        #[cfg(target_os = "linux")]
        for dir in [&home, &other] {
            use std::{fs, os::unix::fs::PermissionsExt};
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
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
