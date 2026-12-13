//! File review is anchored to tool checkpoints. The client supplies only a
//! snapshot token. No path or replacement bytes are accepted from the editor.
use super::{Change, FileSet, MAX_DIFF_BYTES, ObjectId, Result, Rook, compare};
use crate::CoreError;
use rook_contain::files::{RecoveryFiles, file_mode};
use rook_store::EventKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::{Path, PathBuf},
};

fn bad(e: impl ToString) -> CoreError {
    CoreError::Other(e.to_string())
}
fn boundary(rook: &Rook) -> Result<RecoveryFiles> {
    RecoveryFiles::open(&rook.workspace, Path::new("."), false).map_err(bad)
}
type State = Option<(String, u32)>;
fn live(dir: &RecoveryFiles, path: &Path) -> Result<(State, Option<Vec<u8>>)> {
    match dir.read(path, MAX_DIFF_BYTES) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok((None, None)),
        Err(e) => Err(bad(e)),
        Ok(bytes) => {
            let mode = file_mode(&dir.metadata(path).map_err(bad)?);
            Ok((Some((ObjectId::of(&bytes).to_hex(), mode)), Some(bytes)))
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    before: State,
    after: State,
}
fn receipt_key(session: u128, seq: u64) -> String {
    format!("edit-review/{session}/{seq}")
}
pub(crate) struct Capture {
    seq: u64,
    files: Vec<(PathBuf, String, State)>,
}
impl Capture {
    pub(crate) fn new(rook: &Rook, seq: u64, paths: &[PathBuf]) -> Self {
        let mut files = vec![];
        if let Ok(dir) = boundary(rook)
            && let Ok(root) = rook.workspace.canonicalize()
        {
            for path in paths {
                if let Ok(rel) = path.strip_prefix(&root)
                    && let Some(name) = rel.to_str()
                    && let Ok((before, _)) = live(&dir, rel)
                {
                    files.push((path.clone(), name.replace(std::path::MAIN_SEPARATOR, "/"), before));
                }
            }
        }
        Self { seq, files }
    }
    pub(crate) fn finish(
        self,
        rook: &Rook,
        session: u128,
        hashes: Option<Value>,
        deleted: bool,
    ) -> Result<()> {
        let dir = boundary(rook)?;
        let mut verified = BTreeMap::new();
        for (path, name, before) in self.files {
            let Ok((after, bytes)) = live(&dir, Path::new(&name)) else { continue };
            let matches = match bytes {
                Some(bytes) if !deleted => {
                    let digest = format!("{:x}", Sha256::digest(&bytes));
                    hashes.as_ref().and_then(Value::as_array).is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row[0].as_str().is_some_and(|p| Path::new(p) == path) && row[1] == digest
                        })
                    })
                }
                None => deleted,
                _ => false,
            };
            if matches {
                verified.insert(name, Receipt { before, after });
            }
        }
        if !verified.is_empty() {
            rook.store.kv_update_session_values(
                session,
                &[(&receipt_key(session, self.seq), &serde_json::to_vec(&verified)?)],
            )?;
        }
        Ok(())
    }
}

fn revert_hunk(before: &[u8], after: &[u8], index: usize) -> Result<Vec<u8>> {
    let old = std::str::from_utf8(before).map_err(bad)?;
    let new = std::str::from_utf8(after).map_err(bad)?;
    let diff = similar::TextDiff::from_lines(old, new);
    let groups = diff.grouped_ops(3);
    let group = groups.get(index).filter(|_| groups.len() > 1).ok_or_else(|| bad("Unknown diff hunk"))?;
    let first = group.first().ok_or_else(|| bad("Empty diff hunk"))?;
    let last = group.last().unwrap_or(first);
    let mut result = String::new();
    result.extend(diff.iter_new_slices().take(first.new_range().start));
    result.extend(diff.iter_old_slices().take(last.old_range().end).skip(first.old_range().start));
    result.extend(diff.iter_new_slices().skip(last.new_range().end));
    if result.len() > MAX_DIFF_BYTES {
        return Err(bad("Partial restore exceeds review limit"));
    }
    Ok(result.into_bytes())
}

