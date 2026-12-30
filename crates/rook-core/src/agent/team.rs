//! One board per native turn family. Mutate and snapshot under the same
//! membership lock, so cancellation cannot strand a task or race a claim.
use crate::{CoreError, Rook};
use rook_store::format_session_id;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) const TOOL: &str = "team_tasks";
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List {},
    Remember {
        note: String,
    },
    Forget {
        id: usize,
    },
    Create {
        title: String,
        #[serde(default)]
        after: Vec<usize>,
    },
    Claim {
        id: Option<usize>,
    },
    Progress {
        id: usize,
        note: String,
    },
    Release {
        id: usize,
    },
    Complete {
        id: usize,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct Task {
    id: usize,
    title: String,
    after: Vec<usize>,
    owner: Option<String>,
    done: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    note: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Note {
    id: usize,
    author: String,
    text: String,
}

// Keep the worker's bounded public exchanges on the named board. Each
// assignment still has its own cost, undo and cancellation receipts.
#[derive(Clone, Serialize, Deserialize)]
struct Exchange {
    session: String,
    task: String,
    reply: String,
    status: String,
}
pub(super) fn valid_role(role: &str) -> bool {
    !role.is_empty()
        && role.len() <= 32
        && role.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Board {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_budget: Option<crate::team_budget::Report>,
    tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    notes: Vec<Note>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    roles: BTreeMap<String, Vec<Exchange>>,
    revision: u64,
}

impl Board {
    pub(super) fn assign(&mut self, role: &str, session: u128, task: &str) -> Result<String, String> {
        if !valid_role(role) || (!self.roles.contains_key(role) && self.roles.len() >= 8) {
            return Err("use up to 8 distinct named roles per board".into());
        }
        let history = self.roles.entry(role.to_owned()).or_default();
        if history.last().is_some_and(|e| e.status == "running") {
            return Err("that team role is already busy".into());
        }
        let context = json!({"role":role,"previous":history}).to_string();
        if history.len() == 4 {
            history.remove(0);
        }
        history.push(Exchange {
            session: format_session_id(session),
            task: rook_tools::elide_middle(task, 320),
            reply: String::new(),
            status: "running".into(),
        });
        self.revision += 1;
        Ok(context)
    }
    pub(super) fn returned(
        &mut self,
        role: &str,
        session: u128,
        reply: &str,
        done: bool,
    ) -> Result<(), String> {
        let row = self
            .roles
            .get_mut(role)
            .and_then(|h| h.last_mut())
            .filter(|e| e.session == format_session_id(session) && e.status == "running")
            .ok_or("team assignment changed")?;
        row.reply = rook_tools::elide_middle(reply, 1024);
        row.status = if done { "finished" } else { "incomplete" }.into();
        self.revision += 1;
        Ok(())
    }
    pub(super) fn interrupt_role(&mut self, role: &str, session: u128) {
        if let Some(row) = self.roles.get_mut(role).and_then(|h| h.last_mut())
            && row.session == format_session_id(session)
            && row.status == "running"
        {
            row.status = "interrupted".into();
            self.revision += 1;
        }
    }

    pub(super) fn leave(&mut self, agent: &str) {
        for t in &mut self.tasks {
            if !t.done && t.owner.as_deref() == Some(agent) {
                t.owner = None;
                self.revision += 1;
            }
        }
    }

    pub(super) fn update(
        &mut self,
        actor: u128,
        lead: bool,
        args: Value,
        redact: impl FnOnce(&str) -> String,
    ) -> Result<Value, String> {
        let action: Request =
            serde_json::from_value(args).map_err(|_| "invalid team_tasks action or arguments")?;
        let agent = format_session_id(actor);
        let mut changed = None;
        match action {
            Request::List {} => {}
            Request::Remember { note } => {
                let text = redact(note.trim());
                if text.is_empty() || text.len() > 256 || text.chars().any(char::is_control) {
                    return Err("use a one-line shared note of 1–256 UTF-8 bytes".into());
                }
                if !self.notes.iter().any(|n| n.text == text) {
                    if self.notes.len() >= 12 {
                        return Err("shared notes full; ask the lead to forget an obsolete note".into());
                    }
                    // Never recycle a removed note ID. An old request must not delete its successor.
                    let id = usize::try_from(self.revision + 1).map_err(|_| "note ID limit")?;
                    self.notes.push(Note { id, author: agent.clone(), text });
                    changed = Some(id);
                }
            }
            Request::Forget { id } => {
                if !lead {
                    return Err("only the lead may remove shared notes".into());
                }
                let pos = self.notes.iter().position(|n| n.id == id).ok_or("unknown note ID")?;
                self.notes.remove(pos);
                changed = Some(id);
            }
            Request::Create { title, mut after } => {
                if !lead {
                    return Err("only the lead may create tasks".into());
                }
                let title = redact(title.trim());
                if title.is_empty() || title.len() > 240 || title.chars().any(char::is_control) {
                    return Err("use a one-line title of 1–240 UTF-8 bytes".into());
                }
                if self.tasks.len() >= 32 || self.tasks.iter().any(|t| t.title == title) {
                    return Err("use at most 32 distinct tasks".into());
                }
                after.sort_unstable();
                after.dedup();
                let id = self.tasks.len() + 1;
                if after.iter().any(|&v| v == 0 || v >= id) {
                    return Err("dependencies must be existing task IDs".into());
                }
                self.tasks.push(Task { id, title, after, owner: None, done: false, note: String::new() });
                changed = Some(id);
            }
            Request::Claim { id } => {
                let pos = self
                    .tasks
                    .iter()
                    .position(|t| {
                        id.is_none_or(|i| i == t.id)
                            && !t.done
                            && t.owner.is_none()
                            && t.after.iter().all(|i| self.tasks[i - 1].done)
                    })
                    .ok_or("no matching task ready to claim; list and check dependencies and owners")?;
                self.tasks[pos].owner = Some(agent.clone());
                changed = Some(pos + 1);
            }
            Request::Progress { id, note } => {
                let t = self.tasks.iter_mut().find(|t| t.id == id).ok_or("unknown task")?;
                if t.done || t.owner.as_ref() != Some(&agent) {
                    return Err("only the current owner can record progress".into());
                }
                let note = redact(note.trim());
                if note.is_empty() || note.len() > 384 || note.chars().any(char::is_control) {
                    return Err("use a one-line progress note of 1–384 UTF-8 bytes".into());
                }
                t.note = note;
                changed = Some(id);
            }
            Request::Complete { id } | Request::Release { id } => {
                let t = self.tasks.iter_mut().find(|t| t.id == id).ok_or("unknown task")?;
                if t.done || t.owner.as_ref() != Some(&agent) {
                    return Err("only the current owner can release or complete an open task".into());
                }
                if matches!(action, Request::Complete { .. }) {
                    t.done = true;
                } else {
                    t.owner = None;
                }
                changed = Some(id);
            }
        }
        self.revision += u64::from(changed.is_some());
        let roster: BTreeMap<_, _> = self
            .roles
            .iter()
            .filter_map(|(name, h)| h.last().map(|e| (name, json!({"session":e.session,"status":e.status}))))
            .collect();
        Ok(
            json!({"revision":self.revision,"tasks":self.tasks,"notes":self.notes,"roster":roster,"changed":changed,"actor":agent}),
        )
    }
}

// Keep a single bounded companion. Session deletion removes this suffix in
// the same transaction. A fork has its own ID and cannot inherit live work.
const LIMIT: usize = 1024 * 1024;
type Archive = BTreeMap<String, Board>;
fn key(session: u128) -> String {
    format!("team-v1/{session:032x}")
}
fn read(rook: &Rook, session: u128) -> crate::Result<(Archive, Option<Vec<u8>>)> {
    let bytes = rook.store.kv_get_limited(&key(session), LIMIT)?;
    let boards: Archive = match &bytes {
        None => Archive::new(),
        Some(raw) => {
            serde_json::from_slice(raw).map_err(|_| CoreError::Other("invalid team archive".into()))?
        }
    };
    if boards.len() > 16
        || boards.values().any(|b| {
            b.roles.len() > 8
                || b.roles.iter().any(|(role, h)| {
                    !valid_role(role)
                        || h.is_empty()
                        || h.len() > 4
                        || h.iter().any(|e| {
                            rook_store::parse_session_id(&e.session).is_none()
                                || e.task.len() > 512
                                || e.reply.len() > 1280
                                || !matches!(e.status.as_str(), "interrupted" | "finished" | "incomplete")
                        })
                })
                || b.notes.len() > 12
                || b.notes.iter().any(|n| {
                    n.id == 0
                        || n.id as u64 > b.revision
                        || n.text.is_empty()
                        || n.text.len() > 256
                        || n.text.chars().any(char::is_control)
                        || rook_store::parse_session_id(&n.author).is_none()
                })
                || b.tasks.len() > 32
                || b.revision > u64::MAX / 2
                || b.tasks.iter().enumerate().any(|(i, t)| {
                    t.id != i + 1
                        || t.after.iter().any(|&v| v == 0 || v >= t.id)
                        || (!t.done && t.owner.is_some())
                })
        })
    {
        return Err(CoreError::Other("invalid team board".into()));
    }
    Ok((boards, bytes))
}
pub(super) fn completed(rook: &Rook, parent: u128, board: &str, child: &str) -> crate::Result<bool> {
    let (boards, _) = read(rook, parent)?;
    Ok(boards
        .get(board)
        .is_some_and(|b| b.roles.values().flatten().any(|e| e.session == child && e.status == "finished")))
}
impl Rook {
    /// Read archived progress without acquiring or reviving any agent.
    pub fn team_boards(&self, session: u128) -> crate::Result<Value> {
        Ok(json!(read(self, session)?.0))
    }
}
pub(super) struct Saved {
    session: u128,
    name: String,
    archive: Archive,
    expected: Option<Vec<u8>>,
}
impl Saved {
    pub(super) fn open(rook: &Rook, session: u128, name: &str) -> crate::Result<(Self, Board)> {
        if name.is_empty()
            || name.len() > 48
            || !name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(CoreError::Other("invalid board name".into()));
        }
        let (mut archive, expected) = read(rook, session)?;
        let current = archive.remove(name);
        if archive.len() >= 16 {
            return Err(CoreError::Other("16 boards per session; reuse an existing name".into()));
        }
        Ok((Self { session, name: name.to_owned(), archive, expected }, current.unwrap_or_default()))
    }
    pub(super) fn save(&mut self, rook: &Rook, board: &Board) -> Result<(), String> {
        // Ownership is a live membership lease. Never restore an incomplete
        // claim from a previous process, including after an unclean shutdown.
        let mut copy = board.clone();
        // A crash cannot leave a permanent claim or imply successful delivery.
        for h in copy.roles.values_mut() {
            if let Some(row) = h.last_mut()
                && row.status == "running"
            {
                row.status = "interrupted".into();
            }
        }
        for t in &mut copy.tasks {
            if !t.done {
                t.owner = None;
            }
        }
        let mut archive = self.archive.clone();
        archive.insert(self.name.clone(), copy);
        let raw = serde_json::to_vec(&archive).map_err(|_| "cannot encode team board")?;
        if raw.len() > LIMIT {
            return Err("team archive full".into());
        }
        let k = key(self.session);
        if !rook
            .store
            .kv_update_checked(&k, self.expected.as_deref(), &[(&k, &raw)], Some(self.session))
            .map_err(|_| "unable to save task board")?
        {
            return Err("board changed in another turn; reopen before continuing".into());
        }
        self.expected = Some(raw);
        Ok(())
    }
    pub(super) fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn team_board_role_leases_and_bounded_history() {
        let mut b = Board::default();
        assert!(b.assign("invalid name", 1, "task").is_err());
        b.assign("qa", 1, "first").unwrap();
        assert!(b.assign("qa", 2, "collision").is_err());
        assert!(b.returned("qa", 2, "wrong owner", true).is_err());
        b.interrupt_role("qa", 1);
        assert!(b.assign("qa", 2, "second").unwrap().contains("interrupted"));
        b.returned("qa", 2, "QA_HISTORY", true).unwrap();
        assert!(!b.assign("build", 3, "build").unwrap().contains("QA_HISTORY"));
        for id in 4..10 {
            let history = b.assign("qa", id, "next").unwrap();
            if id == 4 {
                assert!(history.contains("QA_HISTORY"));
            }
            b.returned("qa", id, "result", true).unwrap();
        }
        assert_eq!(b.roles["qa"].len(), 4);
        assert!(!b.assign("qa", 10, "last").unwrap().contains("QA_HISTORY"));
    }
    #[test]
    fn team_board_shared_notes_are_bounded_and_attributed() {
        let mut board = Board::default();
        let mut run = |id, args| board.update(id, id == 1, args, |s| s.replace("secret", "masked"));
        let first = run(2, json!({"action":"remember","note":"check secret"})).unwrap();
        assert_eq!(first["notes"][0]["author"], format_session_id(2));
        assert_eq!(first["notes"][0]["text"], "check masked");
        assert!(run(2, json!({"action":"remember","note":"x","author":"fake"})).is_err());
        assert_eq!(run(3, json!({"action":"remember","note":"check masked"})).unwrap()["revision"], 1);
        assert!(run(2, json!({"action":"forget","id":1})).is_err());
        run(1, json!({"action":"forget","id":1})).unwrap();
        for n in 0..12 {
            run(3, json!({"action":"remember","note":n.to_string()})).unwrap();
        }
        assert!(run(1, json!({"action":"forget","id":1})).is_err());
        assert!(run(3, json!({"action":"remember","note":"overflow"})).is_err());
    }
    #[test]
    fn team_board_storage_guards_session_and_late_writes() {
        let dir = tempfile::tempdir().unwrap();
        let rook = Rook::from_parts(
            rook_store::Store::open(dir.path()).unwrap(),
            crate::Config::default(),
            rook_skills::Environment::bare("linux", "x86_64", "test"),
            rook_skills::SkillIndex::default(),
            dir.path().to_path_buf(),
        );
        let session = rook.start_session("board").unwrap();
        let other = rook.start_session("other").unwrap();
        assert!(Saved::open(&rook, session, "bad/name").is_err());
        let (mut current, mut board) = Saved::open(&rook, session, "build").unwrap();
        let (mut stale, _) = Saved::open(&rook, session, "build").unwrap();
        board.update(session, true, json!({"action":"create","title":"A"}), |s| s.into()).unwrap();
        board.update(2, false, json!({"action":"claim"}), |s| s.into()).unwrap();
        assert!(
            board.update(3, false, json!({"action":"progress","id":1,"note":"bad"}), |s| s.into()).is_err()
        );
        board
            .update(2, false, json!({"action":"progress","id":1,"note":"secret"}), |_| "hidden".into())
            .unwrap();
        board.assign("qa", 2, "check").unwrap();
        current.save(&rook, &board).unwrap();
        assert!(stale.save(&rook, &board).is_err());
        assert!(rook.team_boards(other).unwrap()["build"].is_null());
        let (_, restored) = Saved::open(&rook, session, "build").unwrap();
        assert_eq!(restored.roles["qa"][0].status, "interrupted");
        assert_eq!(board.roles["qa"][0].status, "running");
        assert!(restored.tasks[0].owner.is_none());
        assert_eq!(restored.tasks[0].note, "hidden");
        assert!(board.tasks[0].owner.is_some());
        rook.delete_session(session).unwrap();
        assert!(rook.store.kv_get(&key(session)).unwrap().is_none());
        assert!(current.save(&rook, &board).is_err());
    }
    #[test]
    fn team_board_ownership_and_dependencies() {
        let mut board = Board::default();
        let mut run = |id, args| board.update(id, id == 1, args, |s| s.replace("secret", "hidden"));
        assert!(run(2, json!({"action":"create","title":"A"})).is_err());
        assert!(run(1, json!({"action":"create","title":"A","after":[1]})).is_err());
        let first = run(1, json!({"action":"create","title":"secret"})).unwrap();
        assert_eq!(first["tasks"][0]["title"], "hidden");
        run(1, json!({"action":"create","title":"B","after":[1]})).unwrap();
        assert!(run(2, json!({"action":"claim","id":2})).is_err());
        assert!(run(2, json!({"action":"claim","owner":"lead"})).is_err());
        run(2, json!({"action":"claim"})).unwrap();
        assert!(run(3, json!({"action":"claim"})).is_err());
        assert!(run(1, json!({"action":"complete","id":1})).is_err());
        run(2, json!({"action":"release","id":1})).unwrap();
        run(3, json!({"action":"claim"})).unwrap();
        run(3, json!({"action":"complete","id":1})).unwrap();
        assert_eq!(run(3, json!({"action":"claim"})).unwrap()["changed"], 2);
        board.leave(&format_session_id(3));
        let next = board.update(2, false, json!({"action":"claim"}), |s| s.to_owned()).unwrap();
        assert_eq!(next["changed"], 2);
        assert_eq!(next["tasks"][0]["owner"], format_session_id(3));
        assert_eq!(next["revision"], 9);
    }
}
