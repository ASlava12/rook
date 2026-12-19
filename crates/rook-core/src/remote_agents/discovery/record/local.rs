//! DPAPI state bound to the direction, both TLS pins and the current registration.
use super::*;
use crate::remote_agents::{channel::Identity, devices::Registry, discovery::Settings};
use rook_contain::{
    files::{self, RecoveryFiles},
    user_protection,
};
use std::path::{Path, PathBuf};

type Keys = Zeroizing<[u8; 64]>;
enum Role {
    Publisher,
    Reader,
}

struct Slot {
    home: PathBuf,
    path: PathBuf,
    binding: Binding,
    prefix: Vec<u8>,
}

impl Slot {
    fn new(home: &Path, host: [u8; 32], phone: [u8; 32], id: &str, role: Role) -> io::Result<Self> {
        let mut registration = [0; 16];
        hex::decode_to_slice(id, &mut registration).map_err(|_| invalid())?;
        if hex::encode(registration) != id || host == phone {
            return Err(invalid());
        }
        let role = match role {
            Role::Publisher => "publisher",
            Role::Reader => "reader",
        };
        let prefix =
            [b"rook-discovery-state-v1/".as_slice(), role.as_bytes(), &host, &phone, &registration].concat();
        let path = Path::new("controllers").join(format!("{role}-{id}.dpapi"));
        Ok(Self { home: home.to_owned(), path, prefix, binding: Binding { host, registration } })
    }

    fn load(&self) -> io::Result<(Keys, u64)> {
        let dir = RecoveryFiles::open(&self.home, Path::new("controllers"), false)?;
        let bytes = dir.read(Path::new(self.path.file_name().ok_or_else(invalid)?), 16384)?;
        let state = user_protection::unprotect(&bytes)?;
        let inner = state.strip_prefix(self.prefix.as_slice()).ok_or_else(invalid)?;
        let (seq, keys) = inner.split_first_chunk::<8>().ok_or_else(invalid)?;
        Ok((Zeroizing::new(keys.try_into().map_err(|_| invalid())?), u64::from_be_bytes(*seq)))
    }

    fn lock(&self) -> io::Result<std::fs::File> {
        RecoveryFiles::open(&self.home, Path::new("controllers"), true)?;
        let file = files::lock_file(&self.home, Path::new("controllers/discovery.lock"))?;
        file.try_lock().map_err(|_| io::Error::other("discovery state busy"))?;
        Ok(file)
    }

    fn save(&self, keys: &[u8; 64], seq: u64) -> io::Result<()> {
        let mut plain = Zeroizing::new(Vec::with_capacity(self.prefix.len() + 72));
        plain.extend_from_slice(&self.prefix);
        plain.extend_from_slice(&seq.to_be_bytes());
        plain.extend_from_slice(keys);
        files::write_private(&self.home, &self.path, &user_protection::protect(&plain)?)
    }

