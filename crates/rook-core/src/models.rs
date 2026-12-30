//! Which endpoint a model setting names.
//!
//! Every front end asks this same question — the CLI, the TUI, the daemon, the
//! editor bridge, and the agent loop for its summariser and its errands — and
//! each was calling `rook_llm::from_spec_with` with three arguments of its own.
//! One function now, so a name means the same thing everywhere and `[models]`
//! did not have to be wired into eleven places to be read in one.

use rook_llm::{Api, Endpoint, LlmError, Provider};

use crate::config::{Config, ModelSource};
use crate::secrets::Vault;

/// Explicit per-purpose chains. [] always disables fallback. In strict mode omission does too.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fallbacks {
    /// Ignore model priorities for purposes without an explicit chain.
    pub explicit_only: bool,
    pub main: Option<Vec<String>>,
    pub compaction: Option<Vec<String>>,
    pub errand: Option<Vec<String>>,
}
impl Fallbacks {
    /// Reuse a live turn provider only when its primary and fallback policy match.
    pub(crate) fn reuse_primary(&self, spec: &str, active: &str, chain: Option<&[String]>) -> bool {
        (spec.is_empty() || spec == active) && self.main.is_none() && chain.is_none()
    }

    fn effective<'a>(&self, chain: Option<&'a [String]>) -> Option<&'a [String]> {
        chain.or_else(|| self.explicit_only.then_some(&[][..]))
    }

    pub(crate) fn errors(&self, config: &Config) -> Vec<String> {
        let mut errors = Vec::new();
        for (purpose, chain) in
            [("main", &self.main), ("compaction", &self.compaction), ("errand", &self.errand)]
        {
            let Some(chain) = chain else { continue };
            let mut seen = std::collections::BTreeSet::new();
            if chain.len() > 16 {
                errors.push(format!("agent.fallbacks.{purpose}: at most 16 configured names"));
            }
            for name in chain.iter().take(17) {
                if name.is_empty()
                    || name.len() > 256
                    || !config.models.contains_key(name)
                    || !seen.insert(name)
                {
                    errors.push(format!(
                        "agent.fallbacks.{purpose}: names must be unique configured sources of 1..256 bytes"
                    ));
                }
            }
        }
        errors
    }
}

/// Build the provider a setting names.
///
/// A name in `[models]` wins. Anything else is the `provider/model` spelling
/// read from the environment, which is what every configuration written before
/// this table existed is — so nothing already working changes, and the two
/// spellings can sit side by side in one file.
pub fn provider_for(config: &Config, vault: &Vault, name: &str) -> Result<Box<dyn Provider>, LlmError> {
    let name = name.trim();
    validate_route(config, name)?;
    let inner =
        built(config, vault, name, rook_llm::Prefer::AsConfigured, config.agent.fallbacks.main.as_deref())?;
    // Retain provider/model spellings too. A display ID cannot reliably be
    // resolved back to the admitted route when an auxiliary chain is rebuilt.
    let target = config.models.get(name).map_or("", |s| s.implementation_model.as_str());
    Ok(Box::new(crate::phase_routing::Selected::new(name, target, inner)))
}

/// A single request for callers that manage their own generation budget.
/// Do not construct fallback sources or replay at a different endpoint.
pub fn single_attempt_provider(
    config: &Config,
    vault: &Vault,
    name: &str,
) -> Result<Box<dyn Provider>, LlmError> {
    validate_route(config, name)?;
    let endpoint = endpoints_with_chain(config, vault, name, Some(&[]))?.remove(0);
    let inner = rook_llm::endpoint_provider(endpoint.clone(), config.agent.stream_idle())?;
    let provider = crate::model_catalog::Snapshot::new(config).decorate(config, vault, &endpoint, inner);
    provider.visit_connection_secrets(&mut |value| vault.also_hide(value));
    Ok(provider)
}

fn validate_route(config: &Config, name: &str) -> Result<(), LlmError> {
    if let Some(source) = config.models.get(name) {
        crate::model_route::validate_prices(source)?;
        crate::phase_routing::validate_source(config, name, source)?;
        if let Some(target) = config.models.get(&source.implementation_model) {
            checked_address(config, &source.implementation_model, target)?;
        }
    }
    Ok(())
}

