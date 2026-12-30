//! Generation uses a fresh, credential-matched snapshot of catalog facts.
//!
//! Freeze prompt and tool capabilities for the provider lifetime. Local
//! allocations and reasoning controls can change when a model is reloaded.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rook_llm::{
    CatalogLimits, Effort, EffortUse, Endpoint, LlmError, LocalContext, MetadataApi, ModelCapabilities,
    ModelInfo, Provider, Request, Response, ResponseStream,
};

use super::{
    Entry, LiveProbe, LoadedWindow, Settings, confirmed_window, credential, decode_cache, now, read,
    read_loaded_window, remember, remember_window,
};
use crate::{Config, Vault};

pub(crate) struct Snapshot {
    settings: Settings,
    directory: PathBuf,
    current: u64,
    entries: Vec<Entry>,
}
impl Snapshot {
    pub fn new(config: &Config) -> Self {
        let settings = config.model_catalog.bounded();
        let directory = crate::paths::home().join("cache");
        let entries =
            if settings.cache_enabled { read(&directory, settings).unwrap_or_default() } else { Vec::new() };
        Self { settings, directory, current: now(), entries }
    }
    pub fn decorate(
        &self,
        config: &Config,
        vault: &Vault,
        endpoint: &Endpoint,
        inner: Box<dyn Provider>,
    ) -> Box<dyn Provider> {
        let Ok(scope) = crate::models::catalog_scope(config, vault, &endpoint.name) else { return inner };
        let credential = credential(&scope, endpoint);
        // Native local metadata is only used by these generation dialects.
        // A cloud source merely named "ollama" must still match exact ids.
        let metadata_api = match endpoint.api {
            rook_llm::Api::OpenAi | rook_llm::Api::Responses => {
                endpoint.metadata_api.resolved(&endpoint.name)
            }
            _ => MetadataApi::None,
        };
        let (mut observed, cached_window) = self
            .entries
            .iter()
            .find(|entry| {
                entry.scope == scope
                    && entry.credential == credential
                    && (entry.complete || entry.loaded_window.is_some())
                    && entry.observed_at <= self.current
            })
            .map(|entry| {
                let observed =
                    if entry.complete && self.current - entry.observed_at < self.settings.cache_ttl_secs {
                        decode_cache(entry, self.current, self.settings, true).ok().and_then(|listing| {
                            listing.models.into_iter().find(|model| {
                                metadata_api.matches_model(&endpoint.name, &model.id, &endpoint.model)
                            })
                        })
                    } else {
                        None
                    };
                let cached_window = if inner.live_context_window() {
                    entry.fresh_loaded_window(
                        observed.as_ref().and_then(confirmed_window),
                        self.current,
                        self.settings,
                    )
                } else {
                    None
                };
                (observed, cached_window)
            })
            .unwrap_or_default();
        // Normalize once before reuse in generation and effort-control lookup.
        if let Some(levels) = observed.as_mut().and_then(|model| model.capabilities.effort_levels.as_mut()) {
            *levels = Effort::ALL.into_iter().filter(|level| levels.contains(level)).collect();
        }
        Box::new(Observed {
            inner,
            observed,
            live: Mutex::new(LiveState { window: cached_window, ..Default::default() }),
            settings: self.settings,
            directory: self.directory.clone(),
            scope,
            credential,
            model: endpoint.model.clone(),
            metadata_api,
            reasoning_override: config.models.get(&endpoint.name).and_then(|source| source.reasoning.clone()),
        })
    }
}

#[derive(Default)]
struct LiveState {
    window: Option<LoadedWindow>,
    reasoning: Option<bool>,
    levels: Option<Vec<Effort>>,
}

impl LiveState {
    fn retain(&mut self, candidate: Option<LoadedWindow>, facts: Option<&ModelCapabilities>) -> bool {
        let next = LoadedWindow::latest(self.window, candidate);
        if next != self.window {
            *self = Self { window: next, ..Default::default() };
        }
        // A cache read can publish the same probe before its listing arrives.
        if candidate == next
            && candidate.is_some()
            && let Some(facts) = facts
        {
            self.reasoning = facts.reasoning;
            self.levels = facts.effort_levels.clone();
        }
        self.window.is_some()
    }