    fn install(&self, keys: &[u8; 64]) -> io::Result<()> {
        let _lock = self.lock()?;
        match self.load() {
            Ok((existing, _)) if *existing == *keys => Ok(()),
            Ok(_) => Err(io::Error::other("discovery key changed; pair again")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.save(keys, 0),
            Err(e) => Err(e),
        }
    }

    fn advance(&self, keys: &[u8; 64], seq: u64) -> io::Result<()> {
        let _lock = self.lock()?;
        let (existing, last) = self.load()?;
        if *existing != *keys || seq < last {
            return Err(invalid());
        }
        if seq > last {
            self.save(keys, seq)?;
        }
        Ok(())
    }

    fn publisher(&self) -> io::Result<Publisher> {
        let (keys, last) = self.load()?;
        Ok(Publisher {
            signing: Ed25519KeyPair::from_seed_unchecked(&keys[..32]).map_err(|_| invalid())?,
            secret: Zeroizing::new(keys[32..].try_into().map_err(|_| invalid())?),
            last: Some(last),
        })
    }
}

pub(crate) fn reader_packet(host: [u8; 32], phone: [u8; 32], id: &str) -> io::Result<Keys> {
    let slot = Slot::new(&crate::paths::home(), host, phone, id, Role::Publisher)?;
    let reader = slot.publisher()?.reader();
    let mut keys = Zeroizing::new([0; 64]);
    keys[..32].copy_from_slice(&reader.key);
    keys[32..].copy_from_slice(&*reader.secret);
    Ok(keys)
}

pub(crate) fn install_reader(host: [u8; 32], phone: [u8; 32], id: &str, keys: &[u8; 64]) -> io::Result<()> {
    Slot::new(&crate::paths::home(), host, phone, id, Role::Reader)?.install(keys)
}

impl Identity {
    /// One explicit operator publication. Reserve the timestamp before sending
    /// so simultaneous processes cannot sign two different hints at one version.
    pub async fn publish_registration(
        &self,
        settings: &Settings,
        id: &str,
        addr: SocketAddr,
    ) -> io::Result<usize> {
        if settings.targets().map_err(io::Error::other)?.is_empty()
            || !super::super::valid_address(&addr.to_string())
        {
            return Err(io::Error::other("discovery is off or address is invalid"));
        }
        let registry = Registry::operator();
        let host = self.pin();
        let device = registry.list()?.into_iter().find(|d| d.id == id).ok_or_else(invalid)?;
        let mut phone = [0; 32];
        hex::decode_to_slice(&device.phone, &mut phone).map_err(|_| invalid())?;
        let slot = Slot::new(&crate::paths::home(), host, phone, id, Role::Publisher)?;
        let (reader, record) = {
            let _registry = registry.lock()?;
            registry.authorize(id, host, phone)?;
            let _guard = slot.lock()?;
            let mut publisher = match slot.publisher() {
                Ok(p) => p,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let mut keys = Zeroizing::new([0; 64]);
                    getrandom::fill(&mut *keys).map_err(|e| io::Error::other(e.to_string()))?;
                    slot.save(&keys, 0)?;
                    slot.publisher()?
                }
                Err(e) => return Err(e),
            };
            let now = crate::work::managed::now();
            let record = publisher.seal(addr, now, &slot.binding)?;
            let (keys, _) = slot.load()?;
            slot.save(&keys, now)?;
            (publisher.reader(), record)
        };
        settings
            .publish_checked(&reader, &slot.binding, &record, || {
                let _registry = registry.lock()?;
                registry.authorize(id, host, phone).map(|_| ())
            })
            .await
    }

    pub async fn discover_registration(
        &self,
        settings: &Settings,
        host: [u8; 32],
        id: &str,
    ) -> io::Result<SocketAddr> {
        let slot = Slot::new(&crate::paths::home(), host, self.pin(), id, Role::Reader)?;
        let (keys, minimum) = slot.load()?;
        let reader = Reader {
            key: keys[..32].try_into().map_err(|_| invalid())?,
            secret: Zeroizing::new(keys[32..].try_into().map_err(|_| invalid())?),
        };
        let (addr, seq) =
            settings.resolve_host(&reader, &slot.binding, minimum).await.map_err(io::Error::other)?;
        slot.advance(&keys, seq)?;
        Ok(addr)
    }
}
#[cfg(test)]
mod persistence {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    use tempfile::tempdir;
    use zeroize::Zeroizing;

    use super::{Role, Slot};

    const ID: &str = "0123456789abcdef0123456789abcdef";
    const HOST: [u8; 32] = [0x11; 32];
    const PHONE: [u8; 32] = [0x22; 32];

    fn keys(b: u8) -> [u8; 64] {
        [b; 64]
    }

    fn open(home: &Path, role: Role) -> io::Result<Slot> {
        Slot::new(home, HOST, PHONE, ID, role)
    }

    fn blob(home: &Path, slot: &Slot) -> PathBuf {
        assert!(slot.path.is_relative());
        home.join(&slot.path)
    }

