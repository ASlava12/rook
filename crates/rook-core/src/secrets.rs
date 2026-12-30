//! Secrets the agent can use and cannot leak.
//!
//! A secret is named, never valued, in everything the model sees: it asks for
//! `deploy_token` and the value is put in on the way out, inside the tool, into
//! the environment of the process that needs it. So it is not in the transcript,
//! not in the store, not in what compaction summarises, not in what a sub-agent
//! inherits, and not in any request to a provider.
//!
//! What that does not do is stop a model from printing one on purpose: a
//! command that can use a secret can echo it. Nothing here claims otherwise —
//! what stops that is the approval policy and the sandbox. This keeps a secret
//! out of the places it would end up *by accident*, which is where secrets
//! actually end up.
//!
//! Values live in `~/.rook/secrets.toml`, 0600, in the clear — the same
//! property as `~/.ssh/id_rsa` without a passphrase, `~/.aws/credentials` and
//! `.netrc`, and the same as `config.toml` already has, where an MCP server's
//! API key goes. Encrypting it under a passphrase was declined: an agent that
//! cannot run without somebody to type one is not an agent, and encrypting it
//! under a key from the OS keychain defends against an attacker who, having
//! this account, can read the value out of the running process anyway.
//!
//! A value that already lives somewhere else stays there. `env:`, `cmd:` and
//! `keychain:` name where to get it, so a password manager keeps its job and
//! this file holds nothing at all.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::Result;

static STORE_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct StoreWriteLock(std::fs::File);
impl Drop for StoreWriteLock {
    fn drop(&mut self) {
        // Closing just this descriptor is insufficient when a concurrent fork
        // inherited its open file description and has not reached exec yet.
        let _ = self.0.unlock();
    }
}

/// Where a secret's value comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// In the file, because somebody handed it over and had nowhere else to
    /// put it. `rook secrets add` writes these.
    Kept,
    /// A variable of this process's environment.
    Env(String),
    /// The output of a command, run when the value is needed: `op read`,
    /// `pass show`, `vault kv get`. The manager keeps the value; this keeps the
    /// question.
    Command(String),
    /// The OS keychain, by `service/account`.
    ///
    /// Read only. Writing one means passing the value as an argument to
    /// `security` or `secret-tool`, where every process on the machine can read
    /// it out of the process list for as long as the call takes — so it is put
    /// there by the person, with their own tool, and read from here.
    Keychain(String),
}

impl Source {
    /// How it is written in the file, and shown by `secrets ls`. A kept value
    /// is `kept` and never the value itself.
    pub fn as_str(&self) -> String {
        match self {
            Source::Kept => "kept".into(),
            Source::Env(name) => format!("env:{name}"),
            Source::Command(line) => format!("cmd:{line}"),
            Source::Keychain(what) => format!("keychain:{what}"),
        }
    }

    /// `None` for a spelling nothing can act on, which is a thing to say rather
    /// than a thing to guess at.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(name) = text.strip_prefix("env:") {
            return (!name.trim().is_empty()).then(|| Source::Env(name.trim().to_string()));
        }
        if let Some(line) = text.strip_prefix("cmd:") {
            return (!line.trim().is_empty()).then(|| Source::Command(line.trim().to_string()));
        }
        if let Some(what) = text.strip_prefix("keychain:") {
            return (!what.trim().is_empty()).then(|| Source::Keychain(what.trim().to_string()));
        }
        None
    }
}