/// The same, for work that has no conversation to keep.
///
/// Ordinary turns keep their endpoint unless the user selects a phase policy;
/// moving part-way through throws away the cached prefix and hands the next
/// step to a model that did not write the last one. An errand has neither of
/// those to lose, and queueing it behind a turn on one endpoint while another
/// sits idle costs exactly the time this saves — so it goes to whichever has
/// room, and the configured order decides between equals.
pub fn errand_provider_for(
    config: &Config,
    vault: &Vault,
    name: &str,
) -> Result<Box<dyn Provider>, LlmError> {
    let inner = built(
        config,
        vault,
        name,
        rook_llm::Prefer::WhicheverIsFree,
        config.agent.fallbacks.errand.as_deref(),
    )?;
    Ok(Box::new(crate::phase_routing::Selected::new(name.trim(), "", inner)))
}

/// A named delegation was approved for one destination. Do not send its
/// inputs to the least busy endpoint or retry on a different route.
pub(crate) fn pinned_errand(
    config: &Config,
    vault: &Vault,
    name: &str,
) -> Result<Box<dyn Provider>, LlmError> {
    let inner = built(config, vault, name, rook_llm::Prefer::AsConfigured, Some(&[]))?;
    Ok(Box::new(crate::phase_routing::Selected::new(name, "", inner)))
}

pub(crate) fn compaction_provider_for(
    config: &Config,
    vault: &Vault,
    name: &str,
) -> Result<Box<dyn Provider>, LlmError> {
    validate_route(config, name)?;
    built(config, vault, name, rook_llm::Prefer::AsConfigured, config.agent.fallbacks.compaction.as_deref())
}

fn built(
    config: &Config,
    vault: &Vault,
    name: &str,
    prefer: rook_llm::Prefer,
    chain: Option<&[String]>,
) -> Result<Box<dyn Provider>, LlmError> {
    if let Some(error) = config.agent.fallbacks.errors(config).into_iter().next() {
        return Err(LlmError::Other(error));
    }
    let endpoints = endpoints_with_chain(config, vault, name, chain)?;
    let observations = crate::model_catalog::Snapshot::new(config);
    let provider = rook_llm::from_endpoints_configured(
        endpoints,
        config.agent.stream_idle(),
        prefer,
        |endpoint, provider| observations.decorate(config, vault, endpoint, provider),
    )?;
    // Shorthand endpoints resolve environment credentials below this layer.
    // Register the actual held values in this caller's vault too: auxiliary
    // routes do not construct another AgentLoop to perform that handoff.
    provider.visit_connection_secrets(&mut |value| vault.also_hide(value));
    Ok(provider)
}

/// Every endpoint worth trying for this setting, the one asked for first.
///
/// Then each source carrying a `priority`, in that order. A source without one
/// is not here: it is used when it is named and at no other time, so a paid
/// gateway does not quietly become what the agent reaches for when the machine
/// at home stops answering.
///
/// Ties break on the name so the list is the same on every build. It reaches
/// logs and, before long, a tool description, and an order that shuffles is an
/// order nobody can read twice.
pub fn endpoints_for(config: &Config, vault: &Vault, name: &str) -> Result<Vec<Endpoint>, LlmError> {
    endpoints_with_chain(config, vault, name, config.agent.fallbacks.main.as_deref())
}

fn endpoints_with_chain(
    config: &Config,
    vault: &Vault,
    name: &str,
    chain: Option<&[String]>,
) -> Result<Vec<Endpoint>, LlmError> {
    let asked = match endpoint_for(config, vault, name)? {
        Some(endpoint) => endpoint,
        None => {
            // A bare word is not a spec, and `split_spec` does not say so: it
            // reads `home-lmstudio` as an openai-compatible provider serving a
            // model of that name, which becomes whatever `ROOK_LLM_BASE_URL`
            // points at. That is how a mistyped source name became a request to
            // a paid gateway, with no error at all and a listing of the wrong
            // server's models to show for it.
            if !name.contains('/') && !config.models.is_empty() {
                return Err(LlmError::Other(format!(
                    "{name:?} is not one of the endpoints in `[models]`, and it is not a \
                     `provider/model` spec either. Configured: {}.",
                    named_sources(config)
                )));
            }
            rook_llm::endpoint_from_spec(name, config.agent.context_window)?
        }
    };

    if let Some(chain) = config.agent.fallbacks.effective(chain) {
        if chain.len() > 16 {
            return Err(LlmError::Other("fallback chain exceeds 16 sources".into()));
        }
        let mut endpoints = vec![asked];
        for name in chain {
            if endpoints.iter().any(|endpoint| endpoint.name == *name) {
                continue;
            }
            match endpoint_for(config, vault, name) {
                Ok(Some(endpoint)) => endpoints.push(endpoint),
                Ok(None) => {
                    return Err(LlmError::Other("fallback must name a configured model source".into()));
                }
                Err(error) => {
                    tracing::warn!("{name} is unavailable in this purpose's fallback chain: {error}")
                }
            }
        }
        return Ok(endpoints);
    }
    let mut after: Vec<(u32, &str)> = config
        .models
        .iter()
        .filter(|(named, _)| named.as_str() != asked.name)
        .filter_map(|(named, source)| source.priority.map(|order| (order, named.as_str())))
        .collect();
    after.sort_unstable();

    let mut endpoints = vec![asked];
    for (_, named) in after {
        match endpoint_for(config, vault, named) {
            Ok(Some(endpoint)) => endpoints.push(endpoint),
            Ok(None) => {}
            // Half a fallback is still better than none of the rest of them.
            Err(why) => tracing::warn!("`[models.{named}]` cannot be a fallback: {why}"),
        }
    }
    Ok(endpoints)
}

