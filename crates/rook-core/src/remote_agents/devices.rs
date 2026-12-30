//! Operator-owned controller grants. A connection must recheck its original
//! registration ID before every operation, even after the same phone pairs again.
pub mod audit;
pub mod inbox;
pub mod sync;
use super::pairing::{self, Invitation, Pairing, Pin};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "devices.json";
const LOCK: &str = "devices.lock";
const MAX_BYTES: usize = 768 * 1024;
const MAX_DEVICES: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: String,
    pub host: String,
    pub phone: String,
    pub route: String,
    #[serde(default = "legacy_tasks")]
    pub tasks: bool,
    policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    certificate: Option<String>,
}

// All pre-permission registrations were approved for route tasks.
fn legacy_tasks() -> bool {
    true
}

#[derive(Clone)]
pub struct Registry {
    config: PathBuf,
    directory: PathBuf,
}

/// Created only after mutual TLS and route validation. Recheck after
/// waiting for daemon locks, while serializing the actual commit with revoke.
pub struct ChatGrant {
    pub(super) registry: Registry,
    pub(super) registration: String,
    pub(super) route: String,
}

impl ChatGrant {
    pub fn id(&self) -> &str {
        &self.registration
    }
    pub fn tasks_enabled(&self) -> io::Result<bool> {
        self.registry.tasks_enabled(self.id())
    }
    pub fn task_overview(
        &self,
        rook: &crate::Rook,
        receipts: &[String],
    ) -> crate::Result<Vec<super::channel::request::TaskView>> {
        if receipts.len() > 8
            || receipts
                .iter()
                .enumerate()
                .any(|(i, r)| rook_store::parse_session_id(r).is_none() || receipts[..i].contains(r))
        {
            return Err(crate::CoreError::Other("invalid dashboard receipts".into()));
        }
        rook.controller_overview(&self.route, &self.registration, receipts)
    }
    pub fn record(&self, action: audit::Action, ok: bool) {
        self.registry.record(self.id(), action, ok);
    }
    pub fn admit(&self, config: &crate::Config, workspace: &Path) -> io::Result<impl Drop + use<>> {
        let guard = self.registry.lock()?;
        let mut bytes = [0; 16];
        hex::decode_to_slice(self.id(), &mut bytes).map_err(|_| invalid("invalid registration"))?;
        self.registry.validate_registration(&bytes, &self.route, config)?;
        let rule = config.inbound.routes.get(&self.route).ok_or_else(|| invalid("missing route"))?;
        if std::fs::canonicalize(&rule.workspace)? != workspace {
            return Err(invalid("workspace changed"));
        }
        Ok(guard)
    }
}

pub(crate) struct Guard(File);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid(device: &Device) -> bool {
    is_hex(&device.id, 32)
        && is_hex(&device.host, 64)
        && is_hex(&device.phone, 64)
        && device.host != device.phone
        && device.host.bytes().any(|b| b != b'0')
        && device.phone.bytes().any(|b| b != b'0')
        && super::name(&device.route)
        && is_hex(&device.policy, 64)
        && device.certificate.as_ref().is_none_or(|value| {
            value.len() <= 5464
                && STANDARD.decode(value).is_ok_and(|bytes| {
                    (1..=4096).contains(&bytes.len()) && hex::encode(Sha256::digest(&bytes)) == device.phone
                })
        })
}

fn check(devices: &[Device]) -> io::Result<()> {
    if devices.len() > MAX_DEVICES {
        return Err(invalid("too many devices"));
    }
    for (index, device) in devices.iter().enumerate() {
        if !valid(device) {
            return Err(invalid("invalid device"));
        }
        if devices[..index].iter().any(|other| other.id == device.id || other.phone == device.phone) {
            return Err(invalid("duplicate device"));
        }
    }
    Ok(())
}

impl Registry {
    pub fn operator() -> Self {
        Self { config: crate::paths::config_file(), directory: crate::paths::home().join("controllers") }
    }

    pub fn list(&self) -> io::Result<Vec<Device>> {
        Ok(self.book()?.devices)
    }