/// One secret as a reader of the list sees it: what it is called, where it
/// comes from, and whether that answers. Never the value — there is no call
/// anywhere that returns one, which is what makes the rest of this worth doing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Named {
    pub name: String,
    pub source: String,
    /// Whether asking for it right now would produce something. A `cmd:` that
    /// needs an unlocked password manager says `false` until it is unlocked,
    /// which is the answer somebody debugging wants.
    pub resolves: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Entry {
    /// Present for a kept secret and for no other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    /// Present for every other kind: `env:NAME`, `cmd:…`, `keychain:…`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

/// The secrets this machine holds, and the values handed out this turn.
///
/// One object for both because they are one question: what a tool is given is
/// what has to be taken back out of whatever comes back. Handed to the toolbox
/// as `rook_tools::Secrets`, built per turn, and dropped with it — so a value
/// resolved for one turn is not in memory for the next.
pub struct Vault {
    entries: BTreeMap<String, Entry>,
    imported: std::sync::Mutex<BTreeMap<String, Entry>>,
    path: std::path::PathBuf,
    /// What has actually been handed to a tool, for the redaction. A `cmd:`
    /// secret nobody asked for is never resolved: running a password manager
    /// once per tool result to see whether its answer is in there would cost
    /// more than the whole feature.
    handed_out: std::sync::Mutex<Vec<String>>,
}

impl Vault {
    /// A vault holding nothing, for a machine with no secrets and for a loop
    /// whose file would not read: a name asked for then is a name nobody set,
    /// which is the answer that sends somebody to `rook secrets`.
    pub fn empty() -> Self {
        Self {
            entries: BTreeMap::new(),
            imported: Default::default(),
            path: crate::paths::secrets_file(),
            handed_out: Default::default(),
        }
    }

    pub fn load() -> Result<Self> {
        Self::load_from(crate::paths::secrets_file())
    }

    /// A remote reader has no tool execution history. Seed the mask from
    /// passive sources only. A read must never run commands or prompt a keychain.
    pub fn load_for_display() -> Result<Self> {
        let vault = Self::load()?;
        for entry in vault.entries.values() {
            if matches!(vault.source_of(entry), Source::Kept | Source::Env(_))
                && let Some(value) = vault.value_of(entry)
            {
                vault.also_hide(&value);
            }
        }
        Ok(vault)
    }

    pub fn load_from(path: std::path::PathBuf) -> Result<Self> {
        use std::io::Read;
        let entries = match std::fs::File::open(&path) {
            Ok(file) => {
                let mut text = String::new();
                file.take(1024 * 1024 + 1)
                    .read_to_string(&mut text)
                    .map_err(|source| crate::CoreError::Io { path: path.clone(), source })?;
                if text.len() > 1024 * 1024 {
                    return Err(crate::CoreError::Other(
                        "secret store exceeds 1 MiB; use external secret sources".into(),
                    ));
                }
                toml::from_str(&text).map_err(|_| {
                    crate::CoreError::Other(format!(
                        "{} is not valid secrets TOML; edit it privately",
                        path.display()
                    ))
                })?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(source) => return Err(crate::CoreError::Io { path: path.clone(), source }),
        };
        Ok(Self { entries, imported: Default::default(), path, handed_out: Default::default() })
    }

    fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            crate::paths::private_dir(parent)
                .map_err(|source| crate::CoreError::Io { path: parent.to_path_buf(), source })?;
        }
        let text = toml::to_string_pretty(&self.entries)
            .map_err(|e| crate::CoreError::Other(format!("writing secrets: {e}")))?;
        if text.len() > 1024 * 1024 {
            return Err(crate::CoreError::Other(
                "secret store exceeds 1 MiB; use external secret sources".into(),
            ));
        }
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let name = self
            .path
            .file_name()
            .ok_or_else(|| crate::CoreError::Other("secret store needs a file name".into()))?;
        rook_contain::files::write_private(parent, std::path::Path::new(name), text.as_bytes())
            .map_err(|source| crate::CoreError::Io { path: self.path.clone(), source })?;
        Ok(())
    }

    fn change<T>(&mut self, edit: impl FnOnce(&mut BTreeMap<String, Entry>) -> T) -> Result<T> {
        let _writing = STORE_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        crate::paths::private_dir(parent)
            .map_err(|source| crate::CoreError::Io { path: parent.into(), source })?;
        let lock_name = self
            .path
            .file_name()
            .ok_or_else(|| crate::CoreError::Other("secret store needs a file name".into()))?
            .to_string_lossy()
            .to_string()
            + ".lock";
        let lock = rook_contain::files::lock_file(parent, std::path::Path::new(&lock_name))
            .map_err(|source| crate::CoreError::Io { path: self.path.clone(), source })?;
        lock.try_lock().map_err(|_| {
            crate::CoreError::Other("secret store is busy; finish the other private save and retry".into())
        })?;
        let _lock = StoreWriteLock(lock);
        let mut current = Self::load_from(self.path.clone())?;
        let result = edit(&mut current.entries);
        current.save()?;
        self.entries = current.entries;
        self.imported.lock().unwrap_or_else(|e| e.into_inner()).clear();
        Ok(result)
    }

    /// Passive presence check: no password manager or credential helper runs.
    pub(crate) fn contains_name(&self, name: &str) -> bool {
        self.imported.lock().unwrap_or_else(|e| e.into_inner()).contains_key(name)
            || self.entries.contains_key(name)
    }

    /// Import only the secret a private request just saved into this turn's
    /// snapshot. Values are registered for redaction before any tool can run.
    pub(crate) fn import_saved(&self, name: &str) -> Result<bool> {
        let name = usable_name(name)?;
        let mut fresh = Self::load_from(self.path.clone())?;
        let Some(entry) = fresh.entries.remove(&name) else { return Ok(false) };
        if let Some(value) = &entry.value {
            self.also_hide(value);
        }
        let mut imported = self.imported.lock().unwrap_or_else(|e| e.into_inner());
        if imported.len() >= 32 && !imported.contains_key(&name) {
            return Err(crate::CoreError::Other(
                "a turn can import at most 32 privately supplied secrets".into(),
            ));
        }
        imported.insert(name, entry);
        Ok(true)
    }

    fn entry(&self, name: &str) -> Option<Entry> {
        self.imported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name.trim())
            .cloned()
            .or_else(|| self.entries.get(name.trim()).cloned())
    }

    pub(crate) fn file_path(&self) -> &std::path::Path {
        &self.path
    }

    /// Hold a value here, because there was nowhere else to put it.
    pub fn keep(&mut self, name: &str, value: &str) -> Result<()> {
        let name = usable_name(name)?;
        if value.len() > 65536 {
            return Err(crate::CoreError::Other(
                "a secret value exceeds 64 KiB; name an external source instead".into(),
            ));
        }
        let value = cleaned(value);
        if value.is_empty() {
            return Err(crate::CoreError::Other(format!(
                "{name:?} would be empty: what was given is whitespace and invisible characters, \
                 which is what a bad paste looks like"
            )));
        }
        self.change(|entries| {
            entries.insert(name, Entry { value: Some(value), source: None });
        })
    }

    /// A waiting private form cannot replace a secret configured elsewhere.
    pub(crate) fn keep_missing(&mut self, name: &str, value: &str) -> Result<bool> {
        let name = usable_name(name)?;
        if value.len() > 8192 {
            return Err(crate::CoreError::Other("private secret input exceeds 8192 bytes".into()));
        }
        let value = cleaned(value);
        if value.is_empty() {
            return Err(crate::CoreError::Other("nothing was supplied privately".into()));
        }
        self.change(|entries| match entries.entry(name) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(Entry { value: Some(value), source: None });
                true
            }
            std::collections::btree_map::Entry::Occupied(_) => false,
        })
    }

    /// Name where a value lives without holding it.
    pub fn refer(&mut self, name: &str, source: &Source) -> Result<()> {
        let name = usable_name(name)?;
        self.change(|entries| {
            entries.insert(name, Entry { value: None, source: Some(source.as_str()) });
        })
    }

    pub fn forget(&mut self, name: &str) -> Result<bool> {
        self.change(|entries| entries.remove(name.trim()).is_some())
    }

    /// Every secret, with its source and whether it answers right now.
    ///
    /// Resolving each one to answer `resolves` is the cost of a listing, and it
    /// is what makes the listing worth reading: a `cmd:` against a locked
    /// manager and a name nobody set are two different problems that look the
    /// same in a list of names.
    pub fn named(&self) -> Vec<Named> {
        let mut entries = self.entries.clone();
        entries.extend(self.imported.lock().unwrap_or_else(|e| e.into_inner()).clone());
        entries
            .iter()
            .map(|(name, entry)| Named {
                name: name.clone(),
                source: self.source_of(entry).as_str(),
                resolves: self.value_of(entry).is_some(),
            })
            .collect()
    }

    fn source_of(&self, entry: &Entry) -> Source {
        entry.source.as_deref().and_then(Source::parse).unwrap_or(Source::Kept)
    }

    fn value_of(&self, entry: &Entry) -> Option<String> {
        let raw = match self.source_of(entry) {
            Source::Kept => entry.value.clone(),
            Source::Env(name) => std::env::var(name).ok(),
            Source::Command(line) => from_command(&line),
            Source::Keychain(what) => from_keychain(&what),
        };
        // Every source, not only the one typed here: a variable exported by a
        // script keeps its trailing newline, and a manager that prints a banner
        // prints it in whatever encoding it likes.
        raw.map(|value| cleaned(&value)).filter(|value| !value.is_empty())
    }

    /// Passive identity of a credential definition. External helpers are never
    /// run for an offline cache lookup; the live credential is checked separately.
    pub(crate) fn cache_scope(&self, name: &str) -> String {
        use sha2::{Digest, Sha256};
        let Some(entry) = self.entry(name) else { return String::new() };
        struct Hash(Sha256);
        impl std::io::Write for Hash {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.update(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut hash = Hash(Sha256::new());
        if serde_json::to_writer(&mut hash, &entry).is_err() {
            return String::new();
        }
        // Passive environment rotations are observable without executing a
        // command/keychain helper. Helper definitions remain the offline scope.
        if let Some(variable) = entry.source.as_deref().and_then(|s| s.trim().strip_prefix("env:")) {
            hash.0.update(std::env::var(variable.trim()).unwrap_or_default().as_bytes());
        }
        hex::encode(hash.0.finalize())
    }

    /// The value, and remembered as handed out so it can be taken back out of
    /// what comes back.
    pub fn value(&self, name: &str) -> Option<String> {
        let value = self.value_of(&self.entry(name)?)?;
        let mut handed = self.handed_out.lock().unwrap_or_else(|e| e.into_inner());
        if !handed.contains(&value) {
            handed.push(value.clone());
        }
        Some(value)
    }

    /// Remember a value that came from somewhere else, so the redaction covers
    /// it too.
    ///
    /// A model endpoint's key is the case this exists for. It is written in
    /// `config.toml` or read from a variable, so it never passes through
    /// [`Self::value`] and the vault would not know it — and a turn that runs
    /// `cat ~/.rook/config.toml`, or prints its own environment, puts it in the
    /// transcript. One rule for every credential, reached from the one other
    /// place a credential now comes from.
    pub fn also_hide(&self, value: &str) {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        let mut handed = self.handed_out.lock().unwrap_or_else(|e| e.into_inner());
        if !handed.iter().any(|held| held == value) {
            handed.push(value.to_string());
        }
    }

    /// Whatever a tool answered, with every value this vault has handed out
    /// taken back out of it.
    ///
    /// The one place it happens, so a command's output, a page, a file and an
    /// MCP server's answer are all covered by one rule rather than four. It is
    /// not airtight and does not pretend to be: a value split across a line, or
    /// base64'd, or printed a character at a time goes through. What it stops is
    /// the ordinary way a secret ends up in a transcript — `echo $TOKEN`, a
    /// curl trace, a config file printed by `cat`.
    // Review anchors must survive redaction of multiline credential values.
    pub(crate) fn redact_source(&self, text: &str) -> String {
        let handed = self.handed_out.lock().unwrap_or_else(|error| error.into_inner());
        let mut output = text.to_owned();
        for value in handed.iter().filter(|value| value.len() >= 6) {
            let replacement =
                format!("${{secret}}{}", "\n".repeat(value.bytes().filter(|byte| *byte == b'\n').count()));
            output = output.replace(value.as_str(), &replacement);
        }
        output
    }

    pub fn redact(&self, text: &str) -> String {
        let handed = self.handed_out.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = text.to_string();
        for pattern in redaction_patterns(&handed, text.len()) {
            if out.contains(pattern.as_ref()) {
                out = out.replace(pattern.as_ref(), "${secret}");
            }
        }
        out
    }

    /// The same known-value masking, with a ceiling on every intermediate
    /// copy. A recording which cannot fit stays omitted, never unmasked.
    pub(crate) fn redact_bounded(&self, text: &str, limit: usize) -> Option<String> {
        if text.len() > limit {
            return None;
        }
        let handed = self.handed_out.lock().unwrap_or_else(|e| e.into_inner());
        let mut output = text.to_owned();
        for pattern in redaction_patterns(&handed, text.len()) {
            if !output.contains(pattern.as_ref()) {
                continue;
            }
            let mut masked = String::new();
            let mut offset = 0;
            for (start, _) in output.match_indices(pattern.as_ref()) {
                let slice = &output[offset..start];
                if slice.len().saturating_add(9) > limit.saturating_sub(masked.len()) {
                    return None;
                }
                masked.push_str(slice);
                masked.push_str("${secret}");
                offset = start + pattern.len();
            }
            let tail = &output[offset..];
            if tail.len() > limit.saturating_sub(masked.len()) {
                return None;
            }
            masked.push_str(tail);
            output = masked;
        }
        Some(output)
    }
}

/// Known values can reach saved text through JSON arguments or debug-quoted
/// diagnostics. Match those exact standard representations too, longest first
/// so a registered prefix cannot leave the remainder of a longer value behind.
fn redaction_patterns(values: &[String], limit: usize) -> Vec<std::borrow::Cow<'_, str>> {
    let mut patterns = Vec::new();
    // Preserve the existing minimum: tiny values would mask ordinary prose.
    for value in values.iter().filter(|value| (6..=limit).contains(&value.len())) {
        patterns.push(std::borrow::Cow::Borrowed(value.as_str()));
        let mut json = QuotedBody::new(limit);
        if serde_json::to_writer(&mut json, value).is_ok()
            && let Some(encoded) = json.finish()
            && encoded != *value
        {
            patterns.push(std::borrow::Cow::Owned(encoded));
        }
        let mut debug = QuotedBody::new(limit);
        if std::fmt::write(&mut debug, format_args!("{value:?}")).is_ok()
            && let Some(encoded) = debug.finish()
            && encoded != *value
        {
            patterns.push(std::borrow::Cow::Owned(encoded));
        }
    }
    patterns.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    patterns.dedup();
    patterns
}