/// Endpoints the file describes that no source asks for.
///
/// Inert rather than wrong, and worth saying for the reason a config field
/// nothing reads is worth failing a build over: it looks like a working
/// address. The two ways to get one are a source deleted and its endpoint
/// left behind, and a `[models.<name>] endpoint` that does not quite spell
/// it — and the second is a typo the agent has already refused a turn over.
pub fn unpointed(config: &Config) -> Vec<String> {
    let asked: std::collections::BTreeSet<&str> =
        config.models.values().map(|source| source.endpoint.trim()).filter(|at| !at.is_empty()).collect();
    config.endpoints.keys().filter(|name| !asked.contains(name.as_str())).cloned().collect()
}

/// The configured names, for an error that can name them.
fn named_sources(config: &Config) -> String {
    match config.models.is_empty() {
        true => "none".to_string(),
        false => config.models.keys().cloned().collect::<Vec<_>>().join(", "),
    }
}

/// The provider `[agent] model` names, for a caller that has no vault of its
/// own.
///
/// Six front ends were spelling the same three arguments, and every one of them
/// would have had to learn `[models]` separately. Loading a vault here is a
/// small file read; a caller about to run a turn has one already and passes it
/// to [`provider_for`], because that is the vault whose redaction the key needs
/// to be in.
pub fn configured(config: &Config) -> Result<Box<dyn Provider>, LlmError> {
    chosen(config, None)
}

/// The same, for a session that has been switched to another endpoint.
///
/// `None` is the configured one, which is what every turn ran on before
/// anything could be switched — so a front end that does not offer the switch
/// passes it and behaves as it did.
pub fn chosen(config: &Config, named: Option<&str>) -> Result<Box<dyn Provider>, LlmError> {
    let vault = Vault::load().unwrap_or_else(|_| Vault::empty());
    provider_for(config, &vault, named.unwrap_or(&config.agent.model))
}

/// Whether a name can be run on, and why not where it cannot.
///
/// The same question `chosen` will ask when the turn starts, asked early so
/// that switching to a name with a typo in it says so at once rather than at
/// the top of the next turn — and asked through the same function, so there is
/// one answer to what a usable endpoint is.
pub fn usable(config: &Config, named: &str) -> Result<(), String> {
    validate_route(config, named.trim()).map_err(|why| why.to_string())?;
    let vault = Vault::load().unwrap_or_else(|_| Vault::empty());
    endpoints_for(config, &vault, named).map(|_| ()).map_err(|why| why.to_string())
}

/// The model a setting actually asks for, whatever spelling it used.
///
/// `rook_llm::split_spec` answered this while every setting was a
/// `provider/model` spec, and a configured name is not one: it reads
/// `home-lmstudio` as an openai-compatible provider serving a model of that
/// name. So `rook models` marked no row and then said the configured model was
/// not offered — about a model sitting in the list it had just printed.
pub fn model_named(config: &Config, name: &str) -> String {
    match config.models.get(name.trim()) {
        Some(source) => source.model.trim().to_string(),
        None => rook_llm::split_spec(name).1.to_string(),
    }
}