    fn apply(&self, facts: &mut ModelCapabilities) {
        if let Some(reasoning) = self.reasoning {
            facts.reasoning = Some(reasoning);
        }
        if let Some(levels) = &self.levels {
            facts.effort_levels = Some(levels.clone());
        }
    }
}

struct Observed {
    inner: Box<dyn Provider>,
    observed: Option<ModelInfo>,
    live: Mutex<LiveState>,
    settings: Settings,
    directory: PathBuf,
    scope: String,
    credential: String,
    model: String,
    metadata_api: MetadataApi,
    reasoning_override: Option<rook_llm::reasoning::Override>,
}

impl Observed {
    async fn discover_ollama_window(&self, limits: CatalogLimits) -> rook_llm::Result<Option<usize>> {
        let probe = LiveProbe::start(&self.model, self.metadata_api);
        let observed = self.inner.probe_local_context(limits).await;
        if let Ok(Some(LocalContext::Loaded(tokens))) = observed {
            let window =
                LoadedWindow { tokens, observed_at: now(), probe_started_at: Some(probe.started_at) };
            let published = if self.settings.cache_enabled {
                match remember_window(
                    &self.directory,
                    self.settings,
                    &self.scope,
                    &self.credential,
                    probe,
                    window,
                ) {
                    Ok(published) => published,
                    Err(error) => {
                        tracing::debug!(kind=?error.kind(), "running model window could not be cached");
                        self.cached_loaded_window()
                    }
                }
            } else {
                None
            };
            self.retain_loaded_window(LoadedWindow::latest(Some(window), published));
            return Ok(self.known_context_window());
        }
        let retained = self.retain_loaded_window(self.cached_loaded_window());
        if let Ok(Some(LocalContext::Configured(window))) = observed {
            // An unloaded model can return with a smaller Modelfile default.
            return Ok(Some(self.known_context_window().map_or(window, |known| known.min(window))));
        }
        if let Ok(Some(LocalContext::Estimated(window))) = observed {
            // An estimate only fills the gap before an operator setting or
            // a confirmed allocation can supply the request budget.
            return Ok(Some(
                self.known_context_window().unwrap_or_else(|| window.min(self.inner.context_window())),
            ));
        }
        if retained {
            return Ok(self.known_context_window());
        }
        observed.map(|_| None)
    }

    fn cached_loaded_window(&self) -> Option<LoadedWindow> {
        if !self.settings.cache_enabled {
            return None;
        }
        read_loaded_window(
            &self.directory,
            self.settings,
            &self.scope,
            &self.credential,
            &self.model,
            self.metadata_api,
            now(),
        )
    }

    fn retain_loaded_window(&self, candidate: Option<LoadedWindow>) -> bool {
        self.live.lock().unwrap_or_else(|error| error.into_inner()).retain(candidate, None)
    }

    fn record_models(&self, models: &[ModelInfo], live_probe: Option<LiveProbe<'_>>, observed_at: u64) {
        let received = live_probe.and_then(|probe| probe.window(models, observed_at));
        let retained = if self.settings.cache_enabled {
            match remember(
                &self.directory,
                self.settings,
                &self.scope,
                &self.credential,
                observed_at,
                models,
                live_probe,
            ) {
                Ok(retained) => retained,
                Err(error) => {
                    tracing::debug!(kind=?error.kind(),"model observations could not be cached");
                    live_probe.and_then(|_| self.cached_loaded_window())
                }
            }
        } else {
            None
        };
        let candidate = LoadedWindow::latest(received, retained);
        if let Some(window) = candidate {
            let facts = models
                .iter()
                .find(|model| {
                    Some(window) == received
                        && self.metadata_api.matches_model(self.id(), &model.id, &self.model)
                        && confirmed_window(model) == Some(window.tokens)
                })
                .map(|model| &model.capabilities);
            self.live.lock().unwrap_or_else(|error| error.into_inner()).retain(candidate, facts);
        }
    }

