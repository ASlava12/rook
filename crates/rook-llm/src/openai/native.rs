//! Optional local-server facts. Never load a model or trust its architectural
//! maximum as the context currently configured for an instance.
use super::OpenAiCompatible;
use crate::{CatalogLimits, Effort, LlmError, LocalContext, MetadataApi, ModelInfo, Result, catalog};
use serde::Deserialize;

pub(super) fn matches(api: MetadataApi, id: &str, wanted: &str) -> bool {
    api.matches_model("", id, wanted)
}

fn request(provider: &OpenAiCompatible, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
    let root = provider.config.base_url.trim_end_matches('/').trim_end_matches("/v1");
    let mut request = provider.http.request(method, format!("{root}{path}"));
    if let Some(key) = &provider.config.api_key {
        request = request.bearer_auth(key);
    }
    request
}

pub(super) async fn enrich(
    provider: &OpenAiCompatible,
    models: &mut [ModelInfo],
    limits: CatalogLimits,
    budget: &mut catalog::Budget,
) {
    if models.is_empty() {
        return;
    }
    match provider.config.metadata_api {
        MetadataApi::LmStudio => lm_studio(provider, models, limits, budget).await,
        MetadataApi::Ollama => ollama(provider, models, limits, budget).await,
        MetadataApi::Auto | MetadataApi::None | MetadataApi::LlamaCpp => {}
    }
}

pub(super) fn llama_cpp_context(
    meta: &serde_json::Value,
    status: &serde_json::Value,
    context_length: Option<usize>,
) -> (Option<usize>, Option<usize>, Option<bool>) {
    let tokens = |field| usize::try_from(meta.get(field)?.as_u64()?).ok().filter(|tokens| *tokens > 0);
    let slot = tokens("n_ctx");
    let trained = tokens("n_ctx_train").or(context_length.filter(|tokens| *tokens > 0));
    let loaded = match status.get("value").and_then(serde_json::Value::as_str) {
        Some("loaded" | "sleeping") => Some(true),
        Some("unloaded" | "loading" | "measuring" | "downloading" | "incomplete") => Some(false),
        None => slot.map(|_| true),
        _ => None,
    };
    (slot.filter(|_| loaded == Some(true)), trained, loaded)
}

// Google's protobuf envelope permits omitted empty models; native servers
// require an explicit list before absence can mean no models are loaded.
fn models_in<T: serde::de::DeserializeOwned>(text: &str, limit: usize) -> Option<Vec<T>> {
    #[derive(Deserialize)]
    struct Envelope {
        models: Option<serde::de::IgnoredAny>,
    }
    serde_json::from_str::<Envelope>(text).ok()?.models?;
    catalog::entries(text, "models", limit).ok()
}

#[derive(Deserialize)]
struct Instance {
    id: String,
    #[serde(default)]
    config: InstanceConfig,
}
#[derive(Default, Deserialize)]
struct InstanceConfig {
    #[serde(default)]
    context_length: Option<usize>,
}
#[derive(Default, Deserialize)]
struct Quantization {
    #[serde(default)]
    name: Option<String>,
}
#[derive(Default, Deserialize)]
struct Reasoning {
    #[serde(default)]
    allowed_options: Option<Vec<String>>,
}
#[derive(Default, Deserialize)]
struct Capabilities {
    #[serde(default)]
    vision: Option<bool>,
    #[serde(default)]
    trained_for_tool_use: Option<bool>,
    #[serde(default)]
    reasoning: Option<Reasoning>,
}
#[derive(Deserialize)]
struct LocalModel {
    key: String,
    #[serde(default)]
    loaded_instances: Option<Vec<Instance>>,
    #[serde(default)]
    max_context_length: Option<usize>,
    #[serde(default)]
    quantization: Option<Quantization>,
    #[serde(default)]
    capabilities: Option<Capabilities>,
}