/// The endpoint a configured name describes, or `None` where the name is not
/// one of ours and belongs to the older spelling.
///
/// Separate from [`provider_for`] because `rook config check` wants the
/// endpoint without opening a connection: what it reports is whether the file
/// describes something reachable, and half of that is answerable without
/// asking anybody.
pub fn endpoint_for(config: &Config, vault: &Vault, name: &str) -> Result<Option<Endpoint>, LlmError> {
    let name = name.trim();
    let Some(source) = config.models.get(name) else { return Ok(None) };
    let (address, api) = checked_address(config, name, source)?;
    let at = &address.at;

    Ok(Some(Endpoint {
        name: name.to_string(),
        api,
        metadata_api: address.metadata_api,
        assumed_context_window: None,
        url: address.url.trim().to_string(),
        key: key_for(at, address.key, vault)?,
        model: source.model.trim().to_string(),
        // The source's own first: `[agent] context_window` is one number for
        // whatever the agent is pointed at, and a file naming three endpoints
        // has three different answers to give.
        context_window: source.context_window.or(config.agent.context_window),
        // One unless the file says otherwise. The `provider/model` spelling has
        // nowhere to say it and so has no limit, which is how it has always
        // behaved; a table that can say it defaults to the safe answer.
        parallel: Some(address.parallel.unwrap_or(1)),
        key_in_the_clear: address.key_in_the_clear,
        // What this one says, then what `[proxy] models` says, then what
        // `[proxy] url` says — and where none of them says anything, the
        // machine's own variables, which is what every build did before there
        // was anywhere to write this down.
        // Through `for_models` rather than reading the two fields again here:
        // what a part inherits is one rule, and a second copy of it is a second
        // place for it to drift.
        proxy: rook_llm::Proxy::parse(address.proxy).or(config.proxy.for_models()),
        queue: address.queue,
    }))
}

/// The structural half of resolution must also be safe inside a config form:
/// no vault reads, environment lookups, secret commands or network requests.
pub(crate) fn source_errors(config: &Config) -> Vec<String> {
    config
        .models
        .iter()
        .flat_map(|(name, source)| {
            [
                checked_address(config, name, source).err().map(|why| why.to_string()),
                crate::model_route::validate_prices(source).err().map(|why| why.to_string()),
                crate::phase_routing::validate_source(config, name, source).err().map(|why| why.to_string()),
            ]
            .into_iter()
            .flatten()
        })
        .collect()
}

/// Stable destination, including inherited endpoint settings. No vault resolution.
pub(crate) fn worker_destination(config: &Config, alias: &str) -> crate::Result<String> {
    let source = config
        .models
        .get(alias)
        .ok_or_else(|| crate::CoreError::Other("worker model alias is not configured".into()))?;
    let (a, api) = checked_address(config, alias, source)?;
    rook_llm::Dispatch::bounded(alias, source.model.trim(), false)
        .ok_or_else(|| crate::CoreError::Other("worker model identity is not bounded".into()))?;
    let fields = (
        alias,
        source.model.trim(),
        api.as_str(),
        a.url.trim(),
        a.at,
        a.proxy,
        &config.proxy.models,
        &config.proxy.url,
    );
    Ok(rook_store::ObjectId::of(&serde_json::to_vec(&fields)?).to_hex())
}

fn checked_address<'a>(
    config: &'a Config,
    name: &str,
    source: &'a ModelSource,
) -> Result<(Address<'a>, Api), LlmError> {
    let address = address_of(config, name, source)?;
    let at = &address.at;

    let api = Api::parse(address.api).ok_or_else(|| {
        let known = Api::ALL.map(Api::as_str).join(", ");
        LlmError::Other(match address.api.trim().is_empty() {
            true => format!("`[{at}] api` is not set. It has to be one of: {known}."),
            false => format!(
                "`[{at}] api` is {:?}, which is not an api this speaks. It has to be one of: \
                 {known}.",
                address.api
            ),
        })
    })?;
    if let Some(reasoning) = &source.reasoning {
        reasoning.validate(api)?;
    }
    if address.url.trim().is_empty() {
        return Err(LlmError::Other(format!(
            "`[{at}] url` is not set, so there is nowhere to send the request. Most \
             openai-compatible servers want `/v1` on the end of it."
        )));
    }
    if source.model.trim().is_empty() {
        return Err(LlmError::Other(format!(
            "`[models.{name}] model` is not set, so there is nothing to ask for. \
             `rook models --source {name}` lists what it serves."
        )));
    }

    if !matches!(api, Api::OpenAi | Api::Responses)
        && !matches!(address.metadata_api, rook_llm::MetadataApi::Auto | rook_llm::MetadataApi::None)
    {
        return Err(LlmError::Other(format!("`[{at}] metadata_api` requires api = openai or responses")));
    }
    Ok((address, api))
}

