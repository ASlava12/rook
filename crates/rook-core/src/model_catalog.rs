//! Endpoint metadata cache. Offline reads never resolve credentials or build a
//! provider. Cached facts are observations with an age, never live reachability.
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rook_llm::{CatalogLimits, LlmError, MetadataApi, ModelInfo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Config, Vault};

const FILE: &str = "models-v1.json";
const LOCK: &str = "models-v1.lock";

mod runtime;
pub(crate) use runtime::Snapshot;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(flatten)]
    pub limits: CatalogLimits,
    pub cache_enabled: bool,
    pub cache_ttl_secs: u64,
    pub cache_max_entries: usize,
    pub learned_window_entries: usize,
    pub cache_max_bytes: usize,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            limits: CatalogLimits::default(),
            cache_enabled: true,
            cache_ttl_secs: 300,
            cache_max_entries: 16,
            learned_window_entries: 16,
            cache_max_bytes: 4 * 1024 * 1024,
        }
    }
}
impl Settings {
    fn bounded(self) -> Self {
        Self {
            limits: self.limits.bounded(),
            cache_enabled: self.cache_enabled,
            cache_ttl_secs: self.cache_ttl_secs.min(86400),
            cache_max_entries: self.cache_max_entries.clamp(1, 128),
            learned_window_entries: self.learned_window_entries.clamp(1, 128),
            cache_max_bytes: self.cache_max_bytes.clamp(4096, 16 * 1024 * 1024),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    PreferCache,
    Refresh,
    Offline,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Endpoint,
    Cache,
    StaleCache,
    Configuration,
}

#[derive(Debug, Serialize)]
pub struct Listing {
    pub models: Vec<ModelInfo>,
    pub origin: Origin,
    pub observed_at: Option<u64>,
    pub age_secs: Option<u64>,
    pub credentials_resolved: bool,
    pub notices: Vec<String>,
}
impl Listing {
    pub fn description(&self) -> String {
        match self.origin {
            Origin::Endpoint => "metadata: endpoint response".into(),
            Origin::Cache => format!("metadata: cache, observed {}s ago", self.age_secs.unwrap_or(0)),
            Origin::StaleCache => {
                format!("metadata: stale cache, observed {}s ago", self.age_secs.unwrap_or(0))
            }
            Origin::Configuration => "metadata: configuration only; endpoint capabilities are unknown".into(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    scope: String,
    credential: String,
    observed_at: u64,
    /// Old entries predate pagination and may contain only the first page.
    #[serde(default)]
    complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    probe_started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    loaded_window: Option<LoadedWindow>,
    /// JSON held as text so the outer record count and the chosen model count
    /// can both be enforced during decoding, without materializing other lists.
    models: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LoadedWindow {
    tokens: usize,
    observed_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    probe_started_at: Option<u64>,
}

impl LoadedWindow {
    fn latest(previous: Option<Self>, incoming: Option<Self>) -> Option<Self> {
        match (previous, incoming) {
            (Some(previous), Some(incoming)) => {
                let keep_previous = match (previous.probe_started_at, incoming.probe_started_at) {
                    (Some(previous), Some(incoming)) if previous != incoming => previous > incoming,
                    _ => previous.observed_at > incoming.observed_at,
                };
                Some(if keep_previous { previous } else { incoming })
            }
            _ => incoming.or(previous),
        }
    }
}

#[derive(Clone, Copy)]
struct LiveProbe<'a> {
    model: &'a str,
    metadata_api: MetadataApi,
    started_at: u64,
}

impl<'a> LiveProbe<'a> {
    fn start(model: &'a str, metadata_api: MetadataApi) -> Self {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let wall = u64::try_from(wall).unwrap_or(u64::MAX);
        // Wall time orders observations across providers and processes. Give
        // successive probes distinct stamps even on a coarse local clock.
        let next = |last: u64| wall.max(last.saturating_add(1));
        #[allow(deprecated, reason = "try_update requires Rust 1.95 and the workspace supports 1.90")]
        let previous = LAST
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| Some(next(last)))
            .unwrap_or_else(|last| last);
        Self { model, metadata_api, started_at: next(previous) }
    }

    fn window(self, models: &[ModelInfo], observed_at: u64) -> Option<LoadedWindow> {
        let tokens = models
            .iter()
            .filter(|model| self.metadata_api.matches_model("", &model.id, self.model))
            .filter_map(confirmed_window)
            .min()?;
        Some(LoadedWindow { tokens, observed_at, probe_started_at: Some(self.started_at) })
    }
}

impl Entry {
    fn fresh_loaded_window_for(
        &self,
        id: &str,
        metadata_api: MetadataApi,
        current: u64,
        settings: Settings,
    ) -> Option<LoadedWindow> {
        let legacy_tokens = if self.complete && self.loaded_window.is_none() {
            decode_cache(self, current, settings, true)
                .ok()?
                .models
                .into_iter()
                .filter(|model| metadata_api.matches_model("", &model.id, id))
                .filter_map(|model| confirmed_window(&model))
                .min()
        } else {
            None
        };
        self.fresh_loaded_window(legacy_tokens, current, settings)
    }

    fn fresh_loaded_window(
        &self,
        legacy_tokens: Option<usize>,
        current: u64,
        settings: Settings,
    ) -> Option<LoadedWindow> {
        // Older files stored the allocation only in the model's catalog row.
        self.loaded_window
            .or_else(|| {
                Some(LoadedWindow {
                    tokens: legacy_tokens?,
                    observed_at: self.observed_at,
                    probe_started_at: self.probe_started_at,
                })
            })
            .filter(|window| {
                window.tokens > 0
                    && window.observed_at <= current
                    && current - window.observed_at < settings.cache_ttl_secs
            })
    }
}

fn confirmed_window(model: &ModelInfo) -> Option<usize> {
    model.context_window.filter(|window| *window > 0 && model.loaded == Some(true))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Reads one selected endpoint. A failover's catalog must never be cached under
/// the preferred endpoint's identity. --recheck uses the separate live probe.
pub async fn discover(
    config: &Config,
    vault: &Vault,
    name: &str,
    mode: Mode,
    directory: &Path,
) -> rook_llm::Result<Listing> {
    let mut listing = discover_observed(config, vault, name, mode, directory).await?;
    if let Some(settings) = config.models.get(name.trim()).and_then(|source| source.reasoning.as_ref()) {
        for model in &mut listing.models {
            if model.id == crate::models::model_named(config, name) {
                settings.apply(&mut model.capabilities);
            }
        }
        listing.notices.push("reasoning capabilities include an explicit configured override; this is not an endpoint observation".into());
    }
    Ok(listing)
}

async fn discover_observed(
    config: &Config,
    vault: &Vault,
    name: &str,
    mode: Mode,
    directory: &Path,
) -> rook_llm::Result<Listing> {
    let settings = config.model_catalog.bounded();
    let scope = crate::models::catalog_scope(config, vault, name)?;
    let mut cached = if mode != Mode::Refresh && settings.cache_enabled {
        read(directory, settings)
            .ok()
            .and_then(|entries| entries.into_iter().find(|entry| entry.scope == scope && entry.complete))
    } else {
        None
    };
    let current = now();
    // Future timestamps cannot turn a clock rollback into an immortal cache.
    if cached.as_ref().is_some_and(|entry| entry.observed_at > current) {
        cached = None;
    }
    if mode == Mode::Offline {
        if let Some(entry) = cached
            && let Ok(listing) = from_cache(entry, current, settings, false)
        {
            return Ok(listing);
        }
        return Ok(Listing {
            models: vec![ModelInfo {
                id: crate::models::model_named(config, name),
                owned_by: None,
                context_window: config
                    .models
                    .get(name.trim())
                    .and_then(|m| m.context_window)
                    .or(config.agent.context_window),
                max_context_window: None,
                max_output_tokens: None,
                loaded: None,
                quantization: None,
                capabilities: Default::default(),
            }],
            origin: Origin::Configuration,
            observed_at: None,
            age_secs: None,
            credentials_resolved: false,
            notices: vec![
                "offline: no usable cached catalog; this is the configured model, not an endpoint listing"
                    .into(),
            ],
        });
    }
    let endpoint = crate::models::endpoint_for(config, vault, name)?
        .map(Ok)
        .unwrap_or_else(|| rook_llm::endpoint_from_spec(name, config.agent.context_window))?;
    let credential = credential(&scope, &endpoint);
    let model = endpoint.model.clone();
    let metadata_api = endpoint.metadata_api.resolved(&endpoint.name);
    // Constructing the provider checks endpoint/key transport policy even when
    // a fresh cache exists. Resolving a different account invalidates the entry.
    let provider = rook_llm::from_endpoints_with(
        vec![endpoint],
        config.agent.stream_idle(),
        rook_llm::Prefer::AsConfigured,
    )?;
    cached = cached.filter(|entry| entry.credential == credential);
    if mode == Mode::PreferCache
        && cached
            .as_ref()
            .is_some_and(|entry| current.saturating_sub(entry.observed_at) < settings.cache_ttl_secs)
        && let Some(entry) = cached.as_ref()
        && let Ok(listing) = decode_cache(entry, current, settings, true)
    {
        return Ok(listing);
    }
    let live_probe = provider.live_context_window().then(|| LiveProbe::start(&model, metadata_api));
    match provider.models_with(settings.limits).await {
        Ok(models) => {
            let observed_at = now();
            let mut notices = Vec::new();
            if settings.cache_enabled
                && let Err(error) =
                    remember(directory, settings, &scope, &credential, observed_at, &models, live_probe)
            {
                notices.push(format!("metadata was fetched but could not be cached ({})", error.kind()));
            }
            Ok(Listing {
                models,
                origin: Origin::Endpoint,
                observed_at: Some(observed_at),
                age_secs: Some(0),
                credentials_resolved: true,
                notices,
            })
        }
        Err(error) => {
            let unavailable = matches!(
                error.terminal_cause(),
                LlmError::Unreachable { .. }
                    | LlmError::Stalled { .. }
                    | LlmError::Status { status: 429 | 500..=599, .. }
            );
            if mode == Mode::PreferCache
                && unavailable
                && let Some(entry) = cached
                && let Ok(mut listing) = from_cache(entry, now(), settings, true)
            {
                listing.origin = Origin::StaleCache;
                listing.notices.push("endpoint unavailable; showing cached observations. Use --refresh to see the connection error".into());
                return Ok(listing);
            }
            Err(error)
        }
    }
}

fn credential(scope: &str, endpoint: &rook_llm::Endpoint) -> String {
    let mut digest = Sha256::new();
    digest.update(scope.as_bytes());
    digest.update(endpoint.key.as_deref().unwrap_or_default().as_bytes());
    hex::encode(digest.finalize())
}

fn from_cache(
    entry: Entry,
    current: u64,
    settings: Settings,
    credentials_resolved: bool,
) -> rook_llm::Result<Listing> {
    decode_cache(&entry, current, settings, credentials_resolved)
}
fn decode_cache(
    entry: &Entry,
    current: u64,
    settings: Settings,
    credentials_resolved: bool,
) -> rook_llm::Result<Listing> {
    let models = rook_llm::catalog::entries(&entry.models, "data", settings.limits.max_models)?;
    let age = current.saturating_sub(entry.observed_at);
    Ok(Listing {
        models,
        origin: if age < settings.cache_ttl_secs { Origin::Cache } else { Origin::StaleCache },
        observed_at: Some(entry.observed_at),
        age_secs: Some(age),
        credentials_resolved,
        notices: if credentials_resolved {
            vec![]
        } else {
            vec!["offline: endpoint and current credentials were not checked".into()]
        },
    })
}

/// Read the bounded file once for the entire picker, even with many aliases.
/// A missing observation must never produce a synthetic advertised model.
pub(crate) fn offline_listings(
    config: &Config,
    vault: &Vault,
    directory: &Path,
) -> impl Fn(&str) -> rook_llm::Result<Option<Listing>> {
    let settings = config.model_catalog.bounded();
    let entries =
        if settings.cache_enabled { read(directory, settings).unwrap_or_default() } else { Vec::new() };
    let current = now();
    move |name| {
        let scope = crate::models::catalog_scope(config, vault, name)?;
        entries
            .iter()
            .find(|e| e.complete && e.scope == scope && e.observed_at <= current)
            .map(|e| decode_cache(e, current, settings, false))
            .transpose()
    }
}

fn read(directory: &Path, settings: Settings) -> io::Result<Vec<Entry>> {
    let text = rook_contain::files::read_text(directory, Path::new(FILE), settings.cache_max_bytes)?;
    rook_llm::catalog::entries(&text, "entries", settings.cache_max_entries).map_err(io::Error::other)
}

fn read_loaded_window(
    directory: &Path,
    settings: Settings,
    scope: &str,
    credential: &str,
    model: &str,
    metadata_api: MetadataApi,
    current: u64,
) -> Option<LoadedWindow> {
    // The catalog file is replaced atomically. Read the last published value
    // even when a different writer holds the separate update lock.
    read(directory, settings)
        .ok()?
        .into_iter()
        .find(|entry| {
            entry.scope == scope
                && entry.credential == credential
                && (entry.complete || entry.loaded_window.is_some())
                && entry.observed_at <= current
        })?
        .fresh_loaded_window_for(model, metadata_api, current, settings)
}

/// A bounded serializer does not first allocate an oversize JSON string and
/// check it afterward. The same cap covers escaped model names and metadata.
pub(crate) fn encode(value: &impl Serialize, maximum: usize) -> io::Result<Vec<u8>> {
    struct Buffer {
        bytes: Vec<u8>,
        maximum: usize,
    }
    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.maximum.saturating_sub(self.bytes.len()) {
                return Err(io::Error::other("model cache exceeds byte limit"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Buffer { bytes: Vec::new(), maximum };
    serde_json::to_writer(&mut buffer, value).map_err(io::Error::other)?;
    Ok(buffer.bytes)
}

// A concurrently spawned child may hold a duplicate until exec. Closing our
// descriptor alone leaves that lock alive, making the next local write look
// busy; release the lock explicitly on every return path.
struct CacheLock(std::fs::File);
impl Drop for CacheLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn remember(
    directory: &Path,
    settings: Settings,
    scope: &str,
    credential: &str,
    observed_at: u64,
    models: &[ModelInfo],
    live_probe: Option<LiveProbe<'_>>,
) -> io::Result<Option<LoadedWindow>> {
    if models.len() > settings.limits.max_models {
        return Err(io::Error::other("model cache exceeds model limit"));
    }
    let confirmed = live_probe.and_then(|probe| probe.window(models, observed_at));
    #[derive(Serialize)]
    struct Models<'a> {
        data: &'a [ModelInfo],
    }
    let models = String::from_utf8(encode(&Models { data: models }, settings.cache_max_bytes)?)
        .map_err(io::Error::other)?;
    save_observation(
        directory,
        settings,
        scope,
        credential,
        observed_at,
        Observation { models: Some(models), live_probe, confirmed },
    )
}

fn remember_window(
    directory: &Path,
    settings: Settings,
    scope: &str,
    credential: &str,
    probe: LiveProbe<'_>,
    window: LoadedWindow,
) -> io::Result<Option<LoadedWindow>> {
    save_observation(
        directory,
        settings,
        scope,
        credential,
        window.observed_at,
        Observation { models: None, live_probe: Some(probe), confirmed: Some(window) },
    )
}

struct Observation<'a> {
    models: Option<String>,
    live_probe: Option<LiveProbe<'a>>,
    confirmed: Option<LoadedWindow>,
}

fn save_observation(
    directory: &Path,
    settings: Settings,
    scope: &str,
    credential: &str,
    observed_at: u64,
    observation: Observation<'_>,
) -> io::Result<Option<LoadedWindow>> {
    let Observation { models, live_probe, confirmed } = observation;
    crate::paths::private_dir(directory)?;
    let lock = rook_contain::files::lock_file(directory, Path::new(LOCK))?;
    lock.try_lock().map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "model cache is being updated"))?;
    let _guard = CacheLock(lock);
    // No networking under the lock. Atomic replacement allows readers to keep
    // using the previous complete file, and a killed writer leaves it intact.
    let mut entries = read(directory, settings).unwrap_or_default();
    let previous = entries.iter().position(|entry| {
        entry.scope == scope
            && (entry.complete || entry.loaded_window.is_some())
            && entry.observed_at <= observed_at
    });
    let previous_window = previous.and_then(|index| {
        let probe = live_probe?;
        let previous = &entries[index];
        if previous.credential != credential {
            return None;
        }
        previous.fresh_loaded_window_for(probe.model, probe.metadata_api, observed_at, settings)
    });
    let loaded_window = LoadedWindow::latest(previous_window, confirmed);
    let probe_started_at = live_probe.map(|probe| probe.started_at);
    if let Some(index) = previous
        && entries[index].credential != credential
        && let Some(started_at) = probe_started_at
        && entries[index]
            .probe_started_at
            .into_iter()
            .chain(entries[index].loaded_window.and_then(|window| window.probe_started_at))
            .any(|saved| saved > started_at)
    {
        return Ok(loaded_window);
    }
    let update_window_only = previous.filter(|index| {
        let entry = &entries[*index];
        entry.credential == credential
            && (models.is_none()
                || entry
                    .probe_started_at
                    .zip(probe_started_at)
                    .is_some_and(|(saved, incoming)| saved > incoming))
    });
    if let Some(index) = update_window_only {
        let entry = &mut entries[index];
        if entry.loaded_window == loaded_window {
            return Ok(loaded_window);
        }
        // A runtime probe can publish its allocation without refreshing the
        // listing or invalidating its capability, pricing and output facts.
        entry.loaded_window = loaded_window;
    } else {
        entries.retain(|entry| entry.scope != scope && entry.observed_at <= observed_at);
        entries.sort_by_key(|entry| entry.observed_at);
        while entries.len() >= settings.cache_max_entries {
            entries.remove(0);
        }
        entries.push(Entry {
            scope: scope.into(),
            credential: credential.into(),
            observed_at,
            complete: models.is_some(),
            probe_started_at: probe_started_at.filter(|_| models.is_some()),
            loaded_window,
            models: models.unwrap_or_default(),
        });
    }
    #[derive(Serialize)]
    struct Entries<'a> {
        entries: &'a [Entry],
    }
    loop {
        match encode(&Entries { entries: &entries }, settings.cache_max_bytes) {
            Ok(bytes) => {
                rook_contain::files::write_private(directory, Path::new(FILE), &bytes)?;
                return Ok(loaded_window);
            }
            Err(error) if entries.len() <= 1 => return Err(error),
            Err(_) => {
                entries.remove(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn model(id: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            owned_by: None,
            context_window: None,
            max_context_window: None,
            max_output_tokens: None,
            loaded: None,
            quantization: None,
            capabilities: Default::default(),
        }
    }
    #[test]
    fn retaining_a_loaded_window_preserves_its_age_and_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings { cache_ttl_secs: 10, ..Default::default() };
        let loaded = ModelInfo { loaded: Some(true), context_window: Some(8192), ..model("one:latest") };
        let unloaded =
            ModelInfo { loaded: Some(false), max_context_window: Some(65536), ..model("one:latest") };
        let ollama = Some(LiveProbe { model: "one", metadata_api: MetadataApi::Ollama, started_at: 1 });
        // Simulate the old file format without the independent observation.
        remember(dir.path(), settings, "route", "account", 10, std::slice::from_ref(&loaded), None).unwrap();
        let read_window = |scope, credential, current| {
            read_loaded_window(dir.path(), settings, scope, credential, "one", MetadataApi::Ollama, current)
        };
        assert_eq!(read_window("route", "account", 11).unwrap().tokens, 8192);
        remember(dir.path(), settings, "route", "account", 12, std::slice::from_ref(&unloaded), ollama)
            .unwrap();
        remember(dir.path(), settings, "route", "account", 19, &[model("another")], ollama).unwrap();
        let entries = read(dir.path(), settings).unwrap();
        let cached = &entries[0];
        assert_eq!(cached.observed_at, 19);
        let window = cached.fresh_loaded_window(None, 19, settings).unwrap();
        assert_eq!((window.tokens, window.observed_at), (8192, 10));
        assert_eq!(read_window("route", "account", 19), Some(window));
        assert_eq!(read_window("route", "another-account", 19), None);
        assert_eq!(read_window("another-route", "account", 19), None);
        assert_eq!(read_window("route", "account", 20), None);
        assert!(cached.fresh_loaded_window(None, 20, settings).is_none());
        assert!(cached.fresh_loaded_window(None, 9, settings).is_none());
        remember(dir.path(), settings, "route", "account", 20, std::slice::from_ref(&unloaded), ollama)
            .unwrap();
        assert!(read(dir.path(), settings).unwrap()[0].loaded_window.is_none());

        remember(dir.path(), settings, "route", "account", 21, &[loaded], ollama).unwrap();
        remember(dir.path(), settings, "route", "new-account", 22, &[unloaded], ollama).unwrap();
        assert!(read(dir.path(), settings).unwrap()[0].loaded_window.is_none());
    }

    #[test]
    fn a_runtime_window_survives_independently_of_the_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings { cache_ttl_secs: 10, ..Default::default() };
        let probe = |started_at| LiveProbe { model: "one", metadata_api: MetadataApi::Ollama, started_at };
        let publish = |credential, tokens, observed_at, started_at| {
            let window = LoadedWindow { tokens, observed_at, probe_started_at: Some(started_at) };
            remember_window(dir.path(), settings, "route", credential, probe(started_at), window).unwrap()
        };
        let get_window = |credential, current| {
            read_loaded_window(dir.path(), settings, "route", credential, "one", MetadataApi::Ollama, current)
        };
        let first = publish("account", 4096, 10, 2);
        assert_eq!(get_window("account", 10), first);
        assert_eq!(get_window("other", 10), None);
        let entries = read(dir.path(), settings).unwrap();
        assert!(!entries[0].complete);
        assert!(entries[0].models.is_empty());

        let unloaded = ModelInfo {
            loaded: Some(false),
            max_output_tokens: Some(2048),
            max_context_window: Some(65536),
            ..model("one:latest")
        };
        remember(dir.path(), settings, "route", "account", 11, &[unloaded], Some(probe(1))).unwrap();
        assert_eq!(get_window("account", 11), first);
        let current = publish("account", 3072, 12, 3);
        assert_eq!(publish("account", 65536, 13, 1), current);
        publish("other", 1024, 14, 2);
        assert_eq!(get_window("other", 14), None);

        let entries = read(dir.path(), settings).unwrap();
        let listing = decode_cache(&entries[0], 14, settings, true).unwrap();
        assert!(entries[0].complete);
        assert_eq!(listing.observed_at, Some(11));
        assert_eq!(listing.models[0].loaded, Some(false));
        assert_eq!(listing.models[0].max_output_tokens, Some(2048));
        assert_eq!(get_window("account", 21), current);
        assert_eq!(get_window("account", 22), None);
    }

    #[test]
    fn a_delayed_confirmation_can_fill_a_missing_window_without_replacing_the_newer_listing() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::default();
        let loaded = ModelInfo { loaded: Some(true), context_window: Some(8192), ..model("one") };
        let unloaded = ModelInfo { loaded: Some(false), max_context_window: Some(65536), ..model("one") };
        let probe =
            |started_at| Some(LiveProbe { model: "one", metadata_api: MetadataApi::LmStudio, started_at });
        remember(dir.path(), settings, "route", "account", 10, &[unloaded], probe(2)).unwrap();
        let window =
            remember(dir.path(), settings, "route", "account", 11, &[loaded], probe(1)).unwrap().unwrap();
        assert_eq!(window.tokens, 8192);
        let entries = read(dir.path(), settings).unwrap();
        assert_eq!(entries[0].observed_at, 10);
        assert_eq!(entries[0].loaded_window, Some(window));
        let listing = decode_cache(&entries[0], 11, settings, true).unwrap();
        assert_eq!(listing.models[0].loaded, Some(false));
        assert_eq!(listing.models[0].context_window, None);
    }

    #[test]
    fn entry_and_byte_budgets_evict_old_observations_and_reject_one_oversize_entry() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings { cache_max_entries: 2, cache_max_bytes: 4096, ..Default::default() };
        for index in 0..4 {
            remember(
                dir.path(),
                settings,
                &index.to_string(),
                "credential-hash",
                index,
                &[model("one")],
                None,
            )
            .unwrap();
        }
        let entries = read(dir.path(), settings).unwrap();
        assert_eq!(entries.iter().map(|entry| entry.scope.as_str()).collect::<Vec<_>>(), ["2", "3"]);
        let before = std::fs::read(dir.path().join(FILE)).unwrap();
        assert!(
            remember(dir.path(), settings, "huge", "hash", 5, &[model(&"x".repeat(5000))], None).is_err()
        );
        assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), before);
        for index in 5..12 {
            remember(
                dir.path(),
                Settings { cache_max_entries: 128, ..settings },
                &index.to_string(),
                "hash",
                index,
                &[model(&"x".repeat(1800))],
                None,
            )
            .unwrap();
        }
        assert!(std::fs::metadata(dir.path().join(FILE)).unwrap().len() <= 4096);
        assert!(read(dir.path(), settings).unwrap().len() <= 2);
    }
    #[test]
    fn cache_read_refuses_oversize_files_and_too_many_entries_before_retaining_them() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings { cache_max_bytes: 4096, cache_max_entries: 1, ..Default::default() };
        std::fs::write(dir.path().join(FILE), " ".repeat(4097)).unwrap();
        assert!(read(dir.path(), settings).is_err());
        std::fs::write(dir.path().join(FILE), r#"{"entries":[{"scope":"1","credential":"h","observed_at":0,"models":"{}"},{"scope":"2","credential":"h","observed_at":0,"models":"{}"}]}"#).unwrap();
        assert!(read(dir.path(), settings).unwrap_err().to_string().contains("exceeds 1 models"));
    }
    #[test]
    fn a_busy_writer_does_not_block_or_corrupt_the_previous_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::default();
        remember(dir.path(), settings, "one", "hash", 1, &[model("one")], None).unwrap();
        let lock = rook_contain::files::lock_file(dir.path(), Path::new(LOCK)).unwrap();
        lock.try_lock().unwrap();
        assert!(remember(dir.path(), settings, "two", "hash", 2, &[model("two")], None).is_err());
        assert_eq!(read(dir.path(), settings).unwrap()[0].scope, "one");
        lock.unlock().unwrap();
        drop(lock);
        remember(dir.path(), settings, "two", "hash", 2, &[model("two")], None).unwrap();
        assert_eq!(read(dir.path(), settings).unwrap().len(), 2);
    }
    #[test]
    fn a_duplicate_handle_does_not_keep_a_finished_cache_update_locked() {
        let dir = tempfile::tempdir().unwrap();
        let file = rook_contain::files::lock_file(dir.path(), Path::new(LOCK)).unwrap();
        file.try_lock().unwrap();
        let duplicate = file.try_clone().unwrap();
        let guard = CacheLock(file);
        let next = rook_contain::files::lock_file(dir.path(), Path::new(LOCK)).unwrap();
        assert!(next.try_lock().is_err(), "fixture must hold the lock before release");
        drop(guard);
        next.try_lock().expect("the duplicate must not extend the writer's lifetime");
        next.unlock().unwrap();
        drop(duplicate);
    }
    #[cfg(unix)]
    #[test]
    fn cache_files_are_private_and_symlinks_cannot_read_or_overwrite_an_outside_file() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let path = outside.path().join("keep");
        std::fs::write(&path, "keep").unwrap();
        symlink(&path, dir.path().join(FILE)).unwrap();
        assert!(read(dir.path(), Settings::default()).is_err());
        assert!(remember(dir.path(), Settings::default(), "one", "hash", 1, &[model("one")], None).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        std::fs::write(dir.path().join(FILE), "old").unwrap();
        std::fs::set_permissions(dir.path().join(FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
        remember(dir.path(), Settings::default(), "one", "hash", 1, &[model("one")], None).unwrap();
        assert_eq!(std::fs::metadata(dir.path().join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
