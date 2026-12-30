//! Explicit opt-in. The phone never provides a path or a filename.
use super::{ChatGrant, Digest, STANDARD, Sha256, is_hex};
use base64::Engine as _;
use rook_contain::files::{RecoveryFiles, file_mode};
use serde_json::{Value, json};
use std::io::Result;
use std::path::Path;
macro_rules! ensure {
    ($condition:expr) => {
        if !$condition {
            return Err(super::invalid("invalid file transfer"));
        }
    };
}

const MAX: usize = 8 * 1024 * 1024;
const CHUNK: usize = 4608;
const PAGE: usize = CHUNK * 24;
const SLOTS: usize = 8;

impl ChatGrant {
    pub fn receive_file(
        &self,
        config: &crate::Config,
        workspace: &Path,
        hash: &str,
        size: usize,
        offset: usize,
        data: &str,
    ) -> Result<Value> {
        ensure!(
            is_hex(hash, 64) && (1..=MAX).contains(&size) && offset <= size && data.len() <= CHUNK * 4 / 3
        );
        let chunk = STANDARD.decode(data).map_err(|_| super::invalid("invalid chunk"))?;
        ensure!(chunk.len() <= CHUNK && offset + chunk.len() <= size);
        let _authorized = self.admit(config, workspace)?;
        let home = std::fs::canonicalize(crate::paths::home())?;
        let root = Path::new("phone-inbox");
        let path = home.join(root);
        ensure!(!path.starts_with(workspace) && !workspace.starts_with(&path));
        let inbox = RecoveryFiles::open(&home, root, true)?;
        let slot = format!("{}-{hash}-{size}", self.id());
        if !inbox.exists(Path::new(&slot))? && inbox.entries(Path::new("."), SLOTS + 1)?.len() >= SLOTS {
            return Ok(json!({"error":"inbox_full"}));
        }
        if chunk.is_empty() && !inbox.exists(Path::new(&slot))? {
            return Ok(json!({"offset":0,"complete":false}));
        }
        let files = RecoveryFiles::open(&home, &root.join(&slot), true)?;
        let done = Path::new("received.bin");
        let receipt = || json!({"offset":size,"sha256":hash,"complete":true,"folder":slot});
        if files.exists(done)? {
            let bytes = files.read(done, MAX)?;
            ensure!(bytes.len() == size && hex::encode(Sha256::digest(&bytes)) == hash);
            return Ok(receipt());
        }
        let page = |i: usize| std::path::PathBuf::from(format!("{i:03}.part"));
        let pages = size.div_ceil(PAGE);
        // A crash between staging and rename may leave a temporary sibling.
        // Never count that file as committed data. We hold the registration
        // lock, so a legitimate writer cannot still be preparing this page.
        let mut count = 0;
        for (name, regular, _) in files.entries(Path::new("."), pages + 8)? {
            ensure!(regular);
            let name = Path::new(&name);
            if rook_contain::files::is_write_temporary(name) {
                let staged = files.read(name, MAX)?;
                let mode = file_mode(&files.metadata(name)?);
                ensure!(files.replace_checked(name, Some(&staged), Some(mode), None, 0o600)?);
            } else {
                ensure!(name.extension().is_some_and(|ext| ext == "part"));
                count += 1;
            }
        }
        ensure!(count <= pages);
        let mut next = if count == 0 {
            0
        } else {
            let n = files.metadata(&page(count - 1))?.len() as usize;
            ensure!((1..=PAGE).contains(&n));
            (count - 1) * PAGE + n
        };
        ensure!(next <= size);
        if !chunk.is_empty() && next == offset {
            let name = page(next / PAGE);
            let pos = next % PAGE;
            ensure!(pos + chunk.len() <= PAGE);
            if pos == 0 {
                ensure!(!files.exists(&name)?);
                files.stage_private(&name, &chunk)?;
            } else {
                let prior = files.read(&name, PAGE)?;
                ensure!(prior.len() == pos);
                let mut merged = prior.clone();
                merged.extend_from_slice(&chunk);
                let mode = file_mode(&files.metadata(&name)?);
                ensure!(files.replace_checked(&name, Some(&prior), Some(mode), Some(&merged), 0o600)?);
            }
            next += chunk.len();
        }
        if next < size {
            return Ok(json!({"offset":next,"complete":false}));
        }
        let mut bytes = Vec::with_capacity(size);
        for i in 0..pages {
            let part = files.read(&page(i), PAGE)?;
            ensure!(part.len() == PAGE.min(size - i * PAGE));
            bytes.extend_from_slice(&part);
        }
        let matches = hex::encode(Sha256::digest(&bytes)) == hash;
        if matches {
            ensure!(files.write_new(done, &bytes)?);
        }
        for (i, part) in bytes.chunks(PAGE).enumerate().rev() {
            ensure!(files.replace_checked(
                &page(i),
                Some(part),
                Some(file_mode(&files.metadata(&page(i))?)),
                None,
                0o600
            )?);
        }
        // Windows holds the directory open until its retained handle is dropped.
        drop(files);
        if !matches {
            inbox.remove_directory(Path::new(&slot))?;
        }
        drop(_authorized);
        self.record(super::audit::Action::FileReceived, matches);
        if !matches {
            return Ok(json!({"error":"checksum"}));
        }
        Ok(receipt())
    }
}