/// Where a source's requests go, from wherever the file wrote it down.
struct Address<'a> {
    /// `models.home-llama` or `endpoints.desk`, whichever table the address is
    /// actually in, so a complaint about it names the line somebody has to
    /// open — and so does the secret it looks for.
    at: String,
    api: &'a str,
    metadata_api: rook_llm::MetadataApi,
    url: &'a str,
    key: &'a str,
    parallel: Option<usize>,
    key_in_the_clear: bool,
    /// How a request to it leaves the machine, before `[proxy]` is consulted
    /// for whatever this did not say.
    proxy: &'a str,
    /// The queue, where it is shared. A source carrying its own address has one
    /// of its own and says `None`; several sources naming one endpoint all say
    /// that endpoint, and so wait in one line at the server.
    queue: Option<String>,
}

/// Either the endpoint a source names or the one it spells out itself.
fn address_of<'a>(config: &'a Config, name: &str, source: &'a ModelSource) -> Result<Address<'a>, LlmError> {
    let named = source.endpoint.trim();
    if named.is_empty() {
        return Ok(Address {
            at: format!("models.{name}"),
            api: &source.api,
            metadata_api: source.metadata_api,
            url: &source.url,
            key: &source.key,
            parallel: source.parallel,
            key_in_the_clear: source.key_in_the_clear,
            proxy: &source.proxy,
            queue: None,
        });
    }

    let Some(endpoint) = config.endpoints.get(named) else {
        let known = match config.endpoints.keys().cloned().collect::<Vec<_>>() {
            names if names.is_empty() => "there are no `[endpoints]` in this file".to_string(),
            names => format!("the ones there are: {}", names.join(", ")),
        };
        return Err(LlmError::Other(format!(
            "`[models.{name}] endpoint` is {named:?}, and no `[endpoints.{named}]` says where that \
             is — {known}."
        )));
    };

    // Both halves written is refused rather than resolved: one of the two is
    // being ignored, and a rule about which would be a rule nobody remembers
    // when the request goes to the wrong machine.
    let also: Vec<&str> = [
        (!source.api.trim().is_empty()).then_some("api"),
        (source.metadata_api != rook_llm::MetadataApi::Auto).then_some("metadata_api"),
        (!source.url.trim().is_empty()).then_some("url"),
        (!source.key.trim().is_empty()).then_some("key"),
        source.parallel.is_some().then_some("parallel"),
        source.key_in_the_clear.then_some("key_in_the_clear"),
        (!source.proxy.trim().is_empty()).then_some("proxy"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !also.is_empty() {
        let these = also.join(", ");
        return Err(LlmError::Other(format!(
            "`[models.{name}]` names `endpoint = {named:?}` and also sets {these}. The address is \
             in one place or the other, and this way one of them is silently unused — move \
             {these} into `[endpoints.{named}]`, or drop `endpoint` and let this source carry its \
             own address."
        )));
    }

    Ok(Address {
        at: format!("endpoints.{named}"),
        api: &endpoint.api,
        metadata_api: endpoint.metadata_api,
        url: &endpoint.url,
        key: &endpoint.key,
        parallel: endpoint.parallel,
        key_in_the_clear: endpoint.key_in_the_clear,
        proxy: &endpoint.proxy,
        queue: Some(named.to_string()),
    })
}

/// Where a source's key comes from.
///
/// The value itself is the last case and not the first, so a key can stay in a
/// keychain or a password manager and only be named here.
///
/// Whatever it turns out to be is handed to the vault for redaction, including
/// the two spellings that never pass through it: a key in `config.toml` or in a
/// variable is a key a turn can print by reading that file or its own
/// environment, and every other credential is already taken back out of what a
/// tool answers.
fn key_for(at: &str, written: &str, vault: &Vault) -> Result<Option<String>, LlmError> {
    let written = written.trim();
    if written.is_empty() {
        return Ok(None);
    }
    if let Some(secret) = written.strip_prefix("secret:") {
        let secret = secret.trim();
        // Named and missing is an error rather than a request sent without a
        // key: the endpoint would answer 401, which reads as a key that is
        // wrong rather than one that was never found.
        return match vault.value(secret) {
            Some(value) => Ok(Some(value)),
            None => Err(LlmError::Other(format!(
                "`[{at}] key` names the secret {secret:?}, which is not one \
                 `rook secrets ls` has. Add it with `rook secrets add {secret}`, or point the \
                 key somewhere else."
            ))),
        };
    }
    if let Some(variable) = written.strip_prefix("env:") {
        let variable = variable.trim();
        return match std::env::var(variable).ok().filter(|value| !value.trim().is_empty()) {
            Some(value) => {
                vault.also_hide(&value);
                Ok(Some(value))
            }
            None => Err(LlmError::Other(format!(
                "`[{at}] key` names the variable {variable:?}, which is not set in \
                 this process. Set it, or keep the value with `rook secrets add` and write \
                 `secret:<name>` here instead."
            ))),
        };
    }
    vault.also_hide(written);
    Ok(Some(written.to_string()))
}

/// An explicit cloud endpoint can select a provider offering. Dialects and
/// shorthand aliases cannot prove billing identity.
pub(crate) fn reference_identity(config: &Config, name: &str) -> Result<Option<&'static str>, LlmError> {
    let Some(source) = config.models.get(name) else { return Ok(None) };
    let (address, api) = checked_address(config, name, source)?;
    let proxy = rook_llm::Proxy::parse(address.proxy).or(config.proxy.for_models());
    let environment_proxy =
        ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
            .iter()
            .any(|name| std::env::var(name).is_ok_and(|value| !value.is_empty()));
    if matches!(proxy, rook_llm::Proxy::Through(_))
        || (proxy == rook_llm::Proxy::AsTheEnvironmentSays && environment_proxy)
    {
        return Ok(None);
    }
    // An API dialect or a model alias says nothing about billing identity.
    // Exact, deliberately small direct-cloud addresses keep gateways unknown.
    Ok(match (api, address.url.trim().trim_end_matches('/')) {
        (Api::OpenAi | Api::Responses, "https://api.openai.com/v1") => Some("openai"),
        (Api::Anthropic, "https://api.anthropic.com") => Some("anthropic"),
        (Api::Google, "https://generativelanguage.googleapis.com/v1beta") => Some("google"),
        (Api::OpenAi, "https://api.deepseek.com" | "https://api.deepseek.com/v1") => Some("deepseek"),
        (Api::OpenAi, "https://api.x.ai/v1") => Some("xai"),
        (Api::OpenAi, "https://openrouter.ai/api/v1") => Some("openrouter"),
        _ => None,
    })
}

/// Cache namespaces describe configuration without executing credential helpers.
pub(crate) fn catalog_scope(config: &Config, vault: &Vault, name: &str) -> Result<String, LlmError> {
    source_scope(config, vault, name, true)
}

// A capability edit invalidates observations, not the user's durable model
// selection. Endpoint/model/credential/proxy changes still require reselection.
pub(crate) fn selection_scope(config: &Config, vault: &Vault, name: &str) -> Result<String, LlmError> {
    use sha2::{Digest, Sha256};

    // Bind the ordered list actually available to the main provider. An
    // unrelated catalog entry must not invalidate an existing selection.
    let primary = source_scope(config, vault, name, false)?;
    let endpoints = endpoints_for(config, vault, name)?;
    let implementation = config
        .models
        .get(name.trim())
        .map(|source| source.implementation_model.as_str())
        .filter(|target| !target.is_empty());
    let policy = &config.agent.fallbacks;
    let mut auxiliary = Vec::new();
    for active in std::iter::once(name).chain(implementation) {
        for (purpose, spec, chain) in [
            ("compaction", config.agent.compaction_model.trim(), policy.compaction.as_deref()),
            ("errand", config.agent.errand_model.trim(), policy.errand.as_deref()),
        ] {
            if policy.reuse_primary(spec, active, chain) {
                continue;
            }
            let route = if spec.is_empty() { active } else { spec };
            // Optional unavailable sources cannot receive requests. An available
            // replacement must require a fresh selection before seeing history.
            let Ok(routes) = endpoints_with_chain(config, vault, route, chain) else { continue };
            // Do not conflate an explicit primary-only policy with reuse of a
            // main provider that can already switch endpoints.
            if routes.len() == 1 && route == active && endpoints.len() == 1 && implementation.is_none() {
                continue;
            }
            let mut scopes = vec![source_scope(config, vault, route, false)?];
            for endpoint in routes.iter().skip(1) {
                scopes.push(source_scope(config, vault, &endpoint.name, false)?);
            }
            auxiliary.push((active, purpose, scopes));
        }
    }
    if endpoints.len() == 1 && implementation.is_none() && auxiliary.is_empty() {
        // Preserve the saved hash for existing single-source sessions.
        return Ok(primary);
    }
    let mut digest = Sha256::new();
    digest.update(b"rook-selection-routes-v1");
    digest.update(primary);
    for endpoint in endpoints.iter().skip(1) {
        digest.update(source_scope(config, vault, &endpoint.name, false)?);
    }
    if let Some(target) = implementation {
        digest.update(b"implementation");
        digest.update(source_scope(config, vault, target, false)?);
    }
    for (active, purpose, scopes) in auxiliary {
        digest.update(b"rook-auxiliary-route-v1");
        digest.update((active.len() as u64).to_le_bytes());
        digest.update(active.as_bytes());
        digest.update(purpose);
        digest.update((scopes.len() as u64).to_le_bytes());
        for scope in scopes {
            digest.update(scope);
        }
    }
    Ok(hex::encode(digest.finalize()))
}

fn source_scope(config: &Config, vault: &Vault, name: &str, capabilities: bool) -> Result<String, LlmError> {
    use sha2::{Digest, Sha256};
    let mut parts = if let Some(source) = config.models.get(name.trim()) {
        let (address, api) = checked_address(config, name, source)?;
        let secret =
            address.key.trim().strip_prefix("secret:").map(|key| vault.cache_scope(key)).unwrap_or_default();
        vec![
            name.to_string(),
            api.as_str().to_string(),
            address.metadata_api.as_str().to_string(),
            source.model.trim().to_string(),
            address.url.trim().to_string(),
            address.key.to_string(),
            secret,
            format!("{:?}", rook_llm::Proxy::parse(address.proxy).or(config.proxy.for_models())),
        ]
    } else {
        if !name.contains('/') && !config.models.is_empty() {
            return Err(LlmError::Other(format!("{name:?} is not a configured model source")));
        }
        let endpoint = rook_llm::catalog_endpoint_from_spec(name, config.agent.context_window)?;
        vec![
            name.to_string(),
            endpoint.api.as_str().to_string(),
            endpoint.metadata_api.as_str().to_string(),
            endpoint.url,
            format!("{:?}", endpoint.proxy),
        ]
    };
    // A proxy can route the same hostname to another server/account. Runtime
    // capability decisions must not cross that boundary either.
    if capabilities
        && let Some(reasoning) = config.models.get(name.trim()).and_then(|source| source.reasoning.as_ref())
    {
        parts.push("reasoning-override-v1".into());
        parts.push(serde_json::to_string(reasoning).map_err(|error| LlmError::Other(error.to_string()))?);
    }
    parts.push("catalog-scope-v2".into());
    for variable in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        parts.push(variable.into());
        parts.push(std::env::var(variable).unwrap_or_default());
    }
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part.as_bytes());
    }
    Ok(hex::encode(digest.finalize()))
}