    fn book(&self) -> io::Result<sync::Book> {
        let text = match rook_contain::files::read_text(&self.directory, Path::new(FILE), MAX_BYTES) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(err) => return Err(err),
        };
        let book: sync::Book = if text.trim_start().starts_with('[') {
            sync::Book {
                devices: serde_json::from_str(&text).map_err(|_| invalid("malformed devices registry"))?,
                ..Default::default()
            }
        } else {
            serde_json::from_str(&text).map_err(|_| invalid("malformed controller sync registry"))?
        };
        book.validate()?;
        Ok(book)
    }

    fn update<T>(&self, edit: impl FnOnce(&mut Vec<Device>) -> io::Result<T>) -> io::Result<T> {
        self.edit_book(|book| edit(&mut book.devices))
    }

    fn edit_book<T>(&self, edit: impl FnOnce(&mut sync::Book) -> io::Result<T>) -> io::Result<T> {
        let guard = self.lock()?;
        let mut book = self.book()?;
        let outcome = edit(&mut book)?;
        book.validate()?;
        let bytes =
            if book.legacy() { serde_json::to_vec_pretty(&book.devices) } else { serde_json::to_vec(&book) }
                .map_err(|_| invalid("encode devices"))?;
        if bytes.len() > MAX_BYTES {
            return Err(invalid("device registry exceeds byte limit"));
        }
        rook_contain::files::write_private(&self.directory, Path::new(FILE), &bytes)?;
        drop(guard);
        Ok(outcome)
    }

    pub(crate) fn lock(&self) -> io::Result<Guard> {
        crate::paths::private_dir(&self.directory)?;
        let lock = rook_contain::files::lock_file(&self.directory, Path::new(LOCK))?;
        lock.try_lock().map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "devices registry busy"))?;
        Ok(Guard(lock))
    }

    pub fn set_tasks(&self, id: &str, enabled: bool) -> io::Result<()> {
        self.update(|devices| {
            let device = devices
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown device"))?;
            if enabled && device.policy != self.policy(&device.route)? {
                return Err(invalid("controller route changed; pair again"));
            }
            device.tasks = enabled;
            Ok(())
        })?;
        self.record(
            id,
            if enabled { audit::Action::TasksEnabled } else { audit::Action::TasksDisabled },
            true,
        );
        Ok(())
    }

    pub(super) fn tasks_enabled(&self, id: &str) -> io::Result<bool> {
        self.list()?
            .into_iter()
            .find(|d| d.id == id)
            .map(|d| d.tasks)
            .ok_or_else(|| invalid("unknown controller"))
    }

    pub(crate) fn validate_task(
        &self,
        registration: &[u8; 16],
        route: &str,
        config: &crate::Config,
    ) -> io::Result<()> {
        if !self.validate_registration(registration, route, config)?.tasks {
            return Err(invalid("controller tasks disabled"));
        }
        Ok(())
    }

    pub(super) fn validate_registration(
        &self,
        registration: &[u8; 16],
        route: &str,
        config: &crate::Config,
    ) -> io::Result<Device> {
        let id = hex::encode(registration);
        let device = self
            .list()?
            .into_iter()
            .find(|d| d.id == id && d.route == route)
            .ok_or_else(|| invalid("controller registration revoked"))?;
        if device.policy != self.policy(route)? || device.policy != Self::policy_for(config, route)? {
            return Err(invalid("controller route changed"));
        }
        Ok(device)
    }

    fn policy(&self, route: &str) -> io::Result<String> {
        let config = crate::Config::load_from(self.config.clone())
            .map_err(|_| invalid("cannot load operator config"))?;
        Self::policy_for(&config, route)
    }

    fn policy_for(config: &crate::Config, route: &str) -> io::Result<String> {
        if !config.inbound.enabled
            || !config.remote_agents.enabled
            || !config.remote_agents.routes.contains(route)
            || !config.inbound.errors().is_empty()
            || !config.remote_agents.errors().is_empty()
        {
            return Err(invalid("controller route unavailable"));
        }
        let rule = config.inbound.routes.get(route).ok_or_else(|| invalid("missing inbound route"))?;
        let root = std::fs::canonicalize(&rule.workspace)?;
        if !root.is_dir() {
            return Err(invalid("controller workspace unavailable"));
        }
        let bytes = serde_json::to_vec(&(route, rule, root)).map_err(|_| invalid("invalid route"))?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    pub(super) fn begin(&self, host: Pin, route: &str) -> io::Result<(Enrollment<'_>, Invitation)> {
        let policy = self.policy(route)?;
        let (pair, qr) = pairing::issue(host, route).map_err(invalid)?;
        Ok((Enrollment { registry: self, policy, pair }, qr))
    }

    /// The transport supplies both authenticated pins and retains this ID for the connection.
    /// Returns only the locally chosen route. No controller-selected workspace is accepted.
    pub fn authorize(&self, id: &str, host: Pin, phone: Pin) -> io::Result<String> {
        let device =
            self.list()?.into_iter().find(|d| d.id == id).ok_or_else(|| invalid("unknown controller"))?;
        if device.host != hex::encode(host)
            || device.phone != hex::encode(phone)
            || device.policy != self.policy(&device.route)?
        {
            return Err(invalid("controller authorization changed"));
        }
        Ok(device.route)
    }

    pub(super) fn certificates(&self, host: Pin) -> io::Result<Vec<(String, Vec<u8>)>> {
        let host = hex::encode(host);
        self.list()?
            .into_iter()
            .filter(|d| d.host == host)
            .filter_map(|d| d.certificate.map(|c| (d.id, c)))
            .map(|(id, encoded)| {
                Ok((id, STANDARD.decode(encoded).map_err(|_| invalid("invalid controller certificate"))?))
            })
            .collect()
    }

    fn register(
        &self,
        confirmed: pairing::Confirmed,
        policy: String,
        cert: Option<&[u8]>,
        tasks: bool,
    ) -> io::Result<Device> {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).map_err(|_| io::Error::other("entropy unavailable"))?;
        let device = Device {
            id: hex::encode(raw),
            host: hex::encode(confirmed.host),
            phone: hex::encode(confirmed.phone),
            route: confirmed.route,
            tasks,
            certificate: cert.map(|c| STANDARD.encode(c)),
            policy,
        };
        if !valid(&device) {
            return Err(invalid("invalid pairing"));
        }
        let paired = self.update(|devices| {
            if device.policy != self.policy(&device.route)? {
                return Err(invalid("controller route changed during enrollment"));
            }
            if devices.iter().any(|other| other.id == device.id || other.phone == device.phone) {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "device already registered"));
            }
            devices.push(device.clone());
            Ok(device)
        })?;
        self.record(&paired.id, audit::Action::Pair, true);
        Ok(paired)
    }

    pub fn revoke(&self, id: &str) -> io::Result<()> {
        self.edit_book(|book| {
            let devices = &mut book.devices;
            let index = devices
                .iter()
                .position(|device| device.id == id)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown device"))?;
            let removed = devices.remove(index);
            book.enqueue(&removed);
            Ok(())
        })?;
        self.record(id, audit::Action::Revoke, true);
        Ok(())
    }
}