/// Capture the inside of a standard quoted string without ever constructing
/// an escaped copy larger than the text being scrubbed. One pending byte keeps
/// the closing quote out of the body. A longer pattern cannot match that text.
struct QuotedBody {
    body: Vec<u8>,
    limit: usize,
    started: bool,
    pending: Option<u8>,
}
impl QuotedBody {
    fn new(limit: usize) -> Self {
        Self { body: Vec::new(), limit, started: false, pending: None }
    }
    fn finish(self) -> Option<String> {
        (self.started && self.pending == Some(b'"')).then(|| String::from_utf8(self.body).ok()).flatten()
    }
}
impl std::io::Write for QuotedBody {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        for &byte in bytes {
            if !self.started {
                if byte != b'"' {
                    return Err(std::io::Error::other("expected a quoted string"));
                }
                self.started = true;
            } else if let Some(previous) = self.pending.replace(byte) {
                if self.body.len() == self.limit {
                    return Err(std::io::Error::other("escaped pattern exceeds input length"));
                }
                self.body.push(previous);
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl std::fmt::Write for QuotedBody {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        std::io::Write::write_all(self, text.as_bytes()).map_err(|_| std::fmt::Error)
    }
}

/// Run a command for its output, trimmed. Nothing is logged, and the value goes
/// nowhere but back to the caller.
fn from_command(line: &str) -> Option<String> {
    #[cfg(windows)]
    let out =
        rook_contain::quietly(&mut std::process::Command::new("cmd")).args(["/C", line]).output().ok()?;
    #[cfg(not(windows))]
    let out = std::process::Command::new("/bin/sh").arg("-c").arg(line).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let value = String::from_utf8(out.stdout).ok()?.trim_end_matches(['\n', '\r']).to_string();
    (!value.is_empty()).then_some(value)
}

/// Read one out of the OS keychain, by `service/account`.
///
/// Reading only, and by name: the name is what lands in the process list, which
/// is where writing one would have put the value.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn from_keychain(what: &str) -> Option<String> {
    let (service, account) = what.split_once('/')?;
    #[cfg(target_os = "macos")]
    let out = std::process::Command::new("security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .output()
        .ok()?;
    #[cfg(target_os = "linux")]
    let out = std::process::Command::new("secret-tool")
        .args(["lookup", "service", service, "account", account])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let value = String::from_utf8(out.stdout).ok()?.trim_end_matches(['\n', '\r']).to_string();
    (!value.is_empty()).then_some(value)
}

/// Nothing to read here yet.
///
/// Windows has a Credential Manager and FreeBSD has nothing of the kind, and
/// neither is reached by a command this would recognise. `cmd:` covers both
/// without this knowing anything: `cmd:powershell -c "…"` is a source like any
/// other. A separate function rather than a branch inside one, because a branch
/// that ends in `return` leaves the binding above it unused, and an unused
/// binding is an error under `-D warnings` on exactly the platform nothing here
/// compiles for locally.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn from_keychain(_what: &str) -> Option<String> {
    None
}

/// A value without what a paste puts around it.
///
/// Ported from cline: a key pasted with a byte-order mark or a zero-width space
/// is stored corrupted and then answers 401 indistinguishably from a wrong one
/// — and here nothing prints a value, so the one way to see the difference is
/// gone. Control and format characters are never part of a credential, and
/// neither is the whitespace around one.
fn cleaned(value: &str) -> String {
    value
        .chars()
        .filter(|c| {
            !c.is_control()
                // Cf, which `is_control` does not cover: the byte-order mark, the
                // zero-width spaces and joiners, the bidirectional marks, and the
                // soft hyphen a word processor leaves behind.
                && !matches!(c, '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}')
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// A name a tool argument can carry and a shell can hold in a variable.
pub(crate) fn usable_name(name: &str) -> Result<String> {
    let name = name.trim();
    let usable = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && name.starts_with(|c: char| c.is_ascii_alphabetic());
    match usable {
        true => Ok(name.to_string()),
        false => Err(crate::CoreError::Other(format!(
            "{name:?} is not a usable secret name: letters, digits, `_` and `-`, starting with a \
             letter — it becomes an environment variable"
        ))),
    }
}

impl rook_tools::Secrets for Vault {
    fn redactions(&self) -> Vec<String> {
        self.handed_out.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn value(&self, name: &str) -> Option<String> {
        Vault::value(self, name)
    }
}

#[cfg(test)]
mod quoted_redaction_tests {
    use super::Vault;

    #[test]
    fn known_values_are_masked_in_raw_json_and_debug_forms() {
        for value in [
            r#"owned-"quoted"\credential"#,
            "owned-new\nline\r\tcredential",
            "owned-control-\u{1}-credential",
            "owned-Русский-界-credential",
        ] {
            let vault = Vault::empty();
            vault.also_hide(value);
            let text = format!("raw={value};json={};debug={value:?}", serde_json::to_string(value).unwrap());
            let expected = "raw=${secret};json=\"${secret}\";debug=\"${secret}\"";
            assert_eq!(vault.redact(&text), expected);
            assert_eq!(vault.redact_bounded(&text, text.len().max(expected.len())), Some(expected.into()));
        }
    }

    #[test]
    fn overlapping_values_are_masked_completely_in_both_registration_orders() {
        let prefix = "owned-prefix";
        let complete = r#"owned-prefix"quoted"\suffix"#;
        for values in [[prefix, complete], [complete, prefix]] {
            let vault = Vault::empty();
            for value in values {
                vault.also_hide(value);
            }
            let text = format!("{complete} {} {complete:?}", serde_json::to_string(complete).unwrap());
            let expected = "${secret} \"${secret}\" \"${secret}\"";
            assert_eq!(vault.redact(&text), expected);
            assert_eq!(vault.redact_bounded(&text, text.len()), Some(expected.into()));
        }
    }

    #[test]
    fn escaped_pattern_at_the_exact_input_limit_is_masked_and_expansion_stays_bounded() {
        let vault = Vault::empty();
        let value = r#"owned-"quoted"\credential"#;
        vault.also_hide(value);
        let quoted = serde_json::to_string(value).unwrap();
        let inside = &quoted[1..quoted.len() - 1];
        assert_eq!(vault.redact_bounded(inside, inside.len()), Some("${secret}".into()));
        assert_eq!(vault.redact_bounded(inside, inside.len() - 1), None);
        let short = Vault::empty();
        short.also_hide("abcdef");
        assert_eq!(short.redact_bounded("abcdef", 8), None);
        assert_eq!(short.redact_bounded("abcdef", 9), Some("${secret}".into()));
        let irrelevant = Vault::empty();
        irrelevant.also_hide("a\n\n\n\nb");
        assert_eq!(irrelevant.redact_bounded("unrelated", 9), Some("unrelated".into()));
    }
}

#[cfg(test)]
mod poisoning_tests {
    use super::*;

    #[test]
    fn a_poisoned_registry_still_hides_old_and_new_credentials() {
        let mut vault = Vault::empty();
        vault.also_hide("previous-private-value");
        vault.entries.insert("new".into(), Entry { value: Some("new-private-value".into()), source: None });
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = vault.handed_out.lock().unwrap();
            panic!("simulate an interrupted credential registration");
        }));
        assert!(poisoned.is_err());
        assert!(vault.handed_out.is_poisoned());
        assert_eq!(vault.value("new").as_deref(), Some("new-private-value"));
        vault.also_hide("endpoint-private-value");
        assert_eq!(
            vault.redact("previous-private-value new-private-value endpoint-private-value"),
            "${secret} ${secret} ${secret}"
        );
    }
}

#[cfg(all(test, unix))]
mod lock_tests {
    use super::StoreWriteLock;

    #[test]
    fn completed_write_releases_its_lock_even_with_an_inherited_descriptor() {
        let root = tempfile::tempdir().unwrap();
        let file = rook_contain::files::lock_file(root.path(), std::path::Path::new("secrets.lock")).unwrap();
        file.try_lock().unwrap();
        // dup and fork share the open file description; keeping a duplicate
        // reproduces the fork/exec window without forking a multithreaded test.
        let inherited = file.try_clone().unwrap();
        let held = StoreWriteLock(file);
        let contender =
            rook_contain::files::lock_file(root.path(), std::path::Path::new("secrets.lock")).unwrap();
        assert!(contender.try_lock().is_err());
        drop(held);
        contender.try_lock().unwrap();
        drop(inherited);
    }
}