/// What one endpoint said when it was asked just now.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Answered {
    pub name: String,
    /// How long it took to answer, or to fail to. Milliseconds rather than a
    /// `Duration`, because this crosses the daemon's api and a duration on the
    /// wire is two fields nobody reads.
    pub took_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub offline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_age_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_usd_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usd_per_million: Option<f64>,
    /// The models it listed. Empty from an endpoint that answered but lists
    /// none, which some do, so it is not the same question as whether it is
    /// there.
    pub serving: Vec<String>,
    /// Operator-defined endpoint alias only. Never return addresses or keys.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub configured_model: String,
    /// Current alias only. Never serialize custom reasoning mappings into the picker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_levels: Option<Vec<rook_llm::Effort>>,
    /// Parallel to serving, with only explicit provider metadata. Older daemons omit it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<ModelDetails>,
    /// What went wrong, where something did.
    pub refused: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ModelDetails {
    pub context: Option<usize>,
    pub tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
}

impl Answered {
    pub fn answering(&self) -> bool {
        !self.offline && self.refused.is_none()
    }
}

/// Put every endpoint back in the rotation, then ask each one.
///
/// The waiting in [`rook_llm`] answers the case where a laptop moved networks
/// and nobody noticed. This answers the other one: somebody has topped up an
/// account or started a server and wants to know whether it worked — now,
/// rather than after a timer they cannot see. Clearing first is the whole
/// point: an endpoint excluded a moment ago would otherwise be reported as out
/// on the strength of the exclusion rather than on what it says, which is
/// exactly the question being asked.
///
/// All at once, because the ones worth asking about are the ones that do not
/// answer, and each of those costs the connect timeout. Four of them in a row
/// is a minute of a person watching nothing.
pub async fn recheck(config: &Config, vault: &Vault) -> Vec<Answered> {
    refresh_catalog(config, vault, &crate::paths::home().join("cache")).await
}