async fn lm_studio(
    provider: &OpenAiCompatible,
    models: &mut [ModelInfo],
    limits: CatalogLimits,
    budget: &mut catalog::Budget,
) {
    let text = match budget
        .text(request(provider, reqwest::Method::GET, "/api/v1/models"), &provider.config.base_url)
        .await
    {
        Ok(text) => text,
        Err(crate::LlmError::Status { status: 404 | 405, .. }) => {
            lm_studio_v0(provider, models, limits, budget).await;
            return;
        }
        Err(_) => return,
    };
    let Some(entries) = models_in::<LocalModel>(&text, limits.bounded().max_models) else {
        return;
    };
    for entry in entries {
        let capabilities = entry.capabilities.unwrap_or_default();
        let options = capabilities.reasoning.as_ref().and_then(|r| r.allowed_options.as_ref());
        for model in models.iter_mut() {
            let instance = entry
                .loaded_instances
                .as_ref()
                .and_then(|instances| instances.iter().find(|instance| instance.id == model.id));
            if entry.key != model.id && instance.is_none() {
                continue;
            }
            // An instance alias identifies its own context. A model key may
            // route to any instance: use the minimum only if all are known.
            model.context_window = if let Some(instance) = instance {
                instance.config.context_length.filter(|window| *window > 0)
            } else {
                entry.loaded_instances.as_ref().filter(|instances| !instances.is_empty()).and_then(
                    |instances| {
                        instances
                            .iter()
                            .map(|i| i.config.context_length.filter(|w| *w > 0))
                            .try_fold(usize::MAX, |minimum, window| window.map(|w| minimum.min(w)))
                    },
                )
            };
            model.max_context_window = entry.max_context_length.filter(|window| *window > 0);
            model.loaded = entry.loaded_instances.as_ref().map(|instances| !instances.is_empty());
            model.quantization = entry.quantization.as_ref().and_then(|q| q.name.clone());
            model.capabilities.tools = capabilities.trained_for_tool_use.or(model.capabilities.tools);
            model.capabilities.image_input = capabilities.vision.or(model.capabilities.image_input);
            if let Some(options) = options {
                model.capabilities.reasoning = Some(options.iter().any(|option| option != "off"));
                model.capabilities.effort_levels = Some(
                    Effort::ALL
                        .into_iter()
                        .filter(|level| options.iter().any(|v| v == level.as_str()))
                        .collect(),
                );
            }
        }
    }
}

async fn lm_studio_v0(
    provider: &OpenAiCompatible,
    models: &mut [ModelInfo],
    limits: CatalogLimits,
    budget: &mut catalog::Budget,
) {
    #[derive(Deserialize)]
    struct Entry {
        id: String,
        #[serde(default)]
        loaded_context_length: Option<usize>,
        #[serde(default)]
        max_context_length: Option<usize>,
        #[serde(default)]
        state: Option<String>,
        #[serde(default)]
        quantization: Option<String>,
    }
    let Ok(text) = budget
        .text(request(provider, reqwest::Method::GET, "/api/v0/models"), &provider.config.base_url)
        .await
    else {
        return;
    };
    let Ok(entries) = catalog::entries::<Entry>(&text, "data", limits.bounded().max_models) else { return };
    for entry in entries {
        if let Some(model) = models.iter_mut().find(|model| model.id == entry.id) {
            model.context_window = if entry.state.as_deref() == Some("not-loaded") {
                None
            } else {
                entry.loaded_context_length.filter(|window| *window > 0)
            };
            model.max_context_window = entry.max_context_length.filter(|window| *window > 0);
            model.loaded = match entry.state.as_deref() {
                Some("loaded") => Some(true),
                Some("not-loaded") => Some(false),
                _ => model.context_window.map(|_| true),
            };
            model.quantization = entry.quantization;
        }
    }
}

#[derive(Default, Deserialize)]
struct Details {
    #[serde(default)]
    quantization_level: Option<String>,
}
#[derive(Deserialize)]
struct Show {
    #[serde(default)]
    capabilities: Option<Vec<String>>,
    #[serde(default)]
    thinking: Option<Thinking>,
    #[serde(default)]
    parameters: Option<String>,
    #[serde(default)]
    details: Option<Details>,
    #[serde(default)]
    model_info: serde_json::Value,
    #[serde(default)]
    remote_host: Option<String>,
}
#[derive(Deserialize)]
struct Thinking {
    #[serde(default)]
    values: Option<Vec<serde_json::Value>>,
}

impl Show {
    fn architectural_window(&self) -> Option<usize> {
        let architecture = self.model_info.get("general.architecture")?.as_str()?;
        let value = self.model_info.get(format!("{architecture}.context_length"))?.as_u64()?;
        usize::try_from(value).ok().filter(|window| *window > 0)
    }

    fn configured_window(&self) -> Option<usize> {
        self.parameters
            .as_deref()
            .into_iter()
            .flat_map(str::lines)
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                if parts.next()? != "num_ctx" {
                    return None;
                }
                parts.next()?.parse::<usize>().ok().filter(|window| *window > 0)
            })
            .min()
    }
}

async fn show_info(provider: &OpenAiCompatible, id: &str, budget: &mut catalog::Budget) -> Result<Show> {
    let req = request(provider, reqwest::Method::POST, "/api/show")
        .json(&serde_json::json!({"model":id,"verbose":false}));
    let text = budget.text(req, &provider.config.base_url).await?;
    serde_json::from_str(&text)
        .map_err(|error| LlmError::Decode(format!("invalid Ollama model details: {error}")))
}