/// Drop to cancel. Only the local UI should supply the second pin to confirm.
pub(super) struct Enrollment<'a> {
    registry: &'a Registry,
    policy: String,
    pair: Pairing,
}
impl Enrollment<'_> {
    pub(super) fn claim(&mut self, payload: &str, authenticated_phone: Pin) -> io::Result<()> {
        self.pair.claim(payload, authenticated_phone).map_err(invalid)
    }
    pub(super) fn confirm_certificate(self, cert: &[u8], tasks: bool) -> io::Result<Device> {
        self.confirm_inner(Sha256::digest(cert).into(), Some(cert), tasks)
    }
    #[cfg(test)]
    fn confirm(self, pin: Pin) -> io::Result<Device> {
        self.confirm_inner(pin, None, true)
    }
    fn confirm_inner(mut self, scanned_phone: Pin, cert: Option<&[u8]>, tasks: bool) -> io::Result<Device> {
        let confirmed = self.pair.confirm(scanned_phone).map_err(invalid)?;
        self.registry.register(confirmed, self.policy, cert, tasks)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    const HOST: Pin = [1; 32];
    const PHONE: Pin = [2; 32];

    pub(crate) fn registry(root: &Path) -> Registry {
        Registry { directory: root.join("controllers"), config: root.join("config.toml") }
    }

    pub(crate) fn configure(reg: &Registry, workspace: &Path) {
        let path = serde_json::to_string(workspace).unwrap();
        std::fs::write(
            &reg.config,
            format!(
                r#"
[remote_agents]
enabled=true
routes=["home"]
[inbound]
enabled=true
[inbound.routes.home]
workspace={path}
secret="home_key"
task="review"
"#
            ),
        )
        .unwrap();
    }

    fn enroll(reg: &Registry, phone: Pin) -> io::Result<Device> {
        let (mut pair, qr) = reg.begin(HOST, "home")?;
        pair.claim(qr.expose(), phone)?;
        pair.confirm(phone)
    }

    #[test]
    fn task_permission_survives_reopen_and_does_not_change_chat_admission() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let root = tmp.path().canonicalize().unwrap();
        let cfg = crate::Config::load_from(reg.config.clone()).unwrap();
        let d = enroll(&reg, PHONE).unwrap();
        let other = enroll(&reg, [3; 32]).unwrap();
        let id = hex::decode(&d.id).unwrap().try_into().unwrap();
        let mut legacy = serde_json::to_value(reg.list().unwrap()).unwrap();
        legacy[0].as_object_mut().unwrap().remove("tasks");
        std::fs::write(reg.directory.join(FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(reg.validate_task(&id, "home", &cfg).is_ok());
        let guard = reg.lock().unwrap();
        assert!(reg.set_tasks(&d.id, false).is_err());
        drop(guard);
        reg.set_tasks(&d.id, false).unwrap();
        let fresh = registry(tmp.path());
        assert!(!fresh.tasks_enabled(&d.id).unwrap());
        assert!(fresh.tasks_enabled(&other.id).unwrap());
        assert!(fresh.validate_task(&id, "home", &cfg).is_err());
        let grant = ChatGrant { registry: fresh.clone(), registration: d.id.clone(), route: "home".into() };
        drop(grant.admit(&cfg, &root).unwrap());
        fresh.set_tasks(&d.id, true).unwrap();
        reg.validate_task(&id, "home", &cfg).unwrap();
        reg.revoke(&d.id).unwrap();
        assert!(reg.set_tasks(&d.id, true).is_err());
    }

    #[test]
    fn chat_waiter_cannot_commit_after_revoke_or_repair() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let root = tmp.path().canonicalize().unwrap();
        let cfg = crate::Config::load_from(reg.config.clone()).unwrap();
        let old = enroll(&reg, PHONE).unwrap();
        let grant = ChatGrant { registry: reg.clone(), registration: old.id.clone(), route: "home".into() };
        assert!(grant.admit(&cfg, &root.join("other")).is_err());
        let commit = grant.admit(&cfg, &root).unwrap();
        assert_eq!(reg.revoke(&old.id).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(commit);
        reg.revoke(&old.id).unwrap();
        assert!(grant.admit(&cfg, &root).is_err());
        let fresh = enroll(&reg, PHONE).unwrap();
        assert_ne!(old.id, fresh.id);
        assert!(grant.admit(&cfg, &root).is_err());
        let rows = reg.activity().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].action, audit::Action::Revoke);
        assert_eq!(rows[1].device, old.id);
        let text = std::fs::read_to_string(reg.directory.join("activity.json")).unwrap();
        assert!(!text.contains(&old.phone) && !text.contains("home_key") && !text.contains(&old.host));
    }

    #[test]
    fn registration_survives_restart_but_revoked_connection_never_revives() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        assert!(reg.list().unwrap().is_empty());
        assert!(reg.begin(HOST, "home").is_err());
        configure(&reg, tmp.path());
        let d = enroll(&reg, PHONE).unwrap();
        assert!(enroll(&reg, PHONE).is_err());
        let fresh = registry(tmp.path());
        assert_eq!(fresh.authorize(&d.id, HOST, PHONE).unwrap(), "home");
        assert!(fresh.authorize(&d.id, [3; 32], PHONE).is_err());
        assert!(fresh.authorize(&d.id, HOST, [3; 32]).is_err());
        assert!(fresh.revoke(&d.id[..16]).is_err());
        fresh.revoke(&d.id).unwrap();
        assert!(reg.authorize(&d.id, HOST, PHONE).is_err());
        let next = enroll(&fresh, PHONE).unwrap();
        assert_ne!(d.id, next.id);
        assert!(reg.authorize(&d.id, HOST, PHONE).is_err());
        assert!(reg.authorize(&next.id, HOST, PHONE).is_ok());
    }

    #[test]
    fn changed_workspace_denies_existing_and_pending_devices_but_allows_revocation() {
        let tmp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let d = enroll(&reg, PHONE).unwrap();
        let (mut pending, qr) = reg.begin(HOST, "home").unwrap();
        pending.claim(qr.expose(), [3; 32]).unwrap();
        configure(&reg, other.path());
        assert!(pending.confirm([3; 32]).is_err());
        assert!(reg.authorize(&d.id, HOST, PHONE).is_err());
        std::fs::write(&reg.config, "invalid").unwrap();
        assert!(reg.authorize(&d.id, HOST, PHONE).is_err());
        reg.revoke(&d.id).unwrap();
    }

    #[test]
    fn busy_corrupt_or_overfull_registry_never_loses_existing_grants() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = registry(tmp.path());
        configure(&reg, tmp.path());
        let d = enroll(&reg, PHONE).unwrap();
        let lock = rook_contain::files::lock_file(&reg.directory, Path::new(LOCK)).unwrap();
        lock.try_lock().unwrap();
        assert!(reg.revoke(&d.id).is_err());
        lock.unlock().unwrap();
        let many: Vec<_> = (2..=34)
            .map(|i| Device { id: hex::encode([i; 16]), phone: hex::encode([i; 32]), ..d.clone() })
            .collect();
        assert!(check(&many[..32]).is_ok());
        assert!(check(&many).is_err());
        assert!(check(&[d.clone(), d.clone()]).is_err());
        let path = reg.directory.join(FILE);
        for bad in [vec![b' '; MAX_BYTES + 1], b"{".to_vec(), serde_json::to_vec(&many).unwrap()] {
            std::fs::write(&path, &bad).unwrap();
            assert!(reg.authorize(&d.id, HOST, PHONE).is_err());
            assert!(enroll(&reg, [4; 32]).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bad);
        }
    }
}