pub async fn refresh_catalog(config: &Config, vault: &Vault, directory: &std::path::Path) -> Vec<Answered> {
    rook_llm::answering_again(None);
    let asking = config.models.keys().map(|name| async move {
        let started = std::time::Instant::now();
        let result = crate::model_catalog::discover(
            config,
            vault,
            name,
            crate::model_catalog::Mode::Refresh,
            directory,
        )
        .await;
        answer(config, name, result.map(Some), Some(started.elapsed().as_millis() as u64))
    });
    futures_util::future::join_all(asking).await
}

pub fn offline_catalog(config: &Config, vault: &Vault, directory: &std::path::Path) -> Vec<Answered> {
    let lookup = crate::model_catalog::offline_listings(config, vault, directory);
    config.models.keys().map(|name| answer(config, name, lookup(name), None)).collect()
}

fn answer(
    config: &Config,
    name: &str,
    result: rook_llm::Result<Option<crate::model_catalog::Listing>>,
    elapsed: Option<u64>,
) -> Answered {
    let source = &config.models[name];
    let (listing, refused) = match result {
        Ok(listing) => (listing, None),
        Err(why) => (None, Some(why.to_string())),
    };
    let cache_age_secs = listing.as_ref().filter(|_| elapsed.is_none()).and_then(|l| l.age_secs);
    let stale =
        listing.as_ref().is_some_and(|l| matches!(l.origin, crate::model_catalog::Origin::StaleCache));
    let models = listing.map(|l| l.models).unwrap_or_default();
    // Match native model aliases just as generation does. A stale listing
    // remains useful for browsing but must not constrain the user's choices.
    let metadata = match checked_address(config, name, source) {
        Ok((address, rook_llm::Api::OpenAi | rook_llm::Api::Responses)) => {
            address.metadata_api.resolved(name)
        }
        _ => rook_llm::MetadataApi::None,
    };
    let mut facts = models
        .iter()
        .find(|m| !stale && metadata.matches_model(name, &m.id, source.model.trim()))
        .map(|m| m.capabilities.clone())
        .unwrap_or_default();
    if let Some(settings) = &source.reasoning {
        settings.apply(&mut facts);
    }
    let details = models
        .iter()
        .map(|m| ModelDetails {
            context: m.context_window,
            tools: m.capabilities.tools,
            reasoning: m.capabilities.reasoning,
        })
        .collect();
    Answered {
        name: name.into(),
        endpoint: source.endpoint.trim().to_owned(),
        configured_model: source.model.trim().to_owned(),
        configured_reasoning: facts.reasoning,
        configured_levels: facts.effort_levels,
        took_ms: elapsed.unwrap_or_default(),
        offline: elapsed.is_none(),
        cache_age_secs,
        stale,
        input_usd_per_million: source.input_usd_per_million,
        output_usd_per_million: source.output_usd_per_million,
        serving: models.into_iter().map(|m| m.id).collect(),
        details,
        refused,
    }
}