async fn show(provider: &OpenAiCompatible, model: &mut ModelInfo, budget: &mut catalog::Budget) -> bool {
    let Ok(info) = show_info(provider, &model.id, budget).await else { return false };
    let configured = info.configured_window();
    model.max_context_window = info.architectural_window();
    if let Some(capabilities) = info.capabilities {
        let has = |name: &str| capabilities.iter().any(|value| value == name);
        model.capabilities.tools = Some(has("tools"));
        model.capabilities.image_input = Some(has("vision"));
        model.capabilities.reasoning = Some(has("thinking"));
    }
    if let Some(values) = info.thinking.and_then(|thinking| thinking.values) {
        model.capabilities.reasoning = model.capabilities.reasoning.or_else(|| {
            Some(values.iter().any(|value| {
                value.as_bool() == Some(true) || value.as_str().is_some_and(|level| level != "off")
            }))
        });
        model.capabilities.effort_levels = Some(
            Effort::ALL
                .into_iter()
                .filter(|level| values.iter().any(|value| value.as_str() == Some(level.as_str())))
                .collect(),
        );
    }
    model.quantization =
        info.details.and_then(|details| details.quantization_level).or(model.quantization.take());
    // A Modelfile's num_ctx is an actual configured default; the GGUF maximum
    // above is only a capacity. A running instance, read below, takes priority.
    model.context_window = configured.or(model.context_window);
    true
}

#[derive(Deserialize)]
struct Running {
    #[serde(default)]
    name: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    context_length: serde_json::Value,
}

async fn running_models(
    provider: &OpenAiCompatible,
    limits: CatalogLimits,
    budget: &mut catalog::Budget,
) -> Result<Vec<Running>> {
    let response =
        budget.text(request(provider, reqwest::Method::GET, "/api/ps"), &provider.config.base_url).await?;
    models_in(&response, limits.bounded().max_models)
        .ok_or_else(|| LlmError::Decode("invalid Ollama running model list".into()))
}

fn matching_runners<'a>(running: &'a [Running], id: &'a str) -> impl Iterator<Item = &'a Running> {
    running.iter().filter(move |entry| {
        matches(MetadataApi::Ollama, &entry.name, id) || matches(MetadataApi::Ollama, &entry.model, id)
    })
}

impl Running {
    fn window(&self) -> Option<usize> {
        usize::try_from(self.context_length.as_u64()?).ok().filter(|window| *window > 0)
    }
}

pub(super) async fn ollama_context(
    provider: &OpenAiCompatible,
    limits: CatalogLimits,
) -> Result<Option<LocalContext>> {
    let mut budget = catalog::Budget::new(limits);
    let running = running_models(provider, limits, &mut budget).await;
    if let Ok(running) = &running {
        let mut matches = matching_runners(running, &provider.model).peekable();
        if matches.peek().is_some() {
            return Ok(matches.filter_map(Running::window).min().map(LocalContext::Loaded));
        }
    } else if matches!(&running, Err(LlmError::Status { status: 401 | 403, .. })) {
        return running.map(|_| None);
    }
    match show_info(provider, &provider.model, &mut budget).await {
        Ok(info) => {
            if let Some(window) = info.configured_window() {
                return Ok(Some(LocalContext::Configured(window)));
            }
            let cloud = provider.model.ends_with(":cloud")
                || info.remote_host.as_deref().is_some_and(|host| !host.is_empty())
                || reqwest::Url::parse(&provider.config.base_url)
                    .is_ok_and(|url| url.host_str() == Some("ollama.com"));
            // Before allocation, use Ollama's smallest documented automatic
            // default, capped by the model's architecture when available.
            if running.is_ok() && !cloud {
                return Ok(info
                    .architectural_window()
                    .map(|window| LocalContext::Estimated(window.min(4096))));
            }
            Ok(None)
        }
        Err(error @ LlmError::Status { status: 401 | 403, .. }) => Err(error),
        Err(error) => Err(running.err().unwrap_or(error)),
    }
}

async fn ollama(
    provider: &OpenAiCompatible,
    models: &mut [ModelInfo],
    limits: CatalogLimits,
    budget: &mut catalog::Budget,
) {
    let selected = models.iter().position(|model| matches(MetadataApi::Ollama, &model.id, &provider.model));
    if let Some(index) = selected {
        show(provider, &mut models[index], budget).await;
    }
    let running = running_models(provider, limits, budget).await.ok();
    for (index, model) in models.iter_mut().enumerate() {
        if selected != Some(index) && !show(provider, model, budget).await {
            break;
        }
    }
    if let Some(running) = running {
        for model in models {
            let mut matching = matching_runners(&running, &model.id).peekable();
            let loaded = matching.peek().is_some();
            model.loaded = Some(loaded);
            if loaded {
                model.context_window = matching.filter_map(Running::window).min();
            }
        }
    }
}