    fn capabilities(&self) -> ModelCapabilities {
        let mut facts = self.observed.as_ref().map(|model| model.capabilities.clone()).unwrap_or_default();
        if self.live_context_window() {
            self.live.lock().unwrap_or_else(|error| error.into_inner()).apply(&mut facts);
        }
        if let Some(overrides) = &self.reasoning_override {
            overrides.apply(&mut facts);
        }
        facts
    }

    fn mapped_effort(&self, effort: Effort) -> EffortUse {
        match &self.reasoning_override {
            Some(overrides) if overrides.control.is_some() || overrides.supported == Some(false) => {
                overrides.effort_use(effort)
            }
            _ => self.inner.effort_use(effort),
        }
    }

    fn selected_effort(&self, requested: Effort) -> Option<Effort> {
        self.select_from(requested, &self.capabilities())
    }

    fn select_from(&self, requested: Effort, facts: &ModelCapabilities) -> Option<Effort> {
        if facts.reasoning == Some(false) {
            return None;
        }
        let Some(allowed) = &facts.effort_levels else { return Some(requested) };
        // Intersect metadata with the dialect's known wire mapping. A catalog
        // flag cannot teach a client an unknown provider-specific parameter.
        let candidates: Vec<_> = Effort::ALL
            .into_iter()
            .filter_map(|effort| match self.mapped_effort(effort) {
                EffortUse::Parameter { value, .. } => {
                    let applied = Effort::parse(&value).unwrap_or(effort);
                    allowed.contains(&applied).then_some((effort, applied))
                }
                EffortUse::CustomParameter { .. } => allowed.contains(&effort).then_some((effort, effort)),
                _ => None,
            })
            .collect();
        let rank = |level: Effort| Effort::ALL.iter().position(|entry| *entry == level).unwrap_or(0);
        candidates
            .iter()
            .filter(|(_, applied)| rank(*applied) <= rank(requested))
            .max_by_key(|(_, applied)| rank(*applied))
            .or_else(|| candidates.iter().min_by_key(|(_, applied)| rank(*applied)))
            .map(|(effort, _)| *effort)
    }

    fn request(&self, mut request: Request) -> rook_llm::Result<Request> {
        let facts = self.capabilities();
        if facts.image_input == Some(false)
            && request.messages.iter().any(|message| !message.images.is_empty())
        {
            return Err(LlmError::Other(format!(
                "{}: cached model metadata reports no image input support; select an image-capable model",
                self.id()
            )));
        }
        if facts.tools == Some(false) && !request.tools.is_empty() {
            return Err(LlmError::Other(format!(
                "{}: cached model metadata reports no native tool support; use prompt-encoded tools",
                self.id()
            )));
        }
        if facts.tools == Some(false) {
            request.messages =
                rook_llm::Request::new(rook_llm::prompted::history(&request.messages)).messages;
        }
        request.effort = request.effort.and_then(|level| self.select_from(level, &facts));
        if request.effort.is_some()
            && let Some(overrides) = &self.reasoning_override
            && overrides.control == Some(rook_llm::reasoning::Control::GoogleBudget)
            && overrides
                .budget_min
                .unwrap_or(512)
                .saturating_add(rook_llm::reasoning::GOOGLE_VISIBLE_OUTPUT_RESERVE)
                > request.max_output_tokens
        {
            return Err(LlmError::Other(
                "configured thinking budget leaves no visible output room in this request".into(),
            ));
        }
        if let Some(window) = self.known_context_window() {
            request.context_limit = Some(request.context_limit.map_or(window, |limit| limit.min(window)));
        }
        request.model_capabilities = facts;
        Ok(request)
    }
}

#[async_trait]
impl Provider for Observed {
    fn visit_connection_secrets(&self, visitor: &mut dyn FnMut(&str)) {
        self.inner.visit_connection_secrets(visitor);
    }

    fn id(&self) -> &str {
        self.inner.id()
    }

