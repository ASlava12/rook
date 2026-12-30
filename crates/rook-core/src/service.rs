//! The façade both the CLI and the daemon drive. Everything a user can inspect
//! or change goes through here, so the three front ends cannot drift apart.

pub mod sleep;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use rook_skills::{Environment, SkillCard, SkillIndex, SkillSource};

use crate::plugins::Plugin;
use rook_store::{
    Event, EventKind, GcOptions, GcReport, ObjectId, PruneReport, SessionMeta, Store, StoreStats,
};

use crate::McpSession;
use crate::config::Config;
use crate::error::{CoreError, Result};
use crate::fileset::{self, CaptureLimits, Change, FileSet};
use crate::memory::{self, Fact, MemoryBook};
use crate::paths;

pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const MEMORY_HEAD: &str = "memory/head";
/// Key prefixes for the two positions a session carries besides its events.
const COMPACTED: &str = "compacted";
const FORK_AT: &str = "fork-at";
const OFFERED_SERVER: &str = "offered-server";
const OFFERED_UPDATE: &str = "offered-update";
const MEMORY_LOG: &str = "memory/h/";

pub struct Rook {
    /// Shared, because one process may hold several of these. The store is one
    /// per `ROOK_HOME` and takes a single writer; a workspace is one per
    /// project. Binding the two together is what made a second project a second
    /// process, and a second process the one that could not open the store.
    pub store: Arc<Store>,
    pub(crate) extension_changed: Arc<tokio::sync::watch::Sender<u64>>,
    pub config: Config,
    /// Detected on first use, not on open. Probing sixteen toolchains costs
    /// about a third of a second warm and over a second cold — more than the
    /// whole of `session ls`, which never asks what version of Java is here.
    env: OnceLock<Environment>,
    /// Behind a lock so a skill written mid-run is found by the next turn
    /// without restarting: the front ends hold `Rook` shared and cannot take it
    /// mutably.
    skills: std::sync::RwLock<SkillIndex>,
    pub workspace: PathBuf,
    /// Bounded observations keyed by actual endpoint/model/credential identity,
    /// shared across turns without leaking a large window to another model.
    window_learned: std::sync::Mutex<std::collections::VecDeque<([u8; 32], usize)>>,
    pub(crate) browser: Arc<crate::browser::Pool>,
    pub(crate) project_graph: Arc<rook_tools::project_graph::Cache>,
    pub(crate) remote_agents: Arc<crate::remote_agents::Pool>,
    pub(crate) execution_environments: Arc<rook_tools::environments::Pool>,
    /// Skills and plugins that failed to load, kept so the UIs can show them
    /// instead of silently presenting a shorter catalog.
    pub skill_errors: Vec<String>,
    pub plugins: Vec<Plugin>,
    /// Paths a running turn is part-way through writing, and whose turn.
    ///
    /// Several conversations can share one project now, and nothing else stops
    /// two of them writing the same file at the same moment. `edit_file` refuses
    /// on its own — it replaces exact text, and text another turn has changed is
    /// not there to replace — but `write_file` overwrites whole, so the loser of
    /// that race silently loses its work.
    writing: std::sync::Mutex<BTreeMap<PathBuf, Claim>>,
    /// Where the whole of a runaway command's output is kept.
    ///
    /// A field rather than [`paths::output_dir`] because `from_parts` exists so
    /// a caller can point at a scratch store without touching process-wide
    /// state, and `maintenance` *deletes* from this directory: reading it from
    /// the environment would let a test with no `ROOK_HOME` sweep the files of
    /// whoever ran it.
    pub output_dir: PathBuf,
    /// Who last read or wrote each file.
    ///
    /// The claim above stops two turns writing at the same instant. It says
    /// nothing about the slower race: one turn reads a file, another rewrites
    /// it, and the first writes back what it read. This is what tells them
    /// apart — an overwrite by somebody who is not the last to have looked is a
    /// turn writing over something it never saw.
    touched: std::sync::Mutex<BTreeMap<PathBuf, Held>>,
}

/// Immutable inputs for rooted discovery, movable off an engine lock.
pub struct WorkspaceSeed {
    remote_agents: Arc<crate::remote_agents::Pool>,
    store: Arc<Store>,
    extension_changed: Arc<tokio::sync::watch::Sender<u64>>,
    config: Config,
    env: Option<Environment>,
    output_dir: PathBuf,
    execution_environments: Arc<rook_tools::environments::Pool>,
}

impl WorkspaceSeed {
    /// Discovery may block on disk; frontends run this on their blocking worker.
    pub fn build(self, workspace: PathBuf) -> Rook {
        let (plugins, plugin_errors) = crate::plugins::discover(&workspace);
        let (skills, mut skill_errors) = Rook::discover_skills(&workspace, &plugins);
        skill_errors.extend(plugin_errors);
        Rook {
            store: self.store,
            extension_changed: self.extension_changed,
            config: self.config,
            env: self.env.map(OnceLock::from).unwrap_or_default(),
            skills: skills.into(),
            workspace,
            window_learned: Default::default(),
            browser: Default::default(),
            project_graph: Default::default(),
            execution_environments: self.execution_environments,
            remote_agents: self.remote_agents,
            skill_errors,
            plugins,
            output_dir: self.output_dir,
            writing: Default::default(),
            touched: Default::default(),
        }
    }
}

/// Who is writing a path, and since when.
#[derive(Clone, Copy, Debug)]
pub struct Held {
    pub session: u128,
    pub since: i64,
}

#[derive(Clone, Copy)]
struct Claim {
    held: Held,
    token: u64,
    leases: usize,
}

/// How long a claim is believed.
///
/// The guard releases on drop, which covers a call that returns, one that
/// panics while unwinding, and a turn whose task is aborted. What it does not
/// cover is a call that never returns at all — `run_command` takes its timeout
/// from the model, so "for as long as the call takes" is not by itself a bound.
/// Past this the holder is treated as gone, because a file no one can ever write
/// again is worse than two turns racing for it.
const HELD_FOR_AT_MOST: i64 = 3_600;

/// A turn's hold on the paths it is about to write, released when dropped.
pub struct Writing<'a> {
    rook: &'a Rook,
    paths: Vec<(PathBuf, u64)>,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        let mut held = self.rook.writing.lock().unwrap_or_else(|e| e.into_inner());
        for (path, token) in &self.paths {
            if let Some(claim) = held.get_mut(path)
                && claim.token == *token
            {
                claim.leases -= 1;
                if claim.leases == 0 {
                    held.remove(path);
                }
            }
        }
    }
}

impl Rook {
    /// Share the project index with the local desktop without holding an engine lock during I/O.
    pub fn graph_cache(&self) -> Arc<rook_tools::project_graph::Cache> {
        self.project_graph.clone()
    }

    /// Inspect recorded physical model calls within one frozen event range.
    pub fn model_calls(
        &self,
        session: u128,
        request: &crate::model_calls::ReadRequest,
    ) -> Result<crate::model_calls::Artifact> {
        crate::model_calls::read(self, session, request)
    }
    /// Combine the route's known limits with its learned window before using
    /// an assumption. Learning is scoped to the connection identity.
    pub fn window_to_budget(&self, provider: &dyn rook_llm::Provider) -> usize {
        self.learned_window(provider).unwrap_or_else(|| provider.context_window())
    }

    pub(crate) async fn live_window_to_budget(
        &self,
        provider: &dyn rook_llm::Provider,
        fallback: usize,
    ) -> usize {
        let observed = provider
            .discover_context_window(self.config.model_catalog.limits)
            .await
            .ok()
            .flatten()
            .filter(|window| *window > 0)
            .unwrap_or(fallback);
        provider
            .known_context_window()
            .into_iter()
            .chain(self.learned_window(provider))
            .filter(|window| *window > 0)
            .fold(observed, usize::min)
    }

    pub(crate) fn learned_window(&self, provider: &dyn rook_llm::Provider) -> Option<usize> {
        if self.config.agent.context_window.is_some() || provider.context_is_explicit() {
            return None;
        }
        let key = provider.context_key()?;
        let known = provider.known_context_window();
        let mut windows = self.window_learned.lock().unwrap_or_else(|e| e.into_inner());
        let limit = self.config.model_catalog.learned_window_entries.clamp(1, 128);
        while windows.len() > limit {
            windows.pop_front();
        }
        let position = windows.iter().position(|(held, _)| *held == key)?;
        let (_, learned) = windows.remove(position)?;
        // A live allocation can grow again. Keep the learned value at its
        // original size and apply the current limit when calculating a budget.
        windows.push_back((key, learned));
        Some(known.map_or(learned, |window| window.min(learned)))
    }

    /// Retain the smaller observation when a catalog response races a refusal
    /// in another turn. Return the effective value so the discovering turn
    /// cannot re-enlarge the window after that refusal either.
    pub fn learn_window(&self, provider: &dyn rook_llm::Provider, window: usize) -> usize {
        if window == 0 || self.config.agent.context_window.is_some() || provider.context_is_explicit() {
            return window;
        }
        let Some(key) = provider.context_key() else { return window };
        let limit = self.config.model_catalog.learned_window_entries.clamp(1, 128);
        let mut windows = self.window_learned.lock().unwrap_or_else(|e| e.into_inner());
        let previous =
            windows.iter().position(|(held, _)| *held == key).and_then(|position| windows.remove(position));
        let window = previous.map_or(window, |(_, previous)| window.min(previous));
        while windows.len() >= limit {
            windows.pop_front();
        }
        windows.push_back((key, window));
        window
    }

    /// The environment skills are resolved against.
    pub fn env(&self) -> &Environment {
        self.env.get_or_init(|| Environment::detect(AGENT_VERSION))
    }

    /// Whether the machine has been probed yet. A test seam: detection spawns
    /// sixteen processes, and the only way to ask "did this path pay for it"
    /// from outside this crate is to time it — which is a number, not a claim,
    /// and this repository has three CI failures that were exactly that.
    #[doc(hidden)]
    pub fn machine_probed(&self) -> bool {
        self.env.get().is_some()
    }

    pub fn open(workspace: Option<PathBuf>) -> Result<Self> {
        paths::ensure_dirs().map_err(|e| CoreError::Io { path: paths::home(), source: e })?;
        let workspace =
            workspace.or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."));
        let config = Config::load_for(&workspace)?;
        let mut store = Store::open(paths::store_dir())?;
        store.set_level(config.storage.compression_level);
        // After the lock and before anything reads a transcript: the store takes
        // one writer, so a marker still here belongs to a process that is gone.
        crate::execution::recover(&store)?;
        say_what_interrupted(&store, &paths::running_dir());
        let (plugins, plugin_errors) = crate::plugins::discover(&workspace);
        let (skills, mut skill_errors) = Self::discover_skills(&workspace, &plugins);
        skill_errors.extend(plugin_errors);
        Ok(Self {
            store: Arc::new(store),
            extension_changed: Arc::new(tokio::sync::watch::channel(0).0),
            config,
            env: OnceLock::new(),
            skills: skills.into(),
            workspace,
            window_learned: Default::default(),
            browser: Default::default(),
            project_graph: Default::default(),
            execution_environments: Default::default(),
            skill_errors,
            plugins,
            output_dir: paths::output_dir(),
            remote_agents: Default::default(),
            writing: Default::default(),
            touched: Default::default(),
        })
    }

    /// Assemble a `Rook` from parts instead of from the user's home directory.
    ///
    /// For tests and for embedding Rook in another program. `open` is the normal
    /// path; this exists so a caller can point at a scratch store and a fixed
    /// environment without mutating process-wide state.
    #[doc(hidden)]
    pub fn from_parts(
        store: Store,
        config: Config,
        env: Environment,
        skills: SkillIndex,
        workspace: PathBuf,
    ) -> Self {
        let root = store.root().to_path_buf();
        Self {
            store: Arc::new(store),
            extension_changed: Arc::new(tokio::sync::watch::channel(0).0),
            config,
            env: OnceLock::from(env),
            skills: skills.into(),
            workspace,
            window_learned: Default::default(),
            browser: Default::default(),
            project_graph: Default::default(),
            execution_environments: Default::default(),
            skill_errors: Vec::new(),
            plugins: Vec::new(),
            // Beside the scratch store rather than in the user's home, for the
            // reason the field carries.
            output_dir: root.join("output"),
            remote_agents: Default::default(),
            writing: Default::default(),
            touched: Default::default(),
        }
    }

    /// The same store and the same machine, looking at another project.
    ///
    /// Skills and plugins are rediscovered because both are partly the
    /// workspace's own; everything else is shared, which is the point — one
    /// memory, one history, one search across every project rather than a store
    /// per directory.
    pub fn for_workspace(&self, workspace: PathBuf) -> Self {
        self.workspace_seed().build(workspace)
    }

    /// Capture only shared immutable inputs; no filesystem discovery or claims.
    pub fn workspace_seed(&self) -> WorkspaceSeed {
        WorkspaceSeed {
            remote_agents: self.remote_agents.clone(),
            store: self.store.clone(),
            extension_changed: self.extension_changed.clone(),
            config: self.config.clone(),
            env: self.env.get().cloned(),
            output_dir: self.output_dir.clone(),
            execution_environments: self.execution_environments.clone(),
        }
    }

    /// The skills a workspace has, and what failed to load. Public because
    /// `rook doctor` asks it without a store — a diagnostic that needs the
    /// lock is unavailable exactly when it is wanted.
    pub fn discover_skills(workspace: &Path, plugins: &[Plugin]) -> (SkillIndex, Vec<String>) {
        let mut roots: Vec<(PathBuf, SkillSource)> = Vec::new();
        if let Some(builtin) = paths::builtin_skills_dir() {
            roots.push((builtin, SkillSource::Builtin));
        }
        for plugin in plugins {
            roots.push((plugin.skills_dir(), SkillSource::Plugin(plugin.name.clone())));
        }
        roots.push((paths::user_skills_dir(), SkillSource::User));
        roots.push((paths::project_skills_dir(workspace), SkillSource::Project));
        let (index, errors) = SkillIndex::discover(&roots);
        (index, errors.into_iter().map(|e| e.to_string()).collect())
    }