    #[test]
    fn install_survives_reload() {
        let dir = tempdir().unwrap();
        let home = dir.path();

        let slot = open(home, Role::Publisher).unwrap();
        slot.install(&keys(0xaa)).unwrap();
        let path = blob(home, &slot);
        assert!(path.is_file());
        assert!(!fs::read(path).unwrap().windows(64).any(|w| w == keys(0xaa)));
        drop(slot);

        let slot = open(home, Role::Publisher).unwrap();
        let (k, seq) = slot.load().unwrap();
        assert_eq!(*k, keys(0xaa));
        assert_eq!(seq, 0);
    }

    #[test]
    fn install_is_idempotent_only_for_same_key() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let slot = open(home, Role::Publisher).unwrap();

        slot.install(&keys(0x01)).unwrap();
        slot.install(&keys(0x01)).unwrap();
        assert!(slot.install(&keys(0x02)).is_err());

        drop(slot);
        let (k, seq) = open(home, Role::Publisher).unwrap().load().unwrap();
        assert_eq!(*k, keys(0x01));
        assert_eq!(seq, 0);
    }

    #[test]
    fn advance_is_monotonic_and_key_bound() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let slot = open(home, Role::Publisher).unwrap();
        slot.install(&keys(0x10)).unwrap();

        slot.advance(&keys(0x10), 0).unwrap();
        slot.advance(&keys(0x10), 5).unwrap();
        assert!(slot.advance(&keys(0x10), 4).is_err());
        assert!(slot.advance(&keys(0x10), 0).is_err());
        assert!(slot.advance(&keys(0x99), 9).is_err());

        drop(slot);
        let (k, seq): (Zeroizing<[u8; 64]>, u64) = open(home, Role::Publisher).unwrap().load().unwrap();
        assert_eq!(*k, keys(0x10));
        assert_eq!(seq, 5);
    }

    #[test]
    fn corrupted_blob_fails_load() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let slot = open(home, Role::Publisher).unwrap();
        slot.install(&keys(0x33)).unwrap();
        slot.advance(&keys(0x33), 7).unwrap();
        let path = blob(home, &slot);
        drop(slot);

        let mut raw = fs::read(&path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        fs::write(&path, &raw).unwrap();
        assert!(open(home, Role::Publisher).unwrap().load().is_err());

        fs::write(&path, b"not a rook blob").unwrap();
        assert!(open(home, Role::Publisher).unwrap().load().is_err());

        fs::write(&path, []).unwrap();
        assert!(open(home, Role::Publisher).unwrap().load().is_err());
    }

    #[test]
    fn roles_do_not_share_registration() {
        let dir = tempdir().unwrap();
        let home = dir.path();

        let pub_slot = open(home, Role::Publisher).unwrap();
        let read_slot = open(home, Role::Reader).unwrap();
        assert_ne!(pub_slot.path, read_slot.path);

        pub_slot.install(&keys(0x44)).unwrap();
        assert!(read_slot.load().is_err());

        read_slot.install(&keys(0x55)).unwrap();
        drop((pub_slot, read_slot));

        let (k, _) = open(home, Role::Publisher).unwrap().load().unwrap();
        assert_eq!(*k, keys(0x44));
        let (k, _) = open(home, Role::Reader).unwrap().load().unwrap();
        assert_eq!(*k, keys(0x55));
    }

    #[test]
    fn rejects_copied_state() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let source = open(home, Role::Publisher).unwrap();
        source.install(&keys(77)).unwrap();
        for other in [
            open(home, Role::Reader).unwrap(),
            Slot::new(home, HOST, PHONE, "1123456789abcdef0123456789abcdef", Role::Publisher).unwrap(),
            Slot::new(home, HOST, [3; 32], ID, Role::Publisher).unwrap(),
        ] {
            if source.path != other.path {
                fs::copy(blob(home, &source), blob(home, &other)).unwrap();
            }
            assert!(other.load().is_err());
        }
    }
}