    fn dispatch_identity(&self) -> Option<rook_llm::Dispatch> {
        self.inner.dispatch_identity()
    }
    fn context_window(&self) -> usize {
        self.known_context_window().unwrap_or_else(|| self.inner.context_window())
    }
    fn known_context_window(&self) -> Option<usize> {
        let configured = self.inner.known_context_window();
        if self.live_context_window() {
            let window = self.live.lock().unwrap_or_else(|error| error.into_inner()).window;
            configured.into_iter().chain(window.map(|window| window.tokens)).min()
        } else {
            configured.or_else(|| self.observed.as_ref()?.context_window.filter(|window| *window > 0))
        }
    }
    fn refresh_cached_context_window(&self) -> Option<usize> {
        if self.live_context_window() {
            self.retain_loaded_window(self.cached_loaded_window());
        }
        self.known_context_window()
    }
    fn model_output_limit(&self) -> Option<u32> {
        [self.inner.model_output_limit(), self.observed.as_ref().and_then(|model| model.max_output_tokens)]
            .into_iter()
            .flatten()
            .filter(|limit| *limit != 0)
            .min()
    }
    fn context_key(&self) -> Option<[u8; 32]> {
        self.inner.context_key()
    }
    fn context_is_explicit(&self) -> bool {
        self.inner.context_is_explicit()
    }

    fn live_context_window(&self) -> bool {
        self.inner.live_context_window()
    }
    fn supports_tools(&self) -> bool {
        self.inner.supports_tools()
            && self.observed.as_ref().and_then(|model| model.capabilities.tools) != Some(false)
    }

    fn image_input_support(&self) -> Option<bool> {
        self.observed.as_ref().and_then(|model| model.capabilities.image_input)
    }

    fn can_replay_reasoning(&self, messages: &[rook_llm::Message]) -> bool {
        self.inner.can_replay_reasoning(messages)
    }

    fn can_resume_reasoning(&self, messages: &[rook_llm::Message]) -> bool {
        self.inner.can_resume_reasoning(messages)
    }
    fn takes_effort(&self) -> bool {
        (self.reasoning_override.as_ref().is_some_and(|settings| settings.control.is_some())
            || self.inner.takes_effort())
            && Effort::ALL.into_iter().any(|level| self.selected_effort(level).is_some())
    }
    fn effort_use(&self, effort: Effort) -> EffortUse {
        match self.selected_effort(effort) {
            Some(level) => self.mapped_effort(level),
            None => EffortUse::Omitted {
                reason: "configuration/catalog offers no effort level supported by this dialect",
            },
        }
    }
    fn effort_use_for(&self, effort: Effort, request: &Request) -> EffortUse {
        self.effort_use_at_output_limit(effort, request.max_output_tokens)
    }

    fn effort_use_at_output_limit(&self, effort: Effort, output: u32) -> EffortUse {
        match (self.selected_effort(effort), &self.reasoning_override) {
            (Some(level), Some(settings)) if settings.control.is_some() => {
                settings.effort_use_for_output(level, output)
            }
            (Some(level), _) => self.inner.effort_use_at_output_limit(level, output),
            (None, _) => self.effort_use(effort),
        }
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }
    async fn complete(&self, request: Request) -> rook_llm::Result<Response> {
        self.inner.complete(self.request(request)?).await
    }

    async fn complete_with_metadata(&self, request: Request) -> rook_llm::Result<rook_llm::Completion> {
        self.inner.complete_with_metadata(self.request(request)?).await
    }

    async fn complete_observed(
        &self,
        request: Request,
        observer: Arc<dyn rook_llm::AttemptObserver>,
    ) -> rook_llm::Result<rook_llm::Completion> {
        self.inner.complete_observed(self.request(request)?, observer).await
    }