    pub fn skills(&self) -> std::sync::RwLockReadGuard<'_, SkillIndex> {
        self.skills.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Rediscover from disk. Errors are kept rather than returned so a UI can
    /// show a broken skill instead of quietly presenting a shorter catalog.
    pub fn reload_skills(&self) -> Vec<String> {
        let (index, errors) = Self::discover_skills(&self.workspace, &self.plugins);
        *self.skills.write().unwrap_or_else(|e| e.into_inner()) = index;
        errors
    }

    pub fn catalog(&self) -> Vec<SkillCard> {
        self.skills().catalog(self.env())
    }

    /// Why a name resolves to the skill it does: every version carrying that
    /// name, what this environment fails to satisfy for each, and the winner.
    ///
    /// A value rather than printed lines, because the question is asked from
    /// the command line and over the API and the answer must not depend on
    /// which — and because "why did it pick that one" is exactly the question
    /// a `requires:` gets wrong in a way nobody can see.
    pub fn why_skill(&self, name: &str) -> Result<SkillWhy> {
        let skills = self.skills();
        let versions = skills.versions_of(name);
        if versions.is_empty() {
            return Err(CoreError::Other(format!("no skill named {name:?}")));
        }
        let candidates = versions
            .iter()
            .map(|skill| SkillCandidate {
                id: skill.id(),
                source: skill.source.label().to_string(),
                mismatches: skill.manifest.requires.check(self.env()),
            })
            .collect();
        let (chosen, why_not) = match skills.resolve(name, self.env()) {
            Ok(r) => (Some(format!("{} [{}]", r.skill.id(), r.skill.source.label())), None),
            Err(e) => (None, Some(e.to_string())),
        };
        Ok(SkillWhy { environment: self.env().clone(), versions: candidates, chosen, why_not })
    }

    // ------------------------------------------------------- skill versioning

    /// Capture the current on-disk content of a skill into the store and record
    /// it in that skill's history.
    ///
    /// This is what makes `rook skills history` and `rook skills rollback`
    /// possible: every edit the agent or the user makes to a skill becomes an
    /// addressable, restorable version rather than an overwrite.
    /// Found by name rather than resolved, because a skill is versioned from
    /// wherever it is edited: a FreeBSD-only skill has to be capturable from a
    /// Linux machine, which is the whole point of `requires`.
    pub fn capture_skill(&self, name: &str, note: Option<String>) -> Result<(FileSet, ObjectId)> {
        let skills = self.skills();
        // Installer receipts describe the personal installation even when a
        // project override currently wins resolution. Ordinary captures still
        // follow the selected skill.
        let versions = skills.versions_of(name);
        let skill = *if came_from_a_source(note.as_deref()).is_some() {
            versions.iter().find(|skill| skill.source == SkillSource::User)
        } else {
            versions.first()
        }
        .ok_or_else(|| CoreError::Other(format!("no skill named {name:?}")))?;
        let version = skill.version().to_string();
        let (set, id) = FileSet::capture(
            &self.store,
            "skill",
            name,
            &version,
            &skill.dir,
            &CaptureLimits::for_skill(),
            note,
        )?;

        self.store.set_ref(&format!("skill/{name}/v/{version}"), &id)?;
        // The object id is part of the history key, not just the timestamp: two
        // captures within the same second are distinct versions, while capturing
        // unchanged content twice is genuinely the same entry and should collapse.
        self.store.set_ref(&format!("skill/{name}/h/{}", rook_store::history_key()), &id)?;
        Ok((set, id))
    }

    /// Every captured version of a skill, newest first.
    pub fn skill_history(&self, name: &str) -> Result<Vec<SkillVersionRecord>> {
        let mut out = Vec::new();
        for (refname, id) in self.store.list_refs(&format!("skill/{name}/h/"))? {
            let set = FileSet::load(&self.store, &id)?;
            out.push(SkillVersionRecord {
                reference: refname,
                object: id.to_hex(),
                version: set.version.clone(),
                captured_at: set.captured_at,
                files: set.files.len(),
                bytes: set.total_bytes,
                note: set.note.clone(),
            });
        }
        // Sort by the ref name, not by `captured_at`: the key carries
        // milliseconds and is lexicographically chronological, while the
        // displayed timestamp is only second-resolution and ties.
        out.sort_by(|a, b| b.reference.cmp(&a.reference));
        Ok(out)
    }

    /// What changed between two captures of a skill.
    pub fn skill_diff(&self, a: &ObjectId, b: &ObjectId) -> Result<Vec<(String, Change)>> {
        Ok(FileSet::load(&self.store, a)?.diff(&FileSet::load(&self.store, b)?))
    }

    /// Restore one captured version over the skill's directory.
    pub fn rollback_skill(&self, name: &str, object: &ObjectId) -> Result<Rollback> {
        let set = FileSet::load(&self.store, object)?;
        if set.name != name {
            return Err(CoreError::Other(format!(
                "object {} is a capture of {:?}, not {name:?}",
                object.short(),
                set.name
            )));
        }
        // Capture the current state first, so a rollback is itself undoable.
        // A skill that no longer resolves has nothing on disk to lose and is
        // being recreated from a capture, so there is nothing to take first —
        // but when there is, a failed capture means the rollback would be the
        // one nobody can get back from, and it does not happen.
        let resolved = self.skills().resolve(name, self.env()).ok();
        let undo = match &resolved {
            Some(_) => Some(self.capture_skill(name, Some("automatic capture before rollback".into()))?.1),
            None => None,
        };
        let dest = resolved.map(|r| r.skill.dir).unwrap_or_else(|| paths::user_skills_dir().join(name));
        // Writing files stops where it fails, so the directory is then part one
        // version and part the other. Naming the capture that holds what was
        // there is the difference between that and losing it.
        let restored = set.restore(&self.store, &dest).map_err(|e| match &undo {
            Some(id) => CoreError::Other(format!(
                "{e} — {} is now part {} and part what was there before; restore it \
                 with `rook skills rollback {name} {}`",
                dest.display(),
                object.short(),
                id.short()
            )),
            None => e,
        })?;

        // Restoring writes files back; it does not delete. Anything on disk that
        // the capture never knew about survives, and saying so is the difference
        // between a rollback the user can trust and a directory that is quietly
        // a hybrid of two versions.
        let mut left_behind = Vec::new();
        for entry in walk_files(&dest) {
            if let Ok(rel) = entry.strip_prefix(&dest) {
                let rel = rel.to_string_lossy().replace('\\', "/");
                if !set.files.contains_key(&rel) {
                    left_behind.push(rel);
                }
            }
        }
        left_behind.sort();
        Ok(Rollback { restored, left_behind, dir: dest, undo })
    }

