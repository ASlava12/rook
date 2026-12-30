//! One immutable set of reviewed paths for all children of a delegation batch.
use crate::{CoreError, Result, Rook, worktree_recovery, worktrees};
use rook_contain::files::{RecoveryFiles, file_mode};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub session: String,
    pub paths: Vec<String>,
}

struct File {
    path: String,
    bytes: Option<Vec<u8>>,
    mode: u32,
}

pub(crate) struct Snapshot {
    source: String,
    base: String,
    files: Vec<File>,
    digest: String,
}

fn error(message: impl ToString) -> CoreError {
    CoreError::Other(message.to_string())
}

fn directory(path: &Path) -> Result<RecoveryFiles> {
    let parent = path.parent().and_then(Path::parent).ok_or_else(|| error("invalid worktree directory"))?;
    RecoveryFiles::open(parent, path.strip_prefix(parent).map_err(error)?, false).map_err(error)
}

fn read(files: &RecoveryFiles, path: &str, left: &mut usize, max: usize) -> Result<File> {
    let p = Path::new(path);
    if !files.exists(p).map_err(error)? {
        return Ok(File { path: path.to_owned(), bytes: None, mode: 0 });
    }
    let bytes = files.read(p, max.min(*left)).map_err(error)?;
    *left -= bytes.len();
    let mode = file_mode(&files.metadata(p).map_err(error)?);
    Ok(File { path: path.to_owned(), bytes: Some(bytes), mode })
}

impl Request {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.paths.is_empty()
            || self.paths.len() > 64
            || self.paths.iter().map(|p| p.len()).sum::<usize>() > 8192
        {
            return Err(error("handoff requires 1..64 exact file names within 8192 bytes"));
        }
        let mut seen = BTreeSet::new();
        for path in &self.paths {
            worktree_recovery::validate_path(path)?;
            if path.contains(['\\', ':'])
                || path.chars().any(char::is_control)
                || path
                    .split('/')
                    .any(|p| p.eq_ignore_ascii_case(".rook") || p.eq_ignore_ascii_case(".gitmodules"))
                || !seen.insert(path.to_lowercase())
            {
                return Err(error("invalid or duplicate handoff path"));
            }
        }
        Ok(())
    }

    pub(crate) async fn capture(&self, rook: &Rook, parent: u128) -> Result<Snapshot> {
        self.validate()?;
        let (id, tree) = worktrees::owned(rook, parent, &json!({"session":self.session}))?;
        let _lease = worktrees::Lease::acquire(&tree.path, true)?;
        let report = worktree_recovery::prepare(rook, parent, id)?.inspect().await?;
        if !tree.finished
            || report.state != "present"
            || report.skipped_sparse != 0
            || report.skipped_submodules != 0
        {
            return Err(error(
                "handoff requires a finished registered checkout without sparse entries or submodules",
            ));
        }
        let base = worktrees::git(&tree.repository, &["rev-parse", "HEAD"]).await?;
        if base.trim() != tree.base {
            return Err(error("parent HEAD changed since the source worktree was created"));
        }
        let cfg = &rook.config.agent;
        let mut changed = BTreeSet::new();
        for args in [
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "-z",
                &tree.base,
                "--",
            ][..],
            &["ls-files", "--others", "--exclude-standard", "-z"][..],
        ] {
            let names =
                worktrees::git_bytes(&tree.path, args, cfg.worktree_recovery_max_metadata_bytes).await?;
            changed.extend(names.split(|&b| b == 0).filter(|p| !p.is_empty()).map(<[u8]>::to_vec));
        }
        let dir = directory(&report.path)?;
        let mut left = cfg.worktree_recovery_max_bytes.min(16 * 1024 * 1024);
        let mut files = Vec::new();
        let mut hash = Sha256::new();
        hash.update(tree.base.as_bytes());
        for path in &self.paths {
            if !changed.contains(path.as_bytes()) {
                return Err(error(format!("handoff needs an exact changed or non-ignored new file: {path}")));
            }
            let file = read(&dir, path, &mut left, cfg.worktree_recovery_max_file_bytes)?;
            hash.update((path.len() as u64).to_le_bytes());
            hash.update(path.as_bytes());
            hash.update(file.mode.to_le_bytes());
            if let Some(data) = &file.bytes {
                hash.update((data.len() as u64).to_le_bytes());
                hash.update(data);
            } else {
                hash.update(u64::MAX.to_le_bytes());
            }
            files.push(file);
        }
        Ok(Snapshot {
            source: self.session.clone(),
            base: tree.base,
            files,
            digest: hex::encode(hash.finalize()),
        })
    }
}

impl Snapshot {
    pub(crate) fn receipt(&self) -> Value {
        json!({"source":self.source,"base":self.base,"sha256":self.digest,"files":self.files.iter().map(|f|json!({"path":f.path,"bytes":f.bytes.as_ref().map(Vec::len)})).collect::<Vec<_>>()})
    }

    pub(crate) async fn install(
        &self,
        rook: &Rook,
        parent: u128,
        child: u128,
        tree: &worktrees::Worktree,
    ) -> Result<()> {
        let _lease = worktrees::Lease::acquire(&tree.path, true)?;
        let report = worktree_recovery::prepare(rook, parent, child)?.inspect().await?;
        if tree.finished
            || tree.base != self.base
            || report.head != self.base
            || report.state != "present"
            || report.skipped_sparse != 0
            || report.skipped_submodules != 0
            || !worktrees::git(&tree.path, &["status", "--porcelain", "--untracked-files=normal"])
                .await?
                .is_empty()
        {
            return Err(error("handoff destination is not a clean new worktree at the source base"));
        }
        let dir = directory(&report.path)?;
        let cfg = &rook.config.agent;
        let mut left = cfg.worktree_recovery_max_bytes;
        let originals = self
            .files
            .iter()
            .map(|f| read(&dir, &f.path, &mut left, cfg.worktree_recovery_max_file_bytes))
            .collect::<Result<Vec<_>>>()?;
        for (f, old) in self.files.iter().zip(originals) {
            if !dir
                .replace_checked(
                    Path::new(&f.path),
                    old.bytes.as_deref(),
                    old.bytes.as_ref().map(|_| old.mode),
                    f.bytes.as_deref(),
                    f.mode,
                )
                .map_err(error)?
            {
                return Err(error("handoff destination changed during installation"));
            }
        }
        rook.log(child, rook_store::EventKind::Note, "worktree handoff", &self.receipt().to_string())?;
        Ok(())
    }
}
