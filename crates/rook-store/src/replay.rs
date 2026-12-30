//! Replay boundaries are indexed in the same commit as their user event.
//! Forks rebuild the index from the copied prefix, never from the parent's tip.
use super::{Result, Store, WriteTransaction, schema};
use redb::ReadableTable;
use serde::{Deserialize, Serialize};

pub const PHONE: &str = "rook:phone:v1";
pub const LOCAL: &str = "rook:local-resume:v1";
pub const ATTACHMENTS: &str = "rook:attachments:v1";

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Boundary {
    pub phone: bool,
    /// First event eligible for automatic replay. Transcript browsing is unchanged.
    pub from: u64,
}

fn key(session: u128) -> String {
    format!("replay-boundary/{session:032x}")
}

impl Store {
    pub fn replay_boundary(&self, session: u128) -> Result<Boundary> {
        match self.kv_get_limited(&key(session), 32)? {
            None => Ok(Boundary::default()),
            Some(bytes) => Ok(postcard::from_bytes(&bytes)?),
        }
    }
}

pub(super) fn record(txn: &WriteTransaction, session: u128, seq: u64, label: &str) -> Result<()> {
    if !matches!(label, PHONE | LOCAL | ATTACHMENTS) {
        return Ok(());
    }
    let key = key(session);
    let mut kv = txn.open_table(schema::KV)?;
    let mut old = match kv.get(key.as_str())? {
        Some(value) => postcard::from_bytes::<Boundary>(value.value())?,
        None => Boundary::default(),
    };
    let phone = label == PHONE;
    if phone != old.phone {
        if !phone {
            old.from = seq;
        }
        old.phone = phone;
        kv.insert(key.as_str(), postcard::to_stdvec(&old)?.as_slice())?;
    }
    Ok(())
}