    /// Scaffold a new skill on disk and capture v0.1.0 of it.
    /// Write a whole skill and record its first version, which is what the
    /// agent does when it learns something worth keeping.
    ///
    /// Unlike [`Rook::new_skill`], which scaffolds a file for a person to edit,
    /// this one takes the finished body. Rewriting an existing skill is allowed
    /// and becomes another captured version, so nothing is lost — but only for
    /// a skill in the user directory: one that ships with the project or the
    /// system is not the agent's to overwrite.
    pub fn write_skill(&self, skill: &AuthoredSkill) -> Result<PathBuf> {
        let name = skill.name.trim();
        if !rook_skills::usable_name(name) {
            return Err(CoreError::Other(format!(
                "{name:?} is not a usable skill name — letters, digits, hyphens and underscores only"
            )));
        }
        if let Ok(existing) = self.skills().resolve(name, self.env())
            && existing.skill.source != SkillSource::User
        {
            return Err(CoreError::Other(format!(
                "{name:?} is a {} skill, not yours to rewrite — pick another name",
                existing.skill.source.label()
            )));
        }

        let dir = paths::user_skills_dir().join(name);
        std::fs::create_dir_all(&dir).map_err(|e| CoreError::Io { path: dir.clone(), source: e })?;
        let path = dir.join("SKILL.md");
        std::fs::write(&path, skill.to_skill_md()?)
            .map_err(|e| CoreError::Io { path: path.clone(), source: e })?;
        for (rel, contents) in &skill.files {
            let file = dir.join(Self::safe_relative(rel)?);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| CoreError::Io { path: parent.to_path_buf(), source: e })?;
            }
            std::fs::write(&file, contents).map_err(|e| CoreError::Io { path: file.clone(), source: e })?;
            make_runnable(&file, contents);
        }

        // Validated by reading it back rather than by trusting the writer: a
        // skill that does not parse is one the next session silently lacks.
        // Parsing, not resolving — a skill whose `requires` excludes this
        // machine is doing its job, not failing.
        let errors = self.reload_skills();
        if self.skills().versions_of(name).is_empty() {
            let reason = errors
                .iter()
                .find(|e| e.contains(name))
                .cloned()
                .unwrap_or_else(|| "it did not parse".into());
            return Err(CoreError::Other(format!("wrote {} but it does not load: {reason}", path.display())));
        }
        self.capture_skill(name, Some(format!("written by the agent: {}", skill.description)))?;
        Ok(path)
    }

    /// A path inside the skill's own directory, or an error naming why not.
    /// These come from the model, and `../` in one of them would write wherever
    /// it liked with the skill directory's permission.
    fn safe_relative(rel: &str) -> Result<PathBuf> {
        let path = PathBuf::from(rel);
        let sane = !rel.trim().is_empty()
            && path.is_relative()
            && path.components().all(|c| matches!(c, std::path::Component::Normal(_)));
        match sane {
            true => Ok(path),
            false => Err(CoreError::Other(format!(
                "{rel:?} is not a name inside the skill — no absolute paths, no `..`"
            ))),
        }
    }

    /// What the configured sources offer, best match first.
    ///
    /// An empty query lists everything they have. `refresh` is what decides
    /// whether the network is touched.
    pub fn skills_offered(&self, query: &str, refresh: bool) -> (Vec<crate::catalog::Offered>, Vec<String>) {
        let (offered, errors) = crate::catalog::offered(&self.config.skill_sources, refresh);
        let matched: Vec<_> = crate::catalog::matching(&offered, query).into_iter().cloned().collect();
        (matched, errors)
    }

    /// Install one by name, and prove it loads before saying so.
    pub fn install_skill(&self, name: &str) -> Result<PathBuf> {
        self.install_skill_from(name, None)
    }

    /// Explicitly select an origin, including an intentional source migration.
    pub fn install_skill_from(&self, name: &str, source: Option<&str>) -> Result<PathBuf> {
        let recorded_origin = if source.is_none() {
            self.skill_history(name)?
                .into_iter()
                .find_map(|record| came_from_a_source(record.note.as_deref()).map(str::to_owned))
        } else {
            None
        };
        let source = source.or(recorded_origin.as_deref());
        let (offered, errors) = crate::catalog::offered(&self.config.skill_sources, false);
        let Some(skill) = offered.iter().find(|o| {
            o.name == name
                && source.is_none_or(|source| {
                    crate::catalog::source_identity(source) == crate::catalog::source_identity(&o.source)
                })
        }) else {
            let near = crate::catalog::matching(&offered, name);
            let suggestion = match near.first() {
                Some(o) => format!(" — closest is {:?} from {}", o.name, o.source),
                None if errors.is_empty() => String::new(),
                None => format!(" ({})", errors.join("; ")),
            };
            return Err(CoreError::Other(format!("no source offers a skill called {name:?}{suggestion}")));
        };
        let path = crate::catalog::install(skill, &paths::user_skills_dir())?;
        let load_errors = self.reload_skills();
        if self.skills().versions_of(name).is_empty() {
            let reason = load_errors
                .iter()
                .find(|e| e.contains(name))
                .cloned()
                .unwrap_or_else(|| "it did not parse".into());
            return Err(CoreError::Other(format!(
                "installed {} but it does not load: {reason}",
                path.display()
            )));
        }
        self.capture_skill(name, Some(format!("{INSTALLED_FROM}{}", skill.source)))?;
        Ok(path)
    }

    /// Bring the skills that came from a source up to what the source offers
    /// now, and leave everything else exactly as it is.
    ///
    /// Two kinds of "leave alone", and both matter. A skill somebody wrote here
    /// never came from a source and is not this command's business. A skill
    /// that came from one and has been *edited since* is somebody's work too —
    /// overwriting it would be the update destroying the reason anybody
    /// installed it. Both are reported rather than skipped in silence, because
    /// a command that says "nothing to do" about a skill whose update it is
    /// holding back has told the person the opposite of what happened.
    ///
    /// Told apart by content rather than by timestamps: what a capture holds is
    /// a path-to-hash map, so "changed since installed" is a comparison of two
    /// maps and needs no clock to be right.
    pub fn update_skills(&self) -> Result<Vec<(String, Refreshed)>> {
        let names: Vec<String> = self
            .skills()
            .all()
            .iter()
            .filter(|s| s.source == SkillSource::User)
            .map(|s| s.manifest.name.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if names.is_empty() {
            return Ok(Vec::new());
        }

        // Once for the lot rather than once per skill: each source is a fetch.
        let (offered, errors) = crate::catalog::offered(&self.config.skill_sources, true);
        let mut out = Vec::new();
        for name in names {
            out.push((name.clone(), self.refresh_skill(&name, &offered, &errors)?));
        }
        Ok(out)
    }

    fn refresh_skill(
        &self,
        name: &str,
        offered: &[crate::catalog::Offered],
        errors: &[String],
    ) -> Result<Refreshed> {
        // The newest capture this command or `install` made, not the oldest:
        // it is the last moment the content on disk was the source's rather
        // than somebody's, which is exactly what "edited since" is measured
        // from. Reading the first install instead reports every skill as
        // edited the moment it has been updated once.
        let Some(installed) =
            self.skill_history(name)?.into_iter().find(|r| came_from_a_source(r.note.as_deref()).is_some())
        else {
            return Ok(Refreshed::Yours);
        };
        let source = came_from_a_source(installed.note.as_deref()).unwrap_or_default().to_string();

        let Some(offer) = offered.iter().find(|o| {
            o.name == name
                && crate::catalog::source_identity(&o.source) == crate::catalog::source_identity(&source)
        }) else {
            let origin_failed = errors.iter().any(|error| error.starts_with(&format!("{source}:")));
            return Ok(match !origin_failed {
                true => Refreshed::Gone { source },
                // A source that would not answer is not a source that dropped
                // the skill, and deleting on that reading would be a network
                // hiccup removing somebody's tools.
                false => Refreshed::Unreachable { why: errors.join("; ") },
            });
        };

        // The directory, and then the guard goes. `reload_skills` below wants
        // the write lock on the same index, and holding a read guard across it
        // is a deadlock — one this found by hanging rather than by failing.
        let dir = {
            let skills = self.skills();
            let skill = *skills
                .versions_of(name)
                .iter()
                .find(|skill| skill.source == SkillSource::User)
                .ok_or_else(|| CoreError::Other(format!("no skill named {name:?}")))?;
            skill.dir.clone()
        };
        let here = FileSet::content_of(&dir, &CaptureLimits::for_skill())?;
        let Some(recorded) = ObjectId::from_hex(&installed.object) else {
            // A ref that does not name an object is a store somebody should
            // look at, not a reason to overwrite their skill.
            return Ok(Refreshed::Unreachable {
                why: format!("the capture {} is not readable", installed.object),
            });
        };
        let was = FileSet::load(&self.store, &recorded)?;

        if here != was.files {
            return Ok(Refreshed::Edited { source, came_at: installed.captured_at });
        }
        // The same limits the capture was taken under, or a skill between the
        // two budgets would compare as changed against itself.
        let there = FileSet::content_of(&offer.dir, &CaptureLimits::for_skill())?;
        if here == there {
            return Ok(Refreshed::Current);
        }

        crate::catalog::install(offer, &paths::user_skills_dir())?;
        self.reload_skills();
        self.capture_skill(name, Some(format!("{UPDATED_FROM}{}", offer.source)))?;
        Ok(Refreshed::Updated { source: offer.source.clone() })
    }

    pub fn new_skill(&self, name: &str, description: &str) -> Result<PathBuf> {
        if !rook_skills::usable_name(name) {
            return Err(CoreError::Other(format!(
                "{name:?} is not a usable skill name — letters, digits, hyphens and underscores only"
            )));
        }
        let dir = paths::user_skills_dir().join(name);
        if dir.exists() {
            return Err(CoreError::Other(format!("{} already exists", dir.display())));
        }
        std::fs::create_dir_all(dir.join("references"))
            .map_err(|e| CoreError::Io { path: dir.clone(), source: e })?;
        let body = skill_template(name, description, self.env());
        std::fs::write(dir.join("SKILL.md"), body)
            .map_err(|e| CoreError::Io { path: dir.join("SKILL.md"), source: e })?;
        Ok(dir)
    }

    // ------------------------------------------------------------ checkpoints

    /// Snapshot part of the workspace before a risky edit.
    pub fn checkpoint(&self, name: &str, root: Option<&Path>) -> Result<(FileSet, ObjectId)> {
        let root = root.unwrap_or(&self.workspace);
        let (set, id) =
            FileSet::capture(&self.store, "checkpoint", name, "", root, &CaptureLimits::default(), None)?;
        self.store.set_ref(&format!("checkpoint/{name}/{}", rook_store::history_key()), &id)?;
        Ok((set, id))
    }

    /// Write a capture's files back out under `to`, and say how many.
    pub fn restore_checkpoint(&self, object: &ObjectId, to: &Path) -> Result<usize> {
        FileSet::load(&self.store, object)?.restore(&self.store, to)
    }

    pub fn checkpoints(&self) -> Result<Vec<(String, ObjectId)>> {
        self.store.list_refs("checkpoint/").map_err(Into::into)
    }

    // ------------------------------------------------------- documentation

    /// Bounded offline lookup for manual local-only reads and advisory build notes.
    pub fn docs_local(
        &self,
        topic: &str,
        version: Option<&str>,
        question: &str,
    ) -> Result<crate::docs::LocalLookup> {
        if topic.len() > 128 || version.is_some_and(|v| v.len() > 128) || question.len() > 2048 {
            return Err(CoreError::Other("local docs query exceeds its topic/version/question limit".into()));
        }
        crate::docs::local_lookup(&self.store, topic, version, question)
    }

    /// The documentation kept for a topic, at a version — `latest` when none
    /// is named, because that is what somebody asking about a technology means
    /// when they do not say.
    pub fn docs(&self, topic: &str, version: Option<&str>) -> Result<Option<crate::docs::DocSet>> {
        let version = version.unwrap_or(crate::docs::LATEST);
        let Some(id) = self.store.get_ref(&crate::docs::reference(topic, version))? else {
            return Ok(None);
        };
        Ok(Some(crate::docs::DocSet::load(&self.store, &id)?))
    }

    /// File a set under its topic and version, and answer with where it went.
    ///
    /// The reference is the local address an answer cites: it is stable, it is
    /// short enough to type, and `store show` reads it. Keeping the same topic
    /// again replaces the copy rather than growing a second one — documentation
    /// has one current reading, and two of them is the thing being avoided.
    pub fn keep_docs(&self, set: &crate::docs::DocSet) -> Result<(String, ObjectId)> {
        let id = set.store(&self.store)?;
        let reference = crate::docs::reference(&set.topic, &set.version);
        self.store.set_ref(&reference, &id)?;
        Ok((reference, id))
    }

    /// What is kept, newest first.
    pub fn docs_kept(&self) -> Result<Vec<crate::docs::Kept>> {
        let mut out = Vec::new();
        for (reference, id) in self.store.list_refs("docs/")? {
            let Ok(set) = crate::docs::DocSet::load(&self.store, &id) else {
                // A set written by a build that stored it differently. Say the
                // reference rather than failing the whole listing on one row.
                out.push(crate::docs::Kept {
                    topic: reference.trim_start_matches("docs/").to_string(),
                    version: String::new(),
                    pages: 0,
                    bytes: 0,
                    fetched_at: 0,
                    object: id.to_hex(),
                });
                continue;
            };
            out.push(crate::docs::Kept {
                topic: set.topic.clone(),
                version: set.version.clone(),
                pages: set.pages.len(),
                bytes: set.bytes(),
                fetched_at: set.fetched_at,
                object: id.to_hex(),
            });
        }
        out.sort_by_key(|k| std::cmp::Reverse(k.fetched_at));
        Ok(out)
    }

    /// The clients a gathering needs, or why there can be none.
    ///
    /// Asked before anybody is prompted for approval: being asked to allow a
    /// fetch that config has already ruled out is a question with one answer,
    /// and asking it is how a prompt stops being read.
    pub fn doc_sources(&self) -> Result<crate::docs::Sources> {
        let web = &self.config.web;
        if !web.enabled {
            return Err(CoreError::Other(
                "web access is off, so there is nothing to gather documentation from — turn on \
                 `[web] enabled` in config.toml"
                    .into(),
            ));
        }
        let patience = std::time::Duration::from_secs(web.timeout_secs);
        let Some(engine) = rook_tools::web::Engine::named(&web.search, &web.search_url) else {
            return Err(CoreError::Other(format!(
                "no search engine is configured to find documentation with: `[web] search` is \
                 {:?}, and the ones that need a key need it set",
                web.search
            )));
        };
        let through = self.config.proxy.for_web();
        let search = rook_tools::web::Search::new(engine, patience, &through)
            .map_err(|e| CoreError::Other(e.to_string()))?;
        let fetch =
            rook_tools::web::Fetch::new(patience, &through).map_err(|e| CoreError::Other(e.to_string()))?;
        Ok(crate::docs::Sources { search, fetch, pages: web.docs_pages, bytes: web.docs_bytes })
    }

    /// Ask the sources whether a kept set is still what they serve, and keep
    /// what came back.
    ///
    /// The answer to "is this out of date", asked of the source rather than of
    /// the clock: a pinned version does not go stale by getting older, and a
    /// copy of `latest` can be wrong the day after it was read.
    pub async fn recheck_docs(
        &self,
        set: &crate::docs::DocSet,
        sources: &crate::docs::Sources,
    ) -> Result<(String, crate::docs::Checked)> {
        let checked = crate::docs::recheck(set, sources).await;
        let (reference, _) = self.keep_docs(&checked.set)?;
        Ok((reference, checked))
    }

    /// Sets kept under a topic near this one.
    ///
    /// A miss for `redis` used to reach for the network while
    /// `docs/redis-persistence/latest` sat on the disk, gathered an hour
    /// earlier by a narrower question. Words rather than prefixes, so it works
    /// in both directions — the narrow question finds the broad set and the
    /// broad one finds the narrow.
    pub fn docs_like(&self, topic: &str) -> Result<Vec<crate::docs::DocSet>> {
        let mut out = Vec::new();
        for (reference, id) in self.store.list_refs("docs/")? {
            let Ok(set) = crate::docs::DocSet::load(&self.store, &id) else { continue };
            if reference != crate::docs::reference(&set.topic, &set.version) {
                continue;
            }
            if crate::docs::relates(topic, &set.topic) && !set.topic.eq_ignore_ascii_case(topic.trim()) {
                out.push(set);
            }
        }
        Ok(out)
    }

    /// Read a topic's documentation and keep it, answering with where it went,
    /// what it holds and what could not be read.
    ///
    /// The clients come in rather than being built here so the agent can put a
    /// person's approval between deciding to fetch and fetching.
    pub async fn gather_docs(
        &self,
        topic: &str,
        version: &str,
        sources: &crate::docs::Sources,
    ) -> Result<(String, crate::docs::DocSet, Vec<String>)> {
        let (set, notes) = crate::docs::gather(topic, version, sources).await.map_err(CoreError::Other)?;
        let (reference, _) = self.keep_docs(&set)?;
        Ok((reference, set, notes))
    }

    /// Drop a set, or every version of a topic when no version is named. The
    /// objects stay until `store maintain` collects them, like everything else.
    pub fn forget_docs(&self, topic: &str, version: Option<&str>) -> Result<usize> {
        match version {
            Some(version) => Ok(self.store.delete_ref(&crate::docs::reference(topic, version))? as usize),
            None => {
                let prefix = format!("{}/", crate::docs::reference(topic, "").trim_end_matches('/'));
                let mut gone = 0;
                for (reference, _) in self.store.list_refs(&prefix)? {
                    if self.store.delete_ref(&reference)? {
                        gone += 1;
                    }
                }
                Ok(gone)
            }
        }
    }

    // -------------------------------------------------------------- sessions

    pub fn sessions(&self) -> Result<Vec<SessionMeta>> {
        let mut list = self.store.list_sessions()?;
        // The id breaks ties: `updated_at` is whole seconds, and two sessions
        // started in the same one would otherwise come back in whichever order
        // the index happened to hold them. A ULID is time-ordered, so this is
        // the same sort at a finer grain.
        list.sort_by_key(|s| std::cmp::Reverse((s.updated_at, s.id)));
        Ok(list)
    }

    /// Name a session after what was first asked of it, if nothing named it.
    ///
    /// Every front end had a placeholder of its own — `chat`, `tui`, `web`,
    /// `acp <cwd>` — and two of the four already used the first line of the
    /// prompt instead. Twenty sessions called `chat` is a list you have to open
    /// one at a time.
    pub fn name_session_from(&self, session: u128, prompt: &str) -> Result<()> {
        let title: String = prompt
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or_default()
            .chars()
            .take(72)
            .collect();
        self.store.update_session(session, |meta| {
            if meta.title.trim().is_empty() {
                meta.title = title;
            }
        })?;
        Ok(())
    }

    pub fn session_named(&self, spec: &str) -> Result<u128> {
        if !spec.eq_ignore_ascii_case("last") {
            return session_named(spec, &self.workspace, &[]);
        }
        session_named(spec, &self.workspace, &self.session_summaries()?)
    }

    /// Sessions as every front end lists them: the stored record joined with the
    /// two things kept beside it rather than in it.
    pub fn session_summaries(&self) -> Result<Vec<SessionSummary>> {
        self.sessions()?
            .into_iter()
            .map(|meta| {
                Ok(SessionSummary { goal: self.goal(meta.id)?, forked_at: self.forked_at(meta.id)?, meta })
            })
            .collect()
    }

    /// The engine looking at the project this session belongs to, when that is
    /// not the one this engine is looking at.
    ///
    /// A session is bound to a project: its transcript names that project's
    /// files, its checkpoints restore into it, and its memory is scoped to it.
    /// Resuming one from another directory read the old conversation and edited
    /// the new directory, and said nothing about either.
    ///
    /// `None` when it is the same project, or when the recorded one is no longer
    /// a directory — a project that has been moved is not a reason to refuse to
    /// go on in this one.
    pub fn following(&self, session: u128) -> Result<Option<Self>> {
        let Some(meta) = self.store.get_session(session)? else { return Ok(None) };
        let theirs = PathBuf::from(&meta.workspace);
        // Through symlinks, because the same directory arrives spelled two ways:
        // `--workspace` keeps what was typed and an omitted one is the resolved
        // current directory, which on macOS is `/private/var` for `/var`.
        let same = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let moved = same(&theirs) != same(&self.workspace) && theirs.is_dir();
        Ok(moved.then(|| self.for_workspace(theirs)))
    }

    pub(crate) fn new_session_meta(&self, title: &str) -> SessionMeta {
        let id = rook_store::new_session_id();
        let mut meta =
            SessionMeta::new(id, title, self.workspace.display().to_string(), rook_store::now_unix());
        meta.model = self.config.agent.model.clone();
        meta.agent = format!("rook {AGENT_VERSION}");
        meta
    }

    pub fn start_session(&self, title: &str) -> Result<u128> {
        let meta = self.new_session_meta(title);
        self.store.create_session(&meta)?;
        Ok(meta.id)
    }

    /// A child session for a delegated task, linked to its parent.
    ///
    /// A fresh session rather than a fork of this one: the point of delegating
    /// is that the sub-agent starts with an empty context.
    pub fn fork_for_subtask(&self, parent: u128, task: &str) -> Result<u128> {
        let id = rook_store::new_session_id();
        let title: String = task.lines().next().unwrap_or("sub-task").chars().take(72).collect();
        let mut meta =
            SessionMeta::new(id, title, self.workspace.display().to_string(), rook_store::now_unix());
        meta.model = self.config.agent.model.clone();
        meta.agent = format!("rook {AGENT_VERSION}");
        meta.parent = Some(parent);
        meta.tags.push("subtask".into());
        if self
            .store
            .get_session(parent)?
            .is_some_and(|parent| parent.tags.iter().any(|tag| tag == "rook:work"))
        {
            meta.tags.push("rook:work".into());
        }
        self.store.create_session(&meta)?;
        // Where in the parent this errand was handed out. Rewinding the parent
        // past that point has to undo the child's work as well as its own, and
        // without the seq there is no way to tell which children are past it.
        let at = self.store.get_session(parent)?.map(|meta| meta.next_seq.saturating_sub(1)).unwrap_or(0);
        self.set_mark(FORK_AT, id, at)?;
        Ok(id)
    }

    /// Where replay should start, and the summary standing in for what came
    /// before it.
    pub fn last_compaction(&self, session: u128) -> Result<(u64, Option<String>)> {
        let (from, summary, _) = self.compaction_snapshot(session)?;
        Ok((from, summary))
    }

    fn compaction_snapshot(&self, session: u128) -> Result<(u64, Option<String>, Option<u64>)> {
        let (from, record, event) = self.last_compaction_record(session)?;
        let summary = record.as_ref().and_then(|record| self.render_compaction(record));
        Ok((from, summary, event))
    }

    pub(crate) fn render_compaction(&self, record: &serde_json::Value) -> Option<String> {
        let summary = record.get("summary")?.as_str()?;
        let files = crate::compaction_files::Files::from_record(
            record,
            crate::compaction_files::Files::budget(self.config.agent.max_compaction_summary_bytes),
        );
        Some(format!("{summary}{}{}", files.render(), crate::continuity::Index::load(record).render()))
    }

    pub(crate) fn last_compaction_record(
        &self,
        session: u128,
    ) -> Result<(u64, Option<serde_json::Value>, Option<u64>)> {
        // Mobile summaries can quote requests made with narrower permissions.
        // Once a fresh local request is admitted, never use an older summary.
        let floor = self.store.replay_boundary(session)?.from;
        if let Some(seq) = self.read_mark(COMPACTED, session)?
            && seq >= floor
            && let Some((from, record)) = self.compaction_at(session, seq)?
            && from > floor
        {
            return Ok((from, Some(record), Some(seq)));
        }
        // A fork can leave a stale mark. Walk backwards in bounded pages
        // and stop at the newest usable summary.
        let mut before = u64::MAX;
        loop {
            let page = self.store.events_before(session, before, 128)?;
            let Some(first) = page.first() else { return Ok((floor, None, None)) };
            before = first.seq;
            for event in page.iter().rev() {
                if event.seq < floor {
                    return Ok((floor, None, None));
                }
                if event.record.kind == EventKind::Compaction
                    && let Some((from, record)) = self.compaction_body(event)
                    && from > floor
                {
                    self.set_mark(COMPACTED, session, event.seq)?;
                    return Ok((from, Some(record), Some(event.seq)));
                }
            }
        }
    }

    fn compaction_at(&self, session: u128, seq: u64) -> Result<Option<(u64, serde_json::Value)>> {
        let Some(event) = self.store.events(session, seq, 1)?.into_iter().next() else {
            return Ok(None);
        };
        if event.seq != seq || event.record.kind != EventKind::Compaction {
            return Ok(None);
        }
        Ok(self.compaction_body(&event))
    }

    /// Where replay resumes, and the summary standing in for what came before.
    fn compaction_body(&self, event: &Event) -> Option<(u64, serde_json::Value)> {
        let body = self.store.get(&event.record.body).ok()?;
        let parsed = serde_json::from_slice::<serde_json::Value>(&body).ok()?;
        let (from, _) = Self::valid_compaction(event.seq, &parsed)?;
        Some((from, parsed))
    }

    /// A summary can only replace messages that preceded its own event.
    pub(crate) fn valid_compaction(seq: u64, record: &serde_json::Value) -> Option<(u64, &str)> {
        let through = record.get("through_seq")?.as_u64()?;
        let text = record.get("summary")?.as_str()?;
        (through < seq && rook_llm::has_visible_text(text)).then(|| (through + 1, text))
    }

    /// Render a session's log with bodies resolved. `max_body` bounds how much of
    /// each payload is materialised, so viewing a session with a 200 MB tool
    /// result does not itself become the problem.
    pub fn transcript(
        &self,
        session: u128,
        from: u64,
        limit: usize,
        max_body: usize,
    ) -> Result<Vec<TranscriptEntry>> {
        let events: Vec<Event> = self.store.events(session, from, limit)?;
        let mut out = Vec::with_capacity(events.len());
        for e in events {
            let meta = self.store.stat_object(&e.record.body)?;
            let (body, truncated) = crate::transcript::body(self, &e, max_body)
                .unwrap_or_else(|err| (format!("<unreadable: {err}>"), false));
            out.push(TranscriptEntry {
                internal: e.record.kind == EventKind::Note
                    && !crate::agent::note_is_for_a_person(&e.record.label),
                seq: e.seq,
                ts: e.record.ts,
                kind: e.record.kind.as_str().to_string(),
                label: e.record.label.clone(),
                object: e.record.body.to_hex(),
                bytes: meta.as_ref().map(|m| m.size_raw).unwrap_or(0),
                stored_bytes: meta.as_ref().map(|m| m.size_stored).unwrap_or(0),
                tokens_in: e.record.tokens_in,
                tokens_out: e.record.tokens_out,
                truncated,
                // The arguments are logged whole and windowed for reading, so a
                // long one may not parse here; the name is then all there is,
                // which is what the entry said before this existed.
                doing: match e.record.kind {
                    EventKind::ToolCall => crate::calls::doing(
                        &e.record.label,
                        serde_json::from_str::<serde_json::Value>(&body).ok().as_ref(),
                        &self.workspace,
                    ),
                    _ => String::new(),
                },
                body,
                tool_measurement: crate::diagnostics::tool_measurement(self, &e)?,
                change_note: crate::tool_changes::source(self, &e)?,
                tool_details: crate::tool_details::load(self, &e)?,
                image_note: crate::tool_images::companion(self, &e)?.map(|image| image.seq),
            });
        }
        crate::transcript::mark_drafts(self, session, &mut out, u64::MAX);
        Ok(out)
    }

    /// How much context a turn in this project actually has.
    ///
    /// Configured, else what the provider says about the configured model, else
    /// a guess. Here rather than in a front end because everything that reports
    /// a percentage has to agree about the denominator: the chat REPL guessed
    /// 128k while the same command in the CLI asked the provider, so the same
    /// session read as two different fractions depending on where it was asked.
    pub fn context_window(&self) -> usize {
        self.window_for_model(&self.config.agent.model)
    }

    fn window_for_model(&self, name: &str) -> usize {
        crate::models::chosen(&self.config, Some(name))
            .map(|provider| self.window_to_budget(provider.as_ref()))
            .unwrap_or_else(|_| {
                self.config
                    .models
                    .get(name.trim())
                    .and_then(|source| source.context_window)
                    .or(self.config.agent.context_window)
                    .unwrap_or(128_000)
            })
    }

    /// What a session is costing in context, broken down by what is in it.
    ///
    /// Answers the question every agent gets asked and few can: why is this
    /// conversation nearly full, and of what. The denominator follows the
    /// session's selected model and its learned window. `window` overrides it
    /// for asking how the same session would sit in a different model.
    pub fn context_usage(&self, session: u128, window: Option<usize>) -> Result<ContextUsage> {
        // Bind the token estimate and the history link to the same checkpoint.
        let (replay_from, record, compaction_event) = self.last_compaction_record(session)?;
        let summary = record.as_ref().and_then(|r| self.render_compaction(r));
        let span_tokens =
            record.as_ref().and_then(|r| serde_json::from_value(r.get("span_tokens")?.clone()).ok());
        let replay = crate::agent::history::replay_from(self, session, (replay_from, summary))?;
        let mut policy_name = self
            .store
            .get_session(session)?
            .map(|meta| meta.model)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.config.agent.model.clone());
        if let Some(selected) = self.model_selection(session)?.selected {
            policy_name = selected;
        }
        let window = match window {
            Some(window) => window,
            None => {
                let name = policy_name.clone();
                let target = self.config.models.get(&name).filter(|s| !s.implementation_model.is_empty());
                if let Some(source) = target
                    && crate::phase_routing::implementing(self, session, &name, &source.implementation_model)?
                    && let Ok(selected) = crate::models::chosen(&self.config, Some(&name))
                    && let Ok(provider) =
                        crate::models::chosen(&self.config, Some(&source.implementation_model))
                    && crate::phase_routing::handoff_reason(
                        &replay,
                        provider.as_ref(),
                        self.config.agent.native_tools && selected.supports_tools(),
                    )
                    .is_none()
                {
                    policy_name = source.implementation_model.clone();
                    self.window_to_budget(provider.as_ref())
                } else {
                    self.window_for_model(&name)
                }
            }
        };
        let budget = crate::compaction_policy::budget(&self.config, Some(&policy_name), window);
        let mut by_kind: BTreeMap<String, KindUsage> = BTreeMap::new();
        let mut compactions = 0;
        let mut request_record = None;
        let mut accounting = crate::model_accounting::Fold::default();
        let mut extension_ui = crate::extension_ui::State::default();
        let through = self.store.get_session(session)?.map(|meta| meta.next_seq).unwrap_or(0);
        let mut next = 0;

        while next < through {
            let events = self.store.events(session, next, 256)?;
            let Some(last) = events.last() else { break };
            next = last.seq.saturating_add(1);
            for event in events.into_iter().take_while(|event| event.seq < through) {
                let kind = event.record.kind;
                if kind == EventKind::Compaction {
                    compactions += 1;
                }
                let bytes = self.store.stat_object(&event.record.body)?.map(|m| m.size_raw).unwrap_or(0);
                if kind == EventKind::Note && event.record.label == crate::context::REQUEST_CATALOG_LABEL {
                    request_record = Some((event.seq, event.record.body, bytes));
                }
                accounting.include(&self.store, &event, bytes)?;
                extension_ui.include(&self.store, &event, bytes, &self.config.extension_ui)?;
                let entry = by_kind.entry(kind.as_str().to_string()).or_default();
                entry.events += 1;
                entry.bytes += bytes;
                entry.tokens += if kind == EventKind::UserMessage
                    && event.record.label == crate::attachments::LABEL
                {
                    let body = self.store.get(&event.record.body)?;
                    crate::attachments::tokens(&crate::attachments::decode(&String::from_utf8_lossy(&body))?)
                } else if kind == EventKind::Note && event.record.label == crate::tool_images::LABEL {
                    crate::tool_images::tokens(self, &event)?
                } else {
                    (bytes as usize).div_ceil(4)
                };
            }
        }
        let (cost_coverage, last_response) = accounting.finish();

        // Use exactly what the next turn would carry. A separate event-kind
        // estimate lost signed state, missing-call results and pruning rules.
        let live = replay.iter().map(crate::attachments::tokens).sum();
        let last_request = request_record.and_then(|(event_seq, object, bytes)| {
            (bytes <= crate::context::REQUEST_CATALOG_MAX_BYTES as u64)
                .then(|| self.store.get_range(&object, 0, bytes as usize).ok())
                .flatten()
                .and_then(|body| serde_json::from_slice(&body).ok())
                .map(|catalog| crate::context::SavedRequestCatalog { event_seq, catalog })
        });

        Ok(ContextUsage {
            window,
            usable: budget.usable(),
            compact_at: budget.threshold(),
            logged_tokens: by_kind.values().map(|v| v.tokens).sum(),
            live_tokens: live,
            needs_compaction: budget.needs_compaction(live),
            compactions,
            replay_from,
            compaction_event,
            span_tokens,
            by_kind: by_kind.into_iter().collect(),
            last_request,
            last_response,
            cost_coverage,
            extension_ui,
        })
    }

    /// Fork a session at `to_seq` and put the workspace back the way it was.
    ///
    /// The original session is left intact — the fork carries the kept prefix
    /// and the rewound-past turns stay readable in the parent. File state comes
    /// from the checkpoints the loop takes before each mutating tool call: for
    /// every path, the earliest capture at or after `to_seq` holds its
    /// pre-edit content, and a path recorded as absent is deleted.
    pub fn rewind(&self, session: u128, to_seq: u64, restore_files: bool) -> Result<Rewind> {
        self.store
            .get_session(session)?
            .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))?;

        let mut restore: BTreeMap<PathBuf, ObjectId> = BTreeMap::new();
        let mut remove: Vec<PathBuf> = Vec::new();
        let mut checkpoints = 0;

        if restore_files {
            // The turn's own checkpoints and its children's. Reversibility is a
            // property of the workspace, not of one log: a turn that delegated
            // the writing is a turn whose rewind has to undo it, and a sub-task
            // keeps its checkpoints in a session of its own.
            let mut logs = vec![(session, self.store.events(session, to_seq, usize::MAX)?)];
            let mut isolated_roots = std::collections::BTreeSet::new();
            for child in self.delegated_after(session, to_seq)? {
                if let Some(path) = crate::worktrees::retained_path(self, child)? {
                    isolated_roots.insert(path.canonicalize().unwrap_or(path));
                }
                logs.push((child, self.store.events(child, 0, usize::MAX)?));
            }
            let mut ordered = Vec::new();
            for (owner, events) in logs {
                if rook_tools::environments::native::has_unrestored(&self.output_dir, owner)
                    .map_err(|e| CoreError::Other(e.to_string()))?
                {
                    return Err(CoreError::Other(format!(
                        "session {} retains applied or uncertain SSH-native checkpoints; use ssh_workspace checkpoint/undo for its exact receipts before a file rewind. No local file was restored",
                        rook_store::format_session_id(owner)
                    )));
                }
                for event in events.into_iter().filter(|e| e.record.kind == EventKind::Checkpoint) {
                    let order = self
                        .store
                        .kv_get(&format!("checkpoint-order/{owner}/{}", event.seq))?
                        .and_then(|b| b.try_into().ok())
                        .map(u64::from_le_bytes);
                    ordered.push((order, event.record.ts, owner, event));
                }
            }
            // Legacy timestamps have second resolution. Refuse an ambiguous
            // cross-session order rather than restore a confidently wrong state.
            for (i, (order, ts, owner, _)) in ordered.iter().enumerate() {
                if order.is_none()
                    && ordered.iter().skip(i + 1).any(|(o, t, who, _)| o.is_none() && t == ts && who != owner)
                {
                    return Err(CoreError::Other("legacy checkpoints have an ambiguous cross-session order; restore a named checkpoint instead".into()));
                }
            }
            ordered.sort_by_key(|(order, ts, _, event)| {
                (order.is_some(), order.unwrap_or(*ts as u64), event.seq)
            });
            for (_, _, owner, event) in ordered {
                let set = FileSet::load(&self.store, &event.record.body)?;
                let root = PathBuf::from(&set.root);
                // Follow the checkpoint's original root, not the session's
                // current location: a shared child may have been moved since
                // editing the parent. Only isolated alternatives are excluded.
                if owner != session
                    && isolated_roots.contains(&root.canonicalize().unwrap_or_else(|_| root.clone()))
                {
                    continue;
                }
                checkpoints += 1;
                for (rel, hex) in &set.files {
                    let id = ObjectId::from_hex(hex).ok_or_else(|| {
                        CoreError::Capture(format!("manifest holds a bad object id for {rel}"))
                    })?;
                    let path = root.join(rel);
                    if !remove.contains(&path) {
                        restore.entry(path).or_insert(id);
                    }
                }
                for rel in &set.absent {
                    let path = root.join(rel);
                    if !restore.contains_key(&path) && !remove.contains(&path) {
                        remove.push(path);
                    }
                }
            }
        }

        let root = self
            .workspace
            .canonicalize()
            .map_err(|e| CoreError::Io { path: self.workspace.clone(), source: e })?;
        let destination = |path: &Path| -> Result<(PathBuf, PathBuf)> {
            let boundary = if self.config.sandbox.allow_outside_workspace {
                path.ancestors().last().unwrap_or(&root).to_path_buf()
            } else {
                root.clone()
            };
            let relative = path
                .strip_prefix(&boundary)
                .or_else(|_| path.strip_prefix(&self.workspace))
                .map_err(|_| {
                    CoreError::Capture(format!("checkpoint path {} is outside the workspace", path.display()))
                })?
                .to_path_buf();
            Ok((boundary, relative))
        };
        crate::fileset::validate_restore_plan(restore.keys().chain(remove.iter()).cloned())?;
        for path in restore.keys().chain(remove.iter()) {
            let (boundary, relative) = destination(path)?;
            rook_contain::files::validate(&boundary, &relative)
                .map_err(|e| CoreError::Io { path: path.clone(), source: e })?;
        }
        for id in restore.values() {
            self.store.get(id)?;
        }
        let forked = self.fork_session(session, to_seq)?;

        // Before writing over them. The checkpoints hold what the agent found;
        // what is on disk now is whatever happened since, and an edit made by
        // hand is in no checkpoint at all — so without this the restore is the
        // one operation here that destroys something with no copy kept. It is
        // logged on the fork, past the prefix it inherited, which makes
        // rewinding the fork to that point the way back.
        let touched: Vec<PathBuf> = restore.keys().cloned().chain(remove.iter().cloned()).collect();
        let kept = match touched.is_empty() {
            true => 0,
            false => {
                self.checkpoint_paths(forked.id, "before rewind", &touched, &CaptureLimits::default())?;
                touched.len()
            }
        };

        let mut restored = 0;
        for (path, id) in &restore {
            let (boundary, relative) = destination(path)?;
            rook_contain::files::write(&boundary, &relative, &self.store.get(id)?)
                .map_err(|e| CoreError::Io { path: path.clone(), source: e })?;
            restored += 1;
        }
        let mut removed = 0;
        for path in &remove {
            let (boundary, relative) = destination(path)?;
            match rook_contain::files::remove(&boundary, &relative) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(CoreError::Io { path: path.clone(), source: e }),
            }
        }

        Ok(Rewind {
            session: rook_store::format_session_id(forked.id),
            parent: rook_store::format_session_id(session),
            events_kept: forked.event_count,
            checkpoints_applied: checkpoints,
            files_restored: restored,
            files_removed: removed,
            files_kept: kept,
        })
    }

    /// Claim `paths` for `session` until the returned guard is dropped.
    ///
    /// Refuses rather than waits, and refuses rather than merges: the other turn
    /// is mid-write, and what a turn wants is to be told so it can do something
    /// else, not to be blocked until it can overwrite the result.
    pub fn writing(&self, session: u128, paths: &[PathBuf]) -> Result<Writing<'_>> {
        let now = rook_store::now_unix();
        let mut held = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|_, by| now.saturating_sub(by.held.since) < HELD_FOR_AT_MOST);
        for path in paths {
            if let Some(by) = held.get(path)
                && by.held.session != session
            {
                return Err(CoreError::Other(format!(
                    "{} is being written by session {} right now",
                    path.display(),
                    rook_store::format_session_id(by.held.session)
                )));
            }
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let mut leased = Vec::new();
        for path in paths.iter().collect::<std::collections::BTreeSet<_>>() {
            let claim = held.entry(path.clone()).or_insert_with(|| Claim {
                held: Held { session, since: now },
                token: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                leases: 0,
            });
            claim.leases += 1;
            leased.push((path.clone(), claim.token));
        }
        Ok(Writing { rook: self, paths: leased })
    }

    /// Move every claim `secs` further into the past.
    ///
    /// Public so a test can reach the expiry without sleeping for an hour, which
    /// is the alternative and is not a test anybody runs.
    #[doc(hidden)]
    pub fn age_claims_for_test(&self, secs: i64) {
        let mut held = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        for by in held.values_mut() {
            by.held.since -= secs;
        }
    }

    /// Record that `session` has seen these files as they are now.
    pub fn touched(&self, session: u128, paths: &[PathBuf]) {
        let now = rook_store::now_unix();
        let mut seen = self.touched.lock().unwrap_or_else(|e| e.into_inner());
        seen.retain(|_, by| now.saturating_sub(by.since) < HELD_FOR_AT_MOST);
        for path in paths {
            seen.insert(path.clone(), Held { session, since: now });
        }
    }

    /// The path `session` would be overwriting without having looked at it since
    /// somebody else did, if there is one.
    ///
    /// Only a whole-file overwrite asks this. An edit names the text it replaces
    /// and fails on its own when that text has changed; there is nothing for an
    /// overwrite to fail against.
    pub fn overwriting_unseen(&self, session: u128, paths: &[PathBuf]) -> Option<String> {
        let now = rook_store::now_unix();
        let seen = self.touched.lock().unwrap_or_else(|e| e.into_inner());
        paths.iter().find_map(|path| {
            let by = seen.get(path)?;
            let stale = by.session != session && now.saturating_sub(by.since) < HELD_FOR_AT_MOST;
            stale.then(|| {
                format!(
                    "{} was last touched by session {}, not by this one — read it before \
                     overwriting it, or change the part you mean with `edit_file`",
                    path.display(),
                    rook_store::format_session_id(by.session)
                )
            })
        })
    }

    /// What is being written in this project, and by whom.
    ///
    /// A registry nobody can read is one that cannot be debugged when it wedges,
    /// which is the whole complaint about a lock.
    pub fn being_written(&self) -> Vec<(PathBuf, Held)> {
        let now = rook_store::now_unix();
        self.writing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, by)| now.saturating_sub(by.held.since) < HELD_FOR_AT_MOST)
            .map(|(path, by)| (path.clone(), by.held))
            .collect()
    }

    /// Which files under the workspace were written since `since`, and whether
    /// the walk saw the whole of it.
    ///
    /// mtime rather than content, because there is nothing to compare against:
    /// a command declares no paths, so no checkpoint holds what its files were
    /// before it ran. That makes the honest question the cheap one — was this
    /// written — and the honest word for the answer "written" rather than
    /// "changed": a command that rewrites a file with the same bytes is in this
    /// list, and a file that changed is never missing from it.
    ///
    /// The second half of the answer is whether the walk finished. A list that
    /// stopped at its ceiling and did not say so is the wrong answer told
    /// confidently, which is the failure this exists to prevent.
    /// What the workspace looks like from the top, for a model that has just
    /// arrived.
    ///
    /// The first thing an agent does in an unfamiliar project is list the
    /// directory, then list two of the directories in it — three calls and
    /// three round trips for an answer that is the same every session and
    /// costs a walk here. Two levels deep, `.gitignore` respected and dotted
    /// entries left out, because `target/` is forty thousand entries of
    /// nothing worth reading.
    ///
    /// `None` for a workspace with nothing in it, which says nothing worth a
    /// paragraph.
    pub fn sketch(&self, most: usize) -> Option<String> {
        let mut entries: Vec<String> = ignore::WalkBuilder::new(&self.workspace)
            .max_depth(Some(2))
            .hidden(true)
            .git_ignore(true)
            // Honoured outside a repository too: the crate asks for a `.git`
            // before it trusts a `.gitignore`, and a workspace that is a
            // subdirectory of one, or not versioned at all, still means what
            // its ignore file says.
            .require_git(false)
            .git_global(false)
            .build()
            .flatten()
            .filter_map(|entry| {
                let relative = entry.path().strip_prefix(&self.workspace).ok()?;
                let shown = relative.to_string_lossy().replace('\\', "/");
                if shown.is_empty() {
                    return None;
                }
                Some(match entry.file_type().is_some_and(|t| t.is_dir()) {
                    true => format!("{shown}/"),
                    false => shown,
                })
            })
            .collect();
        if entries.is_empty() {
            return None;
        }
        entries.sort();
        let more = entries.len().saturating_sub(most);
        entries.truncate(most);
        // Not "two levels down", which a model read as *where the files are*:
        // it went looking for a file two directories deep, found it at the
        // root, and remarked on the discrepancy — steps spent on a sentence
        // about the listing rather than on the work.
        let mut sketch = format!("The workspace, listed to a depth of two:\n{}", entries.join("\n"));
        if more > 0 {
            sketch.push_str(&format!("\n[{more} more not shown — `list_dir` for the rest]"));
        }
        Some(sketch)
    }

    pub fn written_since(&self, since: std::time::SystemTime, limits: &CaptureLimits) -> (Vec<String>, bool) {
        let mut walker = ignore::WalkBuilder::new(&self.workspace);
        walker.hidden(false).git_ignore(limits.respect_ignore_files).git_global(false);
        let mut written = Vec::new();
        let mut seen = 0usize;
        for entry in walker.build().flatten() {
            let path = entry.path();
            if rook_contain::files::is_write_temporary(path) {
                continue;
            }
            let relative = path.strip_prefix(&self.workspace).unwrap_or(path).to_string_lossy();
            let relative = relative.replace('\\', "/");
            if limits.exclude.iter().any(|skip| relative.contains(skip.as_str())) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            seen += 1;
            if seen > limits.max_files {
                return (written, false);
            }
            if meta.modified().is_ok_and(|at| at >= since) {
                written.push(relative);
            }
        }
        (written, true)
    }

    /// Capture `paths` before something modifies them, and record it in the log.
    ///
    /// `limits` because the two callers are different sizes: one tool call
    /// touches a handful of paths, and a rewind's own checkpoint covers every
    /// path the session ever touched. Sized for the first, the second would
    /// refuse to protect a long session — which is when it matters most.
    pub fn checkpoint_paths(
        &self,
        session: u128,
        label: &str,
        paths: &[PathBuf],
        limits: &CaptureLimits,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        self.checkpoint_record(session, label, paths, limits).map(|_| ())
    }

    pub(crate) fn checkpoint_record(
        &self,
        session: u128,
        label: &str,
        paths: &[PathBuf],
        limits: &CaptureLimits,
    ) -> Result<u64> {
        let (set, _) =
            fileset::capture_paths(&self.store, "checkpoint", label, &self.workspace, paths, limits)?;
        let seq = self.store.append_event(
            session,
            rook_store::NewEvent::new(
                EventKind::Checkpoint,
                rook_store::Kind::Snapshot,
                &serde_json::to_vec(&set)?,
            )
            .label(label),
        )?;
        Ok(seq)
    }

    pub fn log(&self, session: u128, kind: EventKind, label: &str, body: &str) -> Result<u64> {
        let body_kind = match kind {
            EventKind::ToolResult => rook_store::Kind::ToolResult,
            EventKind::SkillLoaded => rook_store::Kind::Skill,
            EventKind::Checkpoint => rook_store::Kind::Snapshot,
            _ => rook_store::Kind::Message,
        };
        let seq = self.store.append_event(
            session,
            rook_store::NewEvent::new(kind, body_kind, body.as_bytes()).label(label),
        )?;
        if kind == EventKind::Compaction {
            self.set_mark(COMPACTED, session, seq)?;
        }
        if kind == EventKind::Note && label == crate::extension_ui::LABEL {
            self.extension_changed.send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        Ok(seq)
    }

    /// Every server that will be connected: configured, plus the ones plugins
    /// bring, including disabled declarations for status. A plugin is a way of shipping a server, not a
    /// different kind of one, so nothing downstream distinguishes them.
    pub fn mcp_servers(&self) -> impl Iterator<Item = &rook_mcp::ServerConfig> {
        self.config.mcp.iter().chain(self.plugins.iter().flat_map(|p| p.mcp.iter()))
    }

    /// Connect every enabled MCP server and collect what they offer.
    ///
    /// Servers are connected concurrently and failures are collected rather than
    /// propagated: one misconfigured server must not stop the agent from
    /// starting with the tools that do work.
    pub async fn connect_mcp(&self) -> McpSession {
        let servers: Vec<_> = self.mcp_servers().map(|s| s.for_workspace(&self.workspace)).collect();
        McpSession::connect(&servers, &self.config.proxy.for_mcp(), self.config.mcp_connections).await
    }

    /// What this session is for, as the user stated it.
    ///
    /// Kept in the key-value table rather than on `SessionMeta`: that struct is
    /// stored with postcard, which is not self-describing, so adding a field to
    /// it makes every record already written unreadable.
    pub fn goal(&self, session: u128) -> Result<Option<String>> {
        Ok(self
            .store
            .kv_get(&format!("goal/{:032x}", session))?
            .and_then(|raw| String::from_utf8(raw).ok())
            .filter(|goal| !goal.trim().is_empty()))
    }

    /// The checklist the model keeps, when it is given one to keep.
    ///
    /// Beside the goal and stored the same way, for the same reason: session
    /// state that is not an event, so it survives compaction and costs the
    /// transcript nothing. Only [`crate::Config::agent`]'s `todo_tool` puts a
    /// tool in front of it — the default is a line in the prompt and no
    /// bookkeeping at all ([ADR-0010](../../docs/adr/0010-no-todo-tool.md)).
    pub fn plan(&self, session: u128) -> Result<Option<String>> {
        Ok(self
            .store
            .kv_get(&format!("plan/{:032x}", session))?
            .map(|v| String::from_utf8_lossy(&v).into_owned())
            .filter(|p| !p.trim().is_empty()))
    }

    pub fn set_plan(&self, session: u128, plan: &str) -> Result<()> {
        self.store.kv_set(&format!("plan/{:032x}", session), plan.trim().as_bytes())?;
        self.log(session, EventKind::Note, "plan", plan.trim())?;
        Ok(())
    }

    pub fn set_goal(&self, session: u128, goal: &str) -> Result<()> {
        self.store.kv_set(&format!("goal/{:032x}", session), goal.trim().as_bytes())?;
        self.log(session, EventKind::Note, "goal", goal.trim())?;
        Ok(())
    }

    /// Where the session's last compaction sits, and where a fork left its
    /// parent. Both are recoverable by reading the log; recorded here so that
    /// `session ls` and the start of every turn do not have to.
    ///
    /// In the key-value table for the reason `goal` is — see above.
    fn read_mark(&self, kind: &str, session: u128) -> Result<Option<u64>> {
        Ok(self
            .store
            .kv_get(&format!("{kind}/{session:032x}"))?
            .and_then(|raw| String::from_utf8(raw).ok())
            .and_then(|text| text.parse().ok()))
    }

    fn set_mark(&self, kind: &str, session: u128, seq: u64) -> Result<()> {
        self.store.kv_set(&format!("{kind}/{session:032x}"), seq.to_string().as_bytes())?;
        Ok(())
    }

    /// Whether this session has already been offered a language server it
    /// lacks. Once per session: an offer declined is not one to repeat every
    /// turn, and an install made needs no second.
    pub fn offered_server(&self, session: u128) -> Result<bool> {
        Ok(self.read_mark(OFFERED_SERVER, session)?.is_some())
    }

    pub fn note_offered_server(&self, session: u128) -> Result<()> {
        self.set_mark(OFFERED_SERVER, session, 1)
    }

    pub fn offered_update(&self, session: u128) -> Result<bool> {
        Ok(self.read_mark(OFFERED_UPDATE, session)?.is_some())
    }

    pub fn note_offered_update(&self, session: u128) -> Result<()> {
        self.set_mark(OFFERED_UPDATE, session, 1)
    }

    /// The parent event a forked session diverged at, if it was forked.
    pub fn forked_at(&self, session: u128) -> Result<Option<u64>> {
        self.read_mark(FORK_AT, session)
    }

    /// Sub-tasks this session handed out after `seq`, however deep they nest.
    ///
    /// A scan of the sessions, which is what a rewind can afford: it is asked
    /// for by hand, once, and the alternative is a list on the parent that has
    /// to be kept in step with the sessions themselves.
    pub(crate) fn delegated_after(&self, session: u128, seq: u64) -> Result<Vec<u128>> {
        let all = self.store.list_sessions()?;
        let mut found = Vec::new();
        let mut frontier = vec![session];
        while let Some(parent) = frontier.pop() {
            for child in
                all.iter().filter(|m| m.parent == Some(parent) && m.tags.iter().any(|t| t == "subtask"))
            {
                // The parent's own children are the ones that must be past the
                // rewind point; anything below them went with its parent.
                if parent != session || self.forked_at(child.id)?.is_none_or(|at| at >= seq) {
                    found.push(child.id);
                    frontier.push(child.id);
                }
            }
        }
        Ok(found)
    }

    // ---------------------------------------------------------------- memory

    /// The current memory, or an empty book if nothing has been remembered.
    pub fn memory(&self) -> Result<MemoryBook> {
        match self.store.get_ref(MEMORY_HEAD)? {
            Some(id) => MemoryBook::load(&self.store, &id),
            None => Ok(MemoryBook::default()),
        }
    }

    /// Save a new fact or a change to an existing one in a compatible scope.
    pub fn remember(&self, fact: Fact, note: Option<String>) -> Result<memory::Learned> {
        self.remember_fact(fact, note, false)
    }

    /// Keep a project editor's writes within this exact scope even after a concurrent update.
    pub fn remember_project_fact(&self, text: &str) -> Result<memory::Learned> {
        let fact = Fact::new(text, memory::Scope::Project(self.workspace.display().to_string()));
        self.remember_fact(fact, None, true)
    }

    fn remember_fact(&self, fact: Fact, note: Option<String>, exact: bool) -> Result<memory::Learned> {
        loop {
            let head = self.store.get_ref(MEMORY_HEAD)?;
            let mut book = match head {
                Some(id) => MemoryBook::load(&self.store, &id)?,
                None => MemoryBook::default(),
            };
            if exact
                && let Some(old) = book.get(&fact.id)
                && (old.scope != fact.scope || old.text != fact.text)
            {
                return Ok(memory::Learned::ScopedElsewhere(old.scope.clone()));
            }
            let learned = book.learn(fact.clone());
            if matches!(learned, memory::Learned::Unchanged | memory::Learned::ScopedElsewhere(_))
                || self.save_memory(&book, note.clone(), head)?
            {
                return Ok(learned);
            }
        }
    }

    pub fn forget(&self, id_or_text: &str, note: Option<String>) -> Result<Option<Fact>> {
        self.forget_fact(id_or_text, note, |_| true)
    }

    /// Remove a fact only if it is visible to the agent in this workspace.
    pub(crate) fn forget_in_workspace(&self, id_or_text: &str, note: Option<String>) -> Result<Option<Fact>> {
        let workspace = self.workspace.display().to_string();
        self.forget_fact(id_or_text, note, |fact| fact.scope.applies_in(&workspace))
    }

    /// Only remove a fact owned by this project, never a global or inherited note.
    pub fn forget_project_fact(&self, id: &str) -> Result<Option<Fact>> {
        let scope = memory::Scope::Project(self.workspace.display().to_string());
        self.forget_fact(id, None, |fact| fact.id == id && fact.scope == scope)
    }

    fn forget_fact(
        &self,
        id_or_text: &str,
        note: Option<String>,
        allowed: impl Fn(&Fact) -> bool,
    ) -> Result<Option<Fact>> {
        loop {
            let head = self.store.get_ref(MEMORY_HEAD)?;
            let mut book = match head {
                Some(id) => MemoryBook::load(&self.store, &id)?,
                None => MemoryBook::default(),
            };
            let removed = book.forget(id_or_text).filter(&allowed);
            if removed.is_none() || self.save_memory(&book, note.clone(), head)? {
                return Ok(removed);
            }
        }
    }

    /// Facts relevant to `query` that fit in `budget` tokens, scoped to this
    /// workspace.
    pub fn recall(&self, query: &str, budget: usize) -> Result<Vec<Fact>> {
        let book = self.memory()?;
        let workspace = self.workspace.display().to_string();
        Ok(memory::select(book.in_scope(&workspace), query, budget))
    }

    /// Facts matching `query`, scored, in this workspace's scope.
    ///
    /// Here rather than in the caller because three front ends ask it and the
    /// answer must not depend on which: `recall` answers a different question
    /// — what fits in a turn's budget — and reading one for the other is how
    /// `memory search` and the agent's own recall would drift apart.
    pub fn memory_search(&self, query: &str) -> Result<Vec<memory::Hit>> {
        let book = self.memory()?;
        let workspace = self.workspace.display().to_string();
        Ok(memory::search(book.in_scope(&workspace), query))
    }

    /// Facts that already say close to this one, in the workspace's scope.
    pub fn similar_facts(&self, text: &str) -> Result<Vec<Fact>> {
        let book = self.memory()?;
        let workspace = self.workspace.display().to_string();
        Ok(book
            .similar_to(text)
            .into_iter()
            .filter(|fact| fact.scope.applies_in(&workspace))
            .cloned()
            .collect())
    }

    /// The object a person named by its first few characters.
    ///
    /// Resolved here so a command means the same thing whether it opened the
    /// store itself or asked the daemon: a prefix is ambiguous against a
    /// particular store, and only the process holding it can say so.
    pub fn object_named(&self, prefix: &str) -> Result<ObjectId> {
        self.store.resolve_prefix(prefix)?.ok_or_else(|| {
            CoreError::Other(format!("no object matches {prefix:?} (or the prefix is ambiguous)"))
        })
    }

    pub fn memory_history(&self) -> Result<Vec<MemoryVersion>> {
        let mut out = Vec::new();
        for (reference, id) in self.store.list_refs(MEMORY_LOG)? {
            let book = MemoryBook::load(&self.store, &id)?;
            out.push(MemoryVersion {
                reference,
                object: id.to_hex(),
                updated_at: book.updated_at,
                facts: book.facts.len(),
                note: book.note.clone(),
            });
        }
        out.sort_by(|a, b| b.reference.cmp(&a.reference));
        Ok(out)
    }

    pub fn memory_diff(&self, a: &ObjectId, b: &ObjectId) -> Result<Vec<(memory::Change, Fact)>> {
        Ok(MemoryBook::load(&self.store, a)?.diff(&MemoryBook::load(&self.store, b)?))
    }

    /// What the agent learned and forgot since `since` — the answer to "what
    /// changed today", in the order it happened.
    ///
    /// Every recorded state in the window, folded in turn, rather than a diff of
    /// the two ends. A fact learned and forgotten between them cancels out of
    /// such a diff, and that is precisely the story being asked for: an agent
    /// deleting what it had just been told to remember looked, to this, like a
    /// day in which nothing happened.
    pub fn memory_since(&self, since: i64) -> Result<Vec<(memory::Change, Fact)>> {
        let mut history = self.memory_history()?;
        // `memory_history` is newest first, for a listing. This reads forwards
        // in time, and the baseline is the last state before the window opened.
        history.reverse();
        let baseline = history.iter().rposition(|v| v.updated_at <= since);
        let first = baseline.map(|i| i + 1).unwrap_or(0);

        let mut changes = Vec::new();
        let mut previous = baseline.map(|i| &history[i]);
        for version in &history[first..] {
            let to = ObjectId::from_hex(&version.object)
                .ok_or_else(|| CoreError::Other("corrupt memory history".into()))?;
            changes.extend(match previous {
                Some(from) => {
                    let from = ObjectId::from_hex(&from.object)
                        .ok_or_else(|| CoreError::Other("corrupt memory history".into()))?;
                    self.memory_diff(&from, &to)?
                }
                // Nothing was known before the window, so everything in the
                // first state inside it was learned inside it.
                None => MemoryBook::load(&self.store, &to)?
                    .facts
                    .into_iter()
                    .map(|f| (memory::Change::Learned, f))
                    .collect(),
            });
            previous = Some(version);
        }
        Ok(changes)
    }

    fn save_memory(
        &self,
        book: &MemoryBook,
        note: Option<String>,
        expected: Option<ObjectId>,
    ) -> Result<bool> {
        let mut book = book.clone();
        book.note = note;
        book.updated_at = rook_store::now_unix();
        let id = book.store(&self.store)?;
        Ok(self.store.compare_set_ref(
            MEMORY_HEAD,
            expected,
            &id,
            &format!("{MEMORY_LOG}{}", rook_store::history_key()),
        )?)
    }

    // ------------------------------------------------------------ maintenance

    pub fn stats(&self) -> Result<StoreStats> {
        Ok(self.store.stats()?)
    }

    /// Stored content, which is what a size cap can actually control. The redb
    /// file is not it: freed pages are reused rather than returned, so
    /// `index.redb` never shrinks and a cap on its size could never be met.
    pub fn content_bytes(&self) -> Result<u64> {
        Ok(self.store.stats()?.bytes_stored)
    }

    /// Prune to the retention policy, collect what that freed, and keep going
    /// until the size cap is met.
    ///
    /// The cap has to be enforced here rather than inside `prune`: bytes are
    /// only released by garbage collection, so nothing can tell whether it has
    /// been met until that has run.
    /// The collection `rook store gc` runs.
    ///
    /// Here rather than in the caller because the expander and the grace are
    /// what make a collection correct, and the command line was assembling its
    /// own: it took the library's ten-minute default and never the configured
    /// `gc_grace_secs`, so a store told to hold new objects for an hour
    /// collected them after ten minutes when a person asked rather than the
    /// timer.
    pub fn collect_garbage(&self, dry_run: bool) -> Result<rook_store::GcReport> {
        // First, for the reason `maintenance` gives: a manifest that will not
        // decode cannot be asked what it keeps alive, so the sweep behind it
        // would stop rather than sweep.
        let (undecodable, undecodable_bytes) = self.store.collect_undecodable(dry_run)?;
        let mut report = self.store.gc(&GcOptions {
            expand: Some(&fileset::gc_expander),
            dry_run,
            min_age_secs: self.config.storage.gc_grace_secs,
            ..Default::default()
        })?;
        report.undecodable = undecodable;
        report.undecodable_bytes = undecodable_bytes;
        Ok(report)
    }

    pub fn prune(&self, dry_run: bool) -> Result<rook_store::PruneReport> {
        Ok(self.store.prune(&self.retention_policy(), dry_run)?)
    }

    pub fn verify(&self) -> Result<Vec<(ObjectId, String)>> {
        Ok(self.store.verify()?)
    }

    pub fn train_dictionaries(&self) -> Result<Vec<(String, usize)>> {
        Ok(self.store.retrain_dictionaries(
            self.config.storage.train_dictionaries_after,
            self.config.storage.dictionary_bytes,
        )?)
    }

    /// A copy of a session's first `at` events, under a new id.
    /// Move a session to another workspace, deliberately.
    ///
    /// A session's turns run where it was started, which is what stops one
    /// project's audit being carried out inside another. That rule leaves a
    /// gap it has to answer for: a session started one directory too deep —
    /// `xVeil` for work that spans `veil`, `hidden-volume` and `xVeil`
    /// alongside it — is then refused every path it needs, forever, with no
    /// way out but starting again and losing the transcript. So there is a way
    /// out, and it is a command with a name rather than a side effect of
    /// connecting from somewhere else.
    ///
    /// Checkpoints record the root they were taken against, so the ones
    /// already written keep restoring where they came from. What moves is
    /// where the next turn runs.
    pub fn move_session(&self, session: u128, to: &std::path::Path) -> Result<rook_store::SessionMeta> {
        let home = to.canonicalize().map_err(|e| CoreError::Other(format!("{}: {e}", to.display())))?;
        if !home.is_dir() {
            return Err(CoreError::Other(format!("{} is not a directory", home.display())));
        }
        let moved = self.store.update_session(session, |meta| {
            meta.workspace = home.display().to_string();
        })?;
        if !moved {
            return Err(CoreError::Other("no such session".into()));
        }
        self.store.get_session(session)?.ok_or_else(|| CoreError::Other("no such session".into()))
    }

    pub fn fork_session(&self, session: u128, at: u64) -> Result<rook_store::SessionMeta> {
        let meta =
            self.store.get_session(session)?.ok_or_else(|| CoreError::Other("no such session".into()))?;
        // Fix the boundary before copying: a live parent may append between
        // this read and the store transaction, including beyond a future `at`.
        let at = at.min(meta.next_seq);
        let child = rook_store::new_session_id();
        let receipt = crate::execution::fork_receipt(self, session, child)?;
        let forked = self.store.fork_session_with(
            session,
            child,
            at,
            &format!("{} @{at}", meta.title),
            |tags| {
                tags.retain(|tag| !matches!(tag.as_str(), "subtask" | "rook:work" | "rook:execution"));
                if receipt.is_some() {
                    tags.push("rook:execution".into());
                }
            },
            receipt.as_ref().map(|(key, value)| (key.as_str(), value.as_slice())),
        )?;
        self.set_mark(FORK_AT, forked.id, at)?;
        crate::branches::inherit(self, session, forked.id, at)?;
        crate::results::inherit(self, session, forked.id)?;
        crate::phase_routing::inherit(self, session, forked.id, at)?;
        Ok(forked)
    }

    /// Returns how many events went with it.
    pub fn delete_session(&self, session: u128) -> Result<u64> {
        Ok(self.store.delete_session(session)?)
    }

    /// Explicit operator deletion with bounded, non-interactive observers.
    /// Retention and internal cleanup intentionally use the storage-only path.
    pub async fn delete_session_notifying(&self, session: u128) -> Result<u64> {
        if self.config.sandbox.network_policy.enabled
            && self.config.hooks.iter().any(|hook| hook.event == crate::hooks::Event::SessionDelete)
        {
            return Err(CoreError::Other(
                "session_delete hooks are unavailable under domain network policy; no session was deleted"
                    .into(),
            ));
        }
        let Some(events) = self.store.delete_session_if_present(session)? else {
            return Ok(0);
        };
        let event = crate::hooks::Event::SessionDelete;
        let (hooks, errors) = crate::hooks::Hooks::compile(&self.config.hooks);
        for error in errors {
            tracing::warn!("session deletion hook configuration: {error}");
        }
        if hooks.listens(event) {
            self.store.flush()?;
            hooks
                .run(
                    event,
                    "explicit",
                    &serde_json::json!({"event":"session_delete", "session":rook_store::format_session_id(session), "reason":"explicit", "events":events}),
                )
                .await;
        }
        Ok(events)
    }

    fn retention_policy(&self) -> rook_store::RetentionPolicy {
        let mut policy = self.config.storage.retention.clone();
        policy.protect_tags.push("rook:execution".into());
        policy.protect_tags.push("rook:work".into());
        policy
    }

    pub fn maintenance(&self, dry_run: bool) -> Result<MaintenanceReport> {
        let policy = self.retention_policy();
        // Before the collection, so the objects the dropped refs were holding
        // are collectable in the same pass rather than the next one.
        let history_dropped = match policy.max_history_entries {
            Some(keep) => self.trim_histories(keep, dry_run)?,
            None => 0,
        };
        // Kept copies of command output are files rather than objects, so the
        // store's own pruning never sees them — and a directory nothing empties
        // is the unbounded accumulator this codebase does not allow.
        let outputs_dropped = trim_outputs(&self.output_dir, self.config.sandbox.max_output_files, dry_run);
        let mut prune = self.store.prune(&policy, dry_run)?;
        // Before collection rather than after. These are reachable, so a sweep
        // never reaches them on its own — and a container among them would stop
        // the sweep outright, since reachability cannot be decided from a
        // manifest that will not decode. Removing them first also lets the
        // sweep take what they were the only thing naming.
        let (undecodable, undecodable_bytes) = self.store.collect_undecodable(dry_run)?;
        let grace = self.config.storage.gc_grace_secs;
        let mut gc = self.store.gc(&GcOptions {
            expand: Some(&fileset::gc_expander),
            dry_run,
            min_age_secs: grace,
            ..Default::default()
        })?;

        let cap = policy.max_total_bytes.unwrap_or(u64::MAX);
        let mut over_budget_by = self.content_bytes()?.saturating_sub(cap);

        if !dry_run {
            // Oldest first, in batches, re-measuring after each collection.
            // Deleting a fixed fraction and hoping was the previous behaviour,
            // and it deleted the newest sessions.
            for _ in 0..MAX_PRUNE_ROUNDS {
                if over_budget_by == 0 {
                    break;
                }
                let remaining = self.store.list_sessions()?.len();
                let batch = (remaining / 8).max(1);
                let oldest = self.store.oldest_unprotected(&policy, batch)?;
                if oldest.is_empty() {
                    break;
                }
                for id in oldest {
                    prune.sessions_deleted += 1;
                    prune.events_deleted += self.delete_session(id)?;
                }
                let round = self.store.gc(&GcOptions {
                    expand: Some(&fileset::gc_expander),
                    min_age_secs: grace,
                    ..Default::default()
                })?;
                gc.collected += round.collected;
                gc.bytes_freed += round.bytes_freed;
                over_budget_by = self.content_bytes()?.saturating_sub(cap);
                // Deleting the oldest sessions and freeing nothing means what
                // holds the cap is not sessions — a ref pins its objects, and
                // nothing here removes refs. Continuing would spend the rest of
                // the history on a cap it cannot reach, so it stops and says so
                // through `over_budget_by` instead.
                if round.bytes_freed == 0 {
                    tracing::warn!(
                        over_budget_by,
                        "still over the size cap after deleting the oldest sessions freed \
                         nothing; what is left is held by refs, which retention does not cover"
                    );
                    break;
                }
            }
        }

        let trained = if dry_run {
            Vec::new()
        } else {
            // Only the kinds that have none. A timer that retrains keeps a
            // dictionary per run for ever, and the ratio stopped moving after
            // the first one; `rook store train` is where a person asks for a
            // fresh one because what the store holds has changed shape.
            self.store.train_missing_dictionaries(
                self.config.storage.train_dictionaries_after,
                self.config.storage.dictionary_bytes,
            )?
        };
        Ok(MaintenanceReport {
            prune,
            gc,
            dictionaries_trained: trained,
            over_budget_by,
            history_dropped,
            outputs_dropped,
            undecodable,
            undecodable_bytes,
        })
    }

    /// Drop all but the newest `keep` entries of every history the agent appends
    /// to on its own.
    ///
    /// Three of them exist and they share a shape — `skill/<name>/h/<stamp>`,
    /// `memory/h/<stamp>`, `checkpoint/<name>/<stamp>` — so one rule covers all
    /// three. What it must not touch is `skill/<name>/v/<version>`, which is one
    /// ref per distinct version rather than an entry per write, and
    /// `memory/head`, which is the current state.
    ///
    /// The stamp is zero-padded, so the order `list_refs` returns is the order
    /// they were written and the newest are the tail.
    fn trim_histories(&self, keep: usize, dry_run: bool) -> Result<u64> {
        let mut by_group: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, _) in self.store.list_refs("")? {
            if let Some(group) = appended_history(&name) {
                by_group.entry(group.to_string()).or_default().push(name.clone());
            }
        }

        let mut dropped = 0;
        for (_, mut entries) in by_group {
            if entries.len() <= keep {
                continue;
            }
            entries.sort();
            let stale = entries.len() - keep;
            for name in entries.into_iter().take(stale) {
                dropped += 1;
                if !dry_run {
                    self.store.delete_ref(&name)?;
                }
            }
        }
        Ok(dropped)
    }
}