    async fn stream_observed(
        &self,
        request: Request,
        observer: Arc<dyn rook_llm::AttemptObserver>,
    ) -> rook_llm::Result<ResponseStream> {
        self.inner.stream_observed(self.request(request)?, observer).await
    }
    async fn stream(&self, request: Request) -> rook_llm::Result<ResponseStream> {
        self.inner.stream(self.request(request)?).await
    }
    async fn models(&self) -> rook_llm::Result<Vec<ModelInfo>> {
        self.models_with(self.settings.limits).await
    }
    async fn models_with(&self, limits: CatalogLimits) -> rook_llm::Result<Vec<ModelInfo>> {
        let live_probe = self.live_context_window().then(|| LiveProbe::start(&self.model, self.metadata_api));
        let models = self.inner.models_with(limits).await?;
        self.record_models(&models, live_probe, now());
        Ok(models)
    }
    async fn discover_context_window(&self, limits: CatalogLimits) -> rook_llm::Result<Option<usize>> {
        if self.metadata_api == MetadataApi::Ollama {
            return self.discover_ollama_window(limits).await;
        }
        let probe = self.live_context_window().then(|| LiveProbe::start(&self.model, self.metadata_api));
        if probe.is_none()
            && let Some(window) = self.known_context_window()
        {
            return Ok(Some(window));
        }
        let reply = self.inner.models_with(limits).await;
        let observed_at = now();
        if let Some(probe) = probe {
            if let Ok(models) = &reply
                && probe.window(models, observed_at).is_some()
            {
                self.record_models(models, Some(probe), observed_at);
                return Ok(self.known_context_window());
            }
            // This provider may predate a confirmation published by another turn.
            if self.retain_loaded_window(self.cached_loaded_window()) {
                return Ok(self.known_context_window());
            }
            if self.metadata_api != MetadataApi::LlamaCpp {
                return reply.map(|_| None);
            }
        }
        let models = reply?;
        if probe.is_none() {
            self.record_models(&models, None, observed_at);
        }
        Ok(models
            .iter()
            .find(|model| self.metadata_api.matches_model(self.id(), &model.id, &self.model))
            .and_then(|model| {
                model.context_window.or_else(|| model.llama_cpp_initial_ceiling(self.context_window()))
            })
            .filter(|window| *window > 0))
    }
    async fn reachable(&self) -> rook_llm::Result<()> {
        self.inner.reachable().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Probes {
        calls: AtomicUsize,
        first_started: tokio::sync::Notify,
        release_first: tokio::sync::Notify,
    }

    struct Local(Arc<Probes>);

    #[async_trait]
    impl Provider for Local {
        fn id(&self) -> &str {
            "desk"
        }
        fn context_window(&self) -> usize {
            32768
        }
        fn live_context_window(&self) -> bool {
            true
        }
        async fn complete(&self, _: Request) -> rook_llm::Result<Response> {
            panic!("this fixture only lists models")
        }
        async fn models_with(&self, _: CatalogLimits) -> rook_llm::Result<Vec<ModelInfo>> {
            let window = match self.0.calls.fetch_add(1, Ordering::Relaxed) {
                0 => {
                    self.0.first_started.notify_one();
                    self.0.release_first.notified().await;
                    32768
                }
                1 => 8192,
                2 => return Ok(Vec::new()),
                _ => return Err(LlmError::Other("fixture catalog unavailable".into())),
            };
            Ok(vec![ModelInfo {
                id: "one".into(),
                owned_by: None,
                loaded: Some(true),
                context_window: Some(window),
                max_context_window: None,
                max_output_tokens: None,
                quantization: None,
                capabilities: ModelCapabilities { reasoning: Some(window != 8192), ..Default::default() },
            }])
        }
    }

    #[tokio::test]
    async fn a_failover_deadline_keeps_a_smaller_window_published_during_the_stalled_probe() {
        use std::time::Duration;

        let config: Config = toml::from_str(
            r#"
[models.deadline-primary]
api = 'openai'
model = 'one'
url = 'http://127.0.0.1:1/v1'
context_window = 65536
[models.deadline-backup]
api = 'openai'
model = 'one'
url = 'http://127.0.0.1:2/v1'
metadata_api = 'lmstudio'
"#,
        )
        .unwrap();
        let vault = Vault::empty();
        let primary = crate::models::endpoint_for(&config, &vault, "deadline-primary").unwrap().unwrap();
        let backup = crate::models::endpoint_for(&config, &vault, "deadline-backup").unwrap().unwrap();
        let scope = crate::models::catalog_scope(&config, &vault, &backup.name).unwrap();
        let account = credential(&scope, &backup);

        for (window, expected) in [(8192, Some(8192)), (65536, None)] {
            let dir = tempfile::tempdir().unwrap();
            let settings = Settings::default();
            let snapshot =
                Snapshot { settings, directory: dir.path().into(), current: now(), entries: Vec::new() };
            let probes = Arc::new(Probes::default());
            let provider = rook_llm::from_endpoints_configured(
                vec![primary.clone(), backup.clone()],
                Duration::from_secs(3),
                rook_llm::Prefer::AsConfigured,
                |endpoint, inner| {
                    let inner: Box<dyn Provider> =
                        if endpoint.name == backup.name { Box::new(Local(probes.clone())) } else { inner };
                    snapshot.decorate(&config, &vault, endpoint, inner)
                },
            )
            .unwrap();
            assert_eq!(provider.context_window(), 32768);
            let publish = async {
                probes.first_started.notified().await;
                let model = ModelInfo {
                    id: backup.model.clone(),
                    owned_by: None,
                    context_window: Some(window),
                    max_context_window: None,
                    max_output_tokens: None,
                    loaded: Some(true),
                    quantization: None,
                    capabilities: Default::default(),
                };
                remember(
                    dir.path(),
                    settings,
                    &scope,
                    &account,
                    now(),
                    &[model],
                    Some(LiveProbe::start(&backup.model, MetadataApi::LmStudio)),
                )
                .unwrap();
            };
            let limits = CatalogLimits { timeout_secs: 1, ..CatalogLimits::default() };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(4), async {
                tokio::join!(provider.discover_context_window(limits), publish)
            })
            .await
            .unwrap();
            assert_eq!(result.unwrap(), expected, "published window {window}");
        }
    }