struct Entry {
    original: Option<String>,
    receipt: Option<Receipt>,
    token: String,
    partial_key: String,
    decision: Option<String>,
}
impl Rook {
    /// Review only this workspace, including delegates writing the same tree.
    /// Accepted versions form a new baseline. A gap in the sequence of
    /// verified writes also starts a new baseline, preserving intervening edits.
    pub fn file_review(&self, session: u128, decision: Option<(&str, bool, Option<usize>)>) -> Result<Value> {
        if self.config.execution_environment.native_workspace {
            return Err(bad("local file review only"));
        }
        let root = self.workspace.canonicalize().map_err(bad)?;
        let dir = boundary(self)?;
        let mut commands = BTreeSet::new();
        let mut watched = true;
        let mut checkpoints = Vec::new();
        let mut owners = self.delegated_after(session, 0)?;
        owners.push(session);
        for owner in owners {
            for event in self.store.events(owner, 0, usize::MAX)? {
                if event.record.kind == EventKind::Note && event.record.label == crate::agent::WROTE {
                    let data: Value = serde_json::from_slice(&self.store.get(&event.record.body)?)?;
                    watched &= data["complete"].as_bool().unwrap_or(true);
                    for path in data["paths"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                        commands.insert(path.to_owned());
                    }
                }
                if event.record.kind == EventKind::Checkpoint {
                    let order = self
                        .store
                        .kv_get(&format!("checkpoint-order/{owner}/{}", event.seq))?
                        .and_then(|b| b.try_into().ok())
                        .map(u64::from_le_bytes);
                    checkpoints.push((order, event.record.ts, owner, event));
                }
            }
        }
        checkpoints.sort_by_key(|(order, ts, _, e)| (order.is_some(), order.unwrap_or(*ts as u64), e.seq));
        let mut entries = BTreeMap::<String, Entry>::new();
        for (_, _, owner, event) in checkpoints {
            let set = FileSet::load(&self.store, &event.record.body)?;
            if Path::new(&set.root).canonicalize().ok().as_ref() != Some(&root) {
                continue;
            }
            let mut verified: BTreeMap<String, Receipt> =
                match self.store.kv_get(&receipt_key(owner, event.seq))? {
                    Some(raw) => serde_json::from_slice(&raw)?,
                    None => BTreeMap::new(),
                };
            for (name, original) in set
                .files
                .iter()
                .map(|(n, h)| (n, Some(h.clone())))
                .chain(set.absent.iter().map(|n| (n, None)))
            {
                if name.is_empty()
                    || !Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_)))
                {
                    continue;
                }
                let mut receipt =
                    verified.remove(name).filter(|r| r.before.as_ref().map(|v| &v.0) == original.as_ref());
                let previous = entries.get(name);
                if let Some(new) = &mut receipt
                    && let Some(prev) =
                        previous.filter(|v| v.decision.is_none()).and_then(|v| v.receipt.as_ref())
                    && prev.after == new.before
                {
                    new.before = prev.before.clone();
                }
                let token = ObjectId::of(&serde_json::to_vec(&(
                    session.to_string(),
                    owner.to_string(),
                    event.seq,
                    name,
                    &receipt,
                ))?)
                .to_hex();
                let partial_key = format!("edit-partial/{token}");
                let token = if let Some(current) = &mut receipt
                    && let Some(data) = self.store.kv_get_limited(&partial_key, 1024)?
                {
                    current.after = Some(serde_json::from_slice(&data)?);
                    ObjectId::of(&serde_json::to_vec(&(token, &current.after))?).to_hex()
                } else {
                    token
                };
                let saved = self
                    .store
                    .kv_get(&format!("edit-decision/{token}"))?
                    .map(|v| String::from_utf8_lossy(&v).into_owned());
                let original = match &receipt {
                    Some(r) => r.before.as_ref().map(|v| v.0.clone()),
                    None => previous.map_or(original, |p| p.original.clone()),
                };
                entries
                    .insert(name.clone(), Entry { original, receipt, token, partial_key, decision: saved });
            }
        }
        let mut files = vec![];
        let mut remaining = 512 * 1024usize;
        for (name, entry) in entries {
            if decision.is_some_and(|(token, _, _)| token != entry.token) {
                continue;
            }
            let path = Path::new(&name);
            let _claim =
                if decision.is_some() { Some(self.writing(session, &[root.join(path)])?) } else { None };
            let current = live(&dir, path);
            let before = entry
                .original
                .as_deref()
                .map(|h| {
                    let id = ObjectId::from_hex(h).ok_or_else(|| bad("invalid checkpoint"))?;
                    self.store.get_limited(&id, MAX_DIFF_BYTES, MAX_DIFF_BYTES * 2).map_err(bad)
                })
                .transpose();
            let (Ok((state, now)), Ok(was)) = (current, before) else {
                if decision.is_some() {
                    return Err(bad("File unavailable or over review limit"));
                }
                files.push(json!({"path":name,"status":"unavailable"}));
                continue;
            };
            let status = match &entry.receipt {
                None => "unverified",
                Some(r) if entry.decision.as_deref() == Some("rejected") && state == r.before => "rejected",
                Some(r) if r.after != state || entry.decision.as_deref() == Some("rejected") => "conflict",
                Some(_) if entry.decision.is_some() => "accepted",
                Some(_) => "pending",
            };
            let decision_key = format!("edit-decision/{}", entry.token);
            if let Some((_, accept, hunk)) = decision {
                if status != "pending" {
                    return Err(bad("File changed or already reviewed. Refresh /diff."));
                }
                let receipt = entry.receipt.as_ref().ok_or_else(|| bad("Missing review receipt"))?;
                if let Some(index) = hunk {
                    let (Some(old), Some(new), Some((_, mode))) = (&was, &now, &state) else {
                        return Err(bad("Not a text edit"));
                    };
                    if accept || old.contains(&0) || new.contains(&0) {
                        return Err(bad("Not a text edit"));
                    }
                    let restored = revert_hunk(old, new, index)?;
                    let saved = serde_json::to_vec(&(ObjectId::of(&restored).to_hex(), mode))?;
                    if !dir
                        .replace_checked(path, Some(new), Some(*mode), Some(&restored), *mode)
                        .map_err(bad)?
                    {
                        return Err(bad("File changed. Refresh /diff."));
                    }
                    self.store.kv_update_session_values(session, &[(&entry.partial_key, &saved)])?;
                    drop(_claim);
                    return self.file_review(session, None);
                }
                if !accept
                    && !dir
                        .replace_checked(
                            path,
                            now.as_deref(),
                            state.as_ref().map(|v| v.1),
                            was.as_deref(),
                            receipt.before.as_ref().map_or(0o600, |v| v.1),
                        )
                        .map_err(bad)?
                {
                    return Err(bad("File changed. Refresh /diff."));
                }
                let choice = if accept { "accepted" } else { "rejected" };
                self.store.kv_update_session_values(session, &[(&decision_key, choice.as_bytes())])?;
                drop(_claim);
                return self.file_review(session, None);
            }
            let change = compare(path, &[], was.as_deref(), now.as_deref(), true);
            if change.change == Change::Unchanged && !matches!(status, "rejected" | "conflict") {
                continue;
            }
            let mut row = serde_json::to_value(change)?;
            row["status"] = json!(status);
            if let Some(text) = row["diff"].as_str() {
                if text.len() > remaining {
                    row["diff"] = Value::Null;
                } else {
                    remaining -= text.len();
                }
            }
            let text_only = [was.as_deref(), now.as_deref()]
                .into_iter()
                .flatten()
                .all(|b| !b.contains(&0) && std::str::from_utf8(b).is_ok());
            if status == "pending" && text_only && row["diff"].is_string() {
                row["token"] = json!(entry.token);
            }
            files.push(row);
        }
        if decision.is_some() {
            return Err(bad("Review expired. Refresh /diff."));
        }
        Ok(json!({"kind":"diff","files":files,"written_by_commands":commands,"watched":watched}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_exactly_one_group_preserving_line_endings() {
        let gap = "unchanged\r\n".repeat(12);
        let before = format!("первый\r\n{gap}last");
        let after = format!("new\r\n{gap}end\n");
        assert_eq!(
            revert_hunk(before.as_bytes(), after.as_bytes(), 0).unwrap(),
            format!("первый\r\n{gap}end\n").as_bytes()
        );
        assert_eq!(
            revert_hunk(before.as_bytes(), after.as_bytes(), 1).unwrap(),
            format!("new\r\n{gap}last").as_bytes()
        );
        assert!(revert_hunk(before.as_bytes(), after.as_bytes(), 2).is_err());
    }
    #[test]
    fn handles_insertions_and_deletions() {
        let gap = "same\n".repeat(15);
        let before = format!("gone\n{gap}");
        let after = format!("{gap}new\n");
        assert_eq!(
            revert_hunk(before.as_bytes(), after.as_bytes(), 0).unwrap(),
            format!("gone\n{gap}new\n").as_bytes()
        );
        assert_eq!(revert_hunk(before.as_bytes(), after.as_bytes(), 1).unwrap(), gap.as_bytes());
    }

    #[test]
    fn only_reverts_contiguous_verified_edits_after_last_decision() {
        let store = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let rook = Rook::from_parts(
            rook_store::Store::open(store.path()).unwrap(),
            Default::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            Default::default(),
            root.clone(),
        );
        let session = rook.start_session("review").unwrap();
        let file = root.join("example.txt");
        let paths = std::slice::from_ref(&file);
        let write = |text: &str, verified: bool| {
            let seq = rook.checkpoint_record(session, "edit", paths, &Default::default()).unwrap();
            let capture = Capture::new(&rook, seq, paths);
            std::fs::write(&file, text).unwrap();
            if verified {
                let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
                capture.finish(&rook, session, Some(json!([[file, digest]])), false).unwrap();
            }
            rook.file_review(session, None).unwrap()["files"][0].clone()
        };
        let accepted = write("base", true);
        let token = accepted["token"].as_str().unwrap();
        rook.file_review(session, Some((token, true, None))).unwrap();
        write("first", true);
        let next = write("second", true);
        assert!(rook.file_review(session, Some((token, false, None))).is_err());
        rook.file_review(session, Some((next["token"].as_str().unwrap(), false, None))).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "base");
        write("third", true);
        std::fs::write(&file, "manual").unwrap();
        let last = write("fourth", true);
        rook.file_review(session, Some((last["token"].as_str().unwrap(), false, None))).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "manual");
        let legacy = write("legacy", false);
        assert_eq!(legacy["status"], "unverified");
        assert!(legacy.get("token").is_none());
        #[cfg(unix)]
        {
            let pending = write("fifth", true);
            let target = root.join("other.txt");
            std::fs::rename(&file, &target).unwrap();
            std::os::unix::fs::symlink(&target, &file).unwrap();
            assert!(
                rook.file_review(session, Some((pending["token"].as_str().unwrap(), false, None))).is_err()
            );
            assert_eq!(std::fs::read_to_string(target).unwrap(), "fifth");
        }
    }
}