/// The history a ref belongs to, or `None` when it is not one.
fn appended_history(name: &str) -> Option<&str> {
    let (group, _stamp) = name.rsplit_once('/')?;
    let appended = group.starts_with("checkpoint/")
        || (group.starts_with("skill/") && group.ends_with("/h"))
        || group == "memory/h";
    appended.then_some(group)
}

/// A store that is still over its cap after this many rounds is being kept over
/// it by something a size policy cannot remove — protected sessions, or one
/// session larger than the whole budget.
const MAX_PRUNE_ROUNDS: usize = 16;

/// Result of restoring a captured version over a live directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rollback {
    pub restored: usize,
    /// Files present on disk that this capture does not contain. They were left
    /// alone; delete them by hand if the rollback should be exact.
    pub left_behind: Vec<String>,
    pub dir: PathBuf,
    /// The capture taken of what was there first. `None` when the skill was not
    /// on disk to begin with, which is the only case a rollback is not undoable.
    pub undo: Option<ObjectId>,
}

fn walk_files(root: &Path) -> Vec<PathBuf> {
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(false)
        .build()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.path().to_path_buf())
        .collect()
}

/// The answer to `rook skills why`: what was on offer, and what won.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkillWhy {
    pub environment: rook_skills::Environment,
    pub versions: Vec<SkillCandidate>,
    /// The one that applies, as `name@version [source]`.
    pub chosen: Option<String>,
    /// Why none does, when none does.
    pub why_not: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkillCandidate {
    pub id: String,
    pub source: String,
    /// Empty when this version applies here. Kept as the mismatch rather than
    /// its rendering, so a UI can lay it out and a person still reads the same
    /// sentence.
    pub mismatches: Vec<rook_skills::Mismatch>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryVersion {
    pub reference: String,
    pub object: String,
    pub updated_at: i64,
    pub facts: usize,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct KindUsage {
    pub events: u64,
    pub bytes: u64,
    pub tokens: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContextUsage {
    pub window: usize,
    pub usable: usize,
    pub compact_at: usize,
    /// Everything the session has ever logged.
    pub logged_tokens: usize,
    /// What a fresh turn would actually carry: checkpoints are storage, not context.
    pub live_tokens: usize,
    pub needs_compaction: bool,
    pub compactions: u32,
    /// The event a fresh turn starts replaying from — everything before it is
    /// represented by the last compaction's summary.
    pub replay_from: u64,
    /// The checkpoint itself may have been appended well after the span it summarizes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_event: Option<u64>,
    /// Estimated tokens in replaced history, replacement and duplicate reads folded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span_tokens: Option<[usize; 3]>,
    pub by_kind: Vec<(String, KindUsage)>,
    /// Catalog offered on the last recorded request attempt, if this Rook
    /// version saw one. It says nothing about the current filesystem or tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request: Option<crate::context::SavedRequestCatalog>,
    /// One completed main-conversation response; this is not total spend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_response: Option<crate::model_route::SavedReceipt>,
    /// Recorded estimates only, never a claim about complete session spend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_coverage: Option<crate::model_route::CostCoverage>,
    #[serde(default)]
    pub extension_ui: crate::extension_ui::State,
}

/// What a user typed where a session was wanted: an id, or `last` for the most
/// recent one in `workspace`.
///
/// `last` because an id is 26 characters of base32 that nobody remembers, and
/// the session you mean is almost always the one you were just in. Scoped to the
/// workspace: continuing a session from another project would carry its whole
/// conversation into this one.
///
/// Takes the listing rather than fetching it, so the rule is the same whether
/// the sessions came from the store or from a running daemon over HTTP.
pub fn session_named(spec: &str, workspace: &Path, sessions: &[SessionSummary]) -> Result<u128> {
    if !spec.eq_ignore_ascii_case("last") {
        return rook_store::parse_session_id(spec)
            .ok_or_else(|| CoreError::Other(format!("{spec:?} is neither a session id nor `last`")));
    }
    let here = workspace.display().to_string();
    let mine = || sessions.iter().filter(|s| s.meta.workspace == here);
    // The last conversation, which is not the same as the last session: a
    // window that opened and ran a slash command left an empty one behind, and
    // `last` then meant that — the one thing nobody could have meant by it.
    // An empty store still answers with the newest, so the message about
    // finding nothing is about the workspace and not about this rule.
    mine()
        .find(|s| s.meta.event_count > 0)
        .or_else(|| mine().next())
        .map(|s| s.meta.id)
        .ok_or_else(|| CoreError::Other(format!("no session has been started in {here} yet")))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionSummary {
    #[serde(flatten)]
    pub meta: SessionMeta,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// The event in the parent this session was forked at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_at: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rewind {
    pub session: String,
    pub parent: String,
    pub events_kept: u64,
    pub checkpoints_applied: usize,
    pub files_restored: usize,
    pub files_removed: usize,
    /// Paths captured as they were just before the restore wrote over them.
    pub files_kept: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkillVersionRecord {
    pub reference: String,
    pub object: String,
    pub version: String,
    pub captured_at: i64,
    pub files: usize,
    pub bytes: u64,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscriptEntry {
    /// Bookkeeping is retained in history but need not interrupt the conversation.
    /// Computed by the same note projection used by the native frontends.
    #[serde(default)]
    pub internal: bool,
    pub seq: u64,
    pub ts: i64,
    pub kind: String,
    pub label: String,
    pub object: String,
    pub bytes: u64,
    pub stored_bytes: u64,
    pub tokens_in: u32,
    pub tokens_out: u32,
    pub truncated: bool,
    pub body: String,
    /// For a tool call, what it was doing — `read src/main.rs` rather than
    /// `read_file`. Computed here rather than by each reader because the
    /// browser cannot compute it at all, and a session read back showed the
    /// name where watching it live showed the work. Empty for everything else.
    #[serde(default)]
    pub doing: String,
    /// Saved dispatch status and duration, when an attributable measurement
    /// is available. Absent on older daemon responses and unmeasured results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_measurement: Option<crate::transcript::ToolMeasurement>,
    /// Event number of the bounded saved change preview, if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_note: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_details: Option<crate::transcript::ToolDetails>,
    /// Attributed image companion; pixel data is read only on explicit request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_note: Option<u64>,
}

/// The note a capture carries when a skill arrived from a source, and the
/// thing `update_skills` reads to tell somebody else's skill from your own.
const INSTALLED_FROM: &str = "installed from ";
const UPDATED_FROM: &str = "updated from ";

/// The source named by a capture's note, if that capture is one `install` or
/// `update` made. Both spellings are kept because the history is read by
/// people: "installed from" and "updated from" say different things there,
/// and to this comparison they mean the same thing.
fn came_from_a_source(note: Option<&str>) -> Option<&str> {
    note.and_then(|n| n.strip_prefix(INSTALLED_FROM).or_else(|| n.strip_prefix(UPDATED_FROM)))
}

/// What refreshing one skill came to.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Refreshed {
    /// Nobody installed it: it was written here, and this command has no
    /// business with it.
    Yours,
    /// It came from a source, and the source has nothing by that name now.
    /// Left in place — a skill that stopped being published is still a skill
    /// somebody is using.
    Gone { source: String },
    /// The sources could not be read, so whether it moved is unknown. Left
    /// alone: a network hiccup must not read as a skill having been withdrawn.
    Unreachable { why: String },
    /// Already what the source offers.
    Current,
    /// Changed here since it last came from the source. Left alone, and said
    /// out loud: the edit is somebody's work, and an update that discards it
    /// destroys the reason they installed it.
    Edited { source: String, came_at: i64 },
    /// Replaced with what the source offers now, the previous content captured
    /// first so `rook skills rollback` can put it back.
    Updated { source: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MaintenanceReport {
    pub prune: PruneReport,
    pub gc: GcReport,
    pub dictionaries_trained: Vec<(String, usize)>,
    /// Stored bytes still above the cap once everything prunable is gone.
    pub over_budget_by: u64,
    /// History refs dropped past `max_history_entries`. Reported because each
    /// one was keeping an object alive against collection, and a store that
    /// suddenly has room should say why.
    #[serde(default)]
    pub history_dropped: u64,
    /// Kept copies of command output removed past `[sandbox] max_output_files`.
    #[serde(default)]
    pub outputs_dropped: u64,
    /// Objects removed because nothing can decode them any more.
    ///
    /// Reported rather than done quietly: it is the only part of maintenance
    /// that deletes something a live event still names, and the number is the
    /// size of a loss that already happened — not of one this caused.
    #[serde(default)]
    pub undecodable: u64,
    #[serde(default)]
    pub undecodable_bytes: u64,
}

/// Keep the newest `keep` files under the output directory and delete the rest.
///
/// Newest by name: the name is the nanosecond it was opened, zero-padded, so
/// sorting the names sorts them by age without asking the filesystem for times
/// it may not have.
fn trim_outputs(dir: &Path, keep: usize, dry_run: bool) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut names: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    if names.len() <= keep {
        return 0;
    }
    names.sort();
    let stale = names.len() - keep;
    let mut dropped = 0;
    for path in names.into_iter().take(stale) {
        if dry_run || std::fs::remove_file(&path).is_ok() {
            dropped += 1;
        }
    }
    dropped
}

/// A skill as the agent supplies it, before it is a file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AuthoredSkill {
    pub name: String,
    pub description: String,
    pub body: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    /// What the skill needs to apply, which is how a skill stays honest about
    /// being platform- or version-specific instead of misfiring elsewhere.
    #[serde(default)]
    pub requires: rook_skills::Requirements,
    /// Files to lay down beside `SKILL.md`, by relative path.
    ///
    /// A procedure often needs a tool that does not exist yet. Writing the
    /// script and the instructions for it together is what makes the skill
    /// repeatable — instructions describing a helper nobody has are not.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

impl AuthoredSkill {
    pub(crate) fn to_skill_md(&self) -> Result<String> {
        let manifest = rook_skills::SkillManifest {
            name: self.name.trim().to_string(),
            description: self.description.replace('\n', " "),
            version: "0.1.0".into(),
            keywords: self.keywords.clone(),
            requires: self.requires.clone(),
            license: None,
            allowed_tools: Vec::new(),
            variants: Vec::new(),
            supersedes: Vec::new(),
            extra: Default::default(),
        };
        Ok(manifest.to_skill_md(&self.body)?)
    }
}

/// A shebang is the author saying how the file is meant to be run, so it is
/// made runnable. Nothing else is: a template or a data file has no business
/// being executable.
#[cfg(unix)]
fn make_runnable(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;
    if contents.starts_with("#!") {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).ok();
    }
}

#[cfg(not(unix))]
fn make_runnable(_path: &Path, _contents: &str) {}

fn skill_template(name: &str, description: &str, env: &Environment) -> String {
    format!(
        "---\n\
         name: {name}\n\
         description: {description}\n\
         version: 0.1.0\n\
         keywords: []\n\
         # Everything below is optional. `requires` gates the whole skill;\n\
         # `variants` swaps only the body. Delete what you do not need.\n\
         requires:\n\
         \x20 os: [{os}]\n\
         \x20 # language:\n\
         \x20 #   rust: \">=1.85\"\n\
         \x20 # tool:\n\
         \x20 #   git: \">=2.30\"\n\
         # variants:\n\
         #   - when: {{ userland: [bsd] }}\n\
         #     body: variants/bsd.md\n\
         ---\n\n\
         # {name}\n\n\
         {description}\n\n\
         ## When to use this\n\n\
         Describe the trigger precisely — this is what the agent matches on.\n\n\
         ## Steps\n\n\
         1. ...\n",
        os = env.os,
    )
}

/// A turn in flight, as a file that outlives the process running it.
///
/// Removed by `Drop`, and that is the whole mechanism: `panic = "abort"` is set
/// for release, so unwinding never happens and `Drop` never runs when the
/// process aborts. A marker left behind therefore means exactly one thing —
/// this turn's process did not get to the end of it — and it is equally true of
/// a `kill`, which is the other way a turn ends with nothing written.
pub struct Running(std::path::PathBuf);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Running {
    /// Mark `session` as having a turn in flight. Failing to write the marker
    /// costs the explanation next time and nothing now, so it is not an error.
    pub fn marked(session: u128) -> Self {
        let path = paths::running_dir().join(format!("{session:032x}"));
        let _ = std::fs::create_dir_all(paths::running_dir());
        let _ =
            std::fs::write(&path, format!("pid {}\nsince {}\n", std::process::id(), rook_store::now_unix()));
        Self(path)
    }
}

/// Write into every session whose turn was still running when its process died.
///
/// The session is where a person looks, and it was the one place that said
/// nothing: a daemon aborted at 00:24 and the turn it was running stopped
/// mid-sentence with no note, no partial answer and no reason — the loop was
/// gone before it could write one. This is written by the next process to open
/// the store, which is the earliest anybody can say it.
fn say_what_interrupted(store: &Store, running: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(running) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let Ok(session) = u128::from_str_radix(name, 16) else { continue };
        let held = std::fs::read_to_string(&path).unwrap_or_default();
        // The pid, not the time it started: a unix stamp in prose is a number
        // nobody can read, and the time this stopped is the event above this
        // one. A pid is what ties the three records together — this note, the
        // lines it wrote in the log, and the crash report the operating system
        // files under that number.
        let pid = held
            .lines()
            .find_map(|line| line.strip_prefix("pid ").map(|n| n.trim().to_string()))
            .map(|pid| format!(" (pid {pid})"))
            .unwrap_or_default();
        let said = format!(
            "The process running this turn{pid} ended before the turn did — it was killed, or \
             it crashed. Nothing above this was written by the loop finishing; it stops where the \
             process stopped. What that process said last, a panic included, is at the end of \
             {}.",
            paths::logs_dir().join("rook.log").display()
        );
        let event = rook_store::NewEvent::new(
            rook_store::EventKind::Note,
            rook_store::Kind::Message,
            said.as_bytes(),
        )
        .label("interrupted");
        let _ = store.append_event(session, event);
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn a thousand steps deep stopped mid-sentence and its session said
    /// nothing about why, because the daemon aborted and the loop was gone
    /// before it could write a word. The next process to open the store is the
    /// earliest anybody can say so, and it is said where a person looks.
    #[test]
    fn a_turn_whose_process_died_says_so_in_its_own_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let session = rook_store::new_session_id();
        let meta = SessionMeta::new(session, "audit", "/tmp/ws".to_string(), rook_store::now_unix());
        store.create_session(&meta).unwrap();
        let running = dir.path().join("running");
        std::fs::create_dir_all(&running).unwrap();
        std::fs::write(running.join(format!("{session:032x}")), "pid 4242\nsince 1789000000\n").unwrap();

        say_what_interrupted(&store, &running);

        let events = store.events(session, 0, usize::MAX).unwrap();
        let note = events.last().expect("the session has the note");
        let said = String::from_utf8_lossy(&store.get(&note.record.body).unwrap()).to_string();
        assert_eq!(note.record.label, "interrupted", "labelled as what it is: {said}");
        assert!(said.contains("ended before the turn did"), "it says what happened: {said}");
        assert!(said.contains("pid 4242"), "and which process, to tie it to the log: {said}");
        assert!(said.contains("rook.log"), "and where the reason is: {said}");

        // Said once. The marker is gone, so opening the store again is silent.
        assert!(!running.join(format!("{session:032x}")).exists(), "the marker is spent");
        say_what_interrupted(&store, &running);
        assert_eq!(
            store.events(session, 0, usize::MAX).unwrap().len(),
            events.len(),
            "a second open must not repeat it"
        );
    }

    fn unprobed(dir: &Path) -> Rook {
        let (skills, _) = SkillIndex::discover(&[]);
        Rook {
            extension_changed: Arc::new(tokio::sync::watch::channel(0).0),
            store: Store::open(dir).unwrap().into(),
            config: Config::default(),
            env: OnceLock::new(),
            skills: skills.into(),
            workspace: dir.to_path_buf(),
            window_learned: Default::default(),
            browser: Default::default(),
            project_graph: Default::default(),
            execution_environments: Default::default(),
            skill_errors: Vec::new(),
            plugins: Vec::new(),
            output_dir: dir.join("output"),
            remote_agents: Default::default(),
            writing: Default::default(),
            touched: Default::default(),
        }
    }

    /// Detection spawns sixteen processes — `java -version` starts a JVM — and
    /// took longer than the whole of `session ls`, which never asks.
    #[test]
    fn nothing_that_ignores_skills_pays_for_probing_the_machine() {
        let dir = tempfile::tempdir().unwrap();
        let rook = unprobed(dir.path());

        let session = rook.start_session("no skills involved").unwrap();
        rook.set_goal(session, "prove the probes stay unspawned").unwrap();
        rook.sessions().unwrap();
        rook.stats().unwrap();
        rook.transcript(session, 0, 10, 100).unwrap();
        assert!(rook.env.get().is_none(), "the machine was probed for a command that ignores it");

        rook.catalog();
        assert!(rook.env.get().is_some(), "and probed once something has to be resolved against it");
    }
}