/// The endpoints to offer where nobody has chosen one, and nothing otherwise.
///
/// `[agent] model` always says something, because an unconfigured install is
/// still meant to work — but what it says then is a guess at a local Ollama,
/// not a decision. On a machine without one the first turn fails with `cannot
/// reach 127.0.0.1:11434` while the endpoints somebody did write down sit in
/// the same file, unasked about.
///
/// So the question is whether the file names a model, not whether the setting
/// has a value: the difference between a choice and a default is not visible
/// in the loaded configuration, and it is the whole of what this is for.
/// `None` where there is nothing to offer — an install with no `[models]` has
/// only the guess, and the error it produces is already the right one.
pub fn unchosen(config: &Config, path: &std::path::Path) -> Option<Vec<String>> {
    if config.models.is_empty() || names_a_model(path) {
        return None;
    }
    Some(config.models.keys().cloned().collect())
}

/// Whether the file says which model to run on.
///
/// Read from the file rather than from the loaded configuration, for the reason
/// above. A file that will not parse is somebody else's error to report and
/// answers `true` here, so this stays quiet rather than adding a second
/// complaint about the same file.
fn names_a_model(path: &std::path::Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else { return false };
    let Ok(written) = toml::from_str::<toml::Value>(&text) else { return true };
    written.get("agent").and_then(|agent| agent.get("model")).is_some()
}