    #[tokio::test]
    async fn a_delayed_live_probe_cannot_replace_the_newer_window() {
        for (cache_enabled, busy) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let probes = Arc::new(Probes::default());
            let provider = || {
                Arc::new(Observed {
                    inner: Box::new(Local(probes.clone())),
                    observed: None,
                    live: Mutex::default(),
                    settings: Settings { cache_enabled, ..Settings::default() },
                    directory: dir.path().into(),
                    scope: "same-route".into(),
                    credential: "same-credential".into(),
                    model: "one".into(),
                    metadata_api: rook_llm::MetadataApi::LmStudio,
                    reasoning_override: None,
                })
            };
            let first = provider();
            let second = if cache_enabled { provider() } else { first.clone() };
            let missing = if cache_enabled { provider() } else { first.clone() };
            let unavailable = if cache_enabled { provider() } else { first.clone() };
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let waiting = first.clone();
                let earlier = tokio::spawn(async move {
                    waiting.discover_context_window(CatalogLimits::default()).await.unwrap()
                });
                probes.first_started.notified().await;
                assert_eq!(
                    second.discover_context_window(CatalogLimits::default()).await.unwrap(),
                    Some(8192)
                );
                let _writer = busy.then(|| {
                    let file =
                        rook_contain::files::lock_file(dir.path(), std::path::Path::new(super::super::LOCK))
                            .unwrap();
                    file.try_lock().unwrap();
                    super::super::CacheLock(file)
                });
                probes.release_first.notify_one();
                assert_eq!(
                    earlier.await.unwrap(),
                    Some(8192),
                    "stale probe; cache enabled = {cache_enabled}, writer busy = {busy}"
                );
                assert_eq!(first.known_context_window(), Some(8192));
                assert_eq!(second.capabilities().reasoning, Some(false));
                assert_ne!(first.capabilities().reasoning, Some(true));
                for (provider, catalog) in [(missing, "missing model"), (unavailable, "unavailable")] {
                    assert_eq!(
                        provider.discover_context_window(CatalogLimits::default()).await.unwrap(),
                        Some(8192),
                        "{catalog}; cache enabled = {cache_enabled}, writer busy = {busy}"
                    );
                    assert_eq!(provider.known_context_window(), Some(8192));
                }
                if cache_enabled {
                    let entries = read(dir.path(), first.settings).unwrap();
                    assert_eq!(entries[0].loaded_window.unwrap().tokens, 8192);
                    let listing = decode_cache(&entries[0], now(), first.settings, true).unwrap();
                    assert_eq!(listing.models[0].context_window, Some(8192));
                } else {
                    let error =
                        provider().discover_context_window(CatalogLimits::default()).await.unwrap_err();
                    assert_eq!(error.to_string(), "fixture catalog unavailable");
                }
            })
            .await
            .unwrap();
        }
    }
}
