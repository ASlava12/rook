//! Local activity history. Never include a request body, peer address, route,
//! credential, response or error string. Polling should not displace user actions.
use super::{Guard, Registry, invalid, is_hex};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const CAPACITY: usize = 256;
const FILE: &str = "activity.json";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Pair,
    Revoke,
    PeerRevoke,
    TasksEnabled,
    TasksDisabled,
    TaskSubmit,
    TaskCancel,
    TaskResult,
    ChatRead,
    ChatContinue,
    ChatStop,
    ChatReview,
    ChatAllowOnce,
    ChatDeny,
    FileReceived,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub time: u64,
    pub device: String,
    pub action: Action,
    pub ok: bool,
}

impl Registry {
    /// Oldest first. Only the operator's local CLI exposes these entries.
    pub fn activity(&self) -> io::Result<Vec<Entry>> {
        let text = match rook_contain::files::read_text(&self.directory, Path::new(FILE), 64 * 1024) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let rows: Vec<Entry> = serde_json::from_str(&text).map_err(|_| invalid("invalid device history"))?;
        if rows.len() > CAPACITY || rows.iter().any(|e| !is_hex(&e.device, 32) || e.time > 253402300799) {
            return Err(invalid("invalid device history"));
        }
        Ok(rows)
    }

    /// Recording failure must not undo revocation or cause a caller to retry a committed action.
    pub(crate) fn record(&self, device: &str, action: Action, ok: bool) {
        if self.append_activity(device, action, ok).is_err() {
            tracing::warn!("controller activity could not be recorded");
        }
    }

    fn append_activity(&self, device: &str, action: Action, ok: bool) -> io::Result<()> {
        if !is_hex(device, 32) {
            return Err(invalid("invalid device ID"));
        }
        let lock = rook_contain::files::lock_file(&self.directory, Path::new("activity.lock"))?;
        lock.try_lock().map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        let _guard = Guard(lock);
        let mut rows = self.activity()?;
        if rows.len() == CAPACITY {
            rows.remove(0);
        }
        rows.push(Entry {
            time: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            device: device.into(),
            action,
            ok,
        });
        let data = serde_json::to_vec(&rows).map_err(io::Error::other)?;
        rook_contain::files::write_private(&self.directory, Path::new(FILE), &data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_and_closed_schema() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = Registry { config: tmp.path().join("config.toml"), directory: tmp.path().to_owned() };
        let id = "f".repeat(32);
        assert!(reg.append_activity("not an ID", Action::TaskResult, true).is_err());
        let rows = (0..CAPACITY)
            .map(|time| Entry { time: time as u64, device: id.clone(), action: Action::ChatStop, ok: false })
            .collect::<Vec<_>>();
        let path = tmp.path().join(FILE);
        std::fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();
        reg.append_activity(&id, Action::Revoke, true).unwrap();
        let saved = reg.activity().unwrap();
        assert_eq!(saved.len(), CAPACITY);
        assert_eq!(saved.first().unwrap().time, 1);
        assert_eq!(saved.last().unwrap().action, Action::Revoke);
        std::fs::write(&path, "[{\"secret\":\"sensitive\"}]").unwrap();
        assert!(reg.activity().is_err());
        assert!(reg.append_activity(&id, Action::Pair, true).is_err());
    }
}
