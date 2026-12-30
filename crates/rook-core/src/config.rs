//! Configuration, with defaults chosen so an unconfigured install is still safe.

pub mod edit;
mod validate;

use serde::{Deserialize, Serialize};

use rook_store::RetentionPolicy;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read {path}: {source}")]
    Read {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is not valid: {message}")]
    Parse { path: std::path::PathBuf, message: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Named, opt-in presets for standalone ask. No credentials or messages.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub ask_profiles: std::collections::BTreeMap<String, AskProfile>,
    pub agent: AgentConfig,
    pub work: WorkConfig,
    pub storage: StorageConfig,
    pub server: ServerConfig,
    pub sandbox: SandboxConfig,
    pub telemetry: TelemetryConfig,
    pub memory: MemoryConfig,
    pub web: WebConfig,
    pub browser: crate::browser::Settings,
    pub review: crate::review::Settings,
    pub shell_undo: crate::shell_undo::Settings,
    pub experiments: crate::experiments::Settings,
    pub learning: crate::learning::Settings,
    pub execution_environment: rook_tools::environments::Settings,
    pub inbound: crate::inbound::Settings,
    pub remote_agents: crate::remote_agents::Settings,
    pub telegram: crate::telegram::Settings,
    pub composite_recipes: crate::composite_recipes::Settings,
    pub acp_executor: crate::acp_executor::Settings,
    /// Bounds for endpoint model and capability discovery.
    pub model_catalog: crate::model_catalog::Settings,
    /// Public price references, fetched only by an explicit operator action.
    pub price_catalog: crate::price_catalog::Settings,
    /// Bounds for model-visible external tools; overflow stays discoverable.
    pub mcp_catalog: rook_tools::mcp::CatalogLimits,
    pub mcp_connections: crate::mcp_connections::Settings,
    pub transcript: crate::transcript::Settings,
    pub branches: crate::branches::Settings,
    pub extension_ui: crate::extension_ui::Settings,
    pub tui: crate::keybindings::Settings,
    pub user_input: rook_tools::pending::Limits,
    pub documents: rook_tools::pdf::Settings,
    pub project_graph: rook_tools::project_graph::Settings,
    /// Language servers, as `[[lsp]]` tables. When empty, known servers found
    /// on `PATH` are used.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lsp: Vec<rook_lsp::ServerConfig>,
    /// Where `skills search` and `skills install` look: a git repository or a
    /// directory. Nothing is fetched until one of those is run, or the agent
    /// asks and is approved.
    #[serde(default = "default_skill_sources")]
    pub skill_sources: Vec<String>,
    /// Commands run at points in a turn, as `[[hooks]]` tables.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<crate::hooks::HookConfig>,
    /// External tool servers, as `[[mcp]]` tables in config.toml. Omitted from a
    /// written config when empty: TOML cannot hold both `mcp = []` and a later
    /// `[[mcp]]` table, so emitting the empty array would block the documented
    /// way of adding the first server.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<rook_mcp::ServerConfig>,
    /// Models the agent can be pointed at, by name, as `[models.<name>]`
    /// tables. Empty is not a lack of models — it is the older way of saying
    /// it, where `[agent] model` is a `provider/model` spec and the address and
    /// key come from the environment.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub models: std::collections::BTreeMap<String, ModelSource>,
    /// How requests leave this machine, as `[proxy]`. Empty everywhere is the
    /// environment's business, which is what it always was.
    pub proxy: ProxyConfig,
    /// Places to send a request, as `[endpoints.<name>]` tables, for the
    /// ordinary case of one server serving several models. Optional: a source
    /// that carries its own address is its own endpoint, and every
    /// configuration written before this table existed is exactly that.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub endpoints: std::collections::BTreeMap<String, ApiEndpoint>,
}

/// Where each part of the agent goes on its way out.
///
/// Four things here reach the network for four different reasons, and on a
/// machine behind a proxy they do not all need the same answer: an API that is
/// only reachable through one, a documentation site that is only reachable
/// without it, an MCP server inside the building, a release download from
/// GitHub. So `url` is what everything does unless it says otherwise, and each
/// part may say otherwise — including `direct`, which is how one part opts out
/// of a proxy the others need.
///
/// Empty is not "no proxy". It is "nothing said here", and then the machine's
/// own `http_proxy` and `no_proxy` decide, exactly as they did before any of
/// this existed. `direct` is how to mean no proxy.
///
/// Whatever any of them says, a request to this machine or this network goes
/// straight out: a proxy is a way to the internet, and sent through one a
/// request to the desk next door comes back as whatever the tunnel makes of an
/// address it cannot route to.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    /// The one every part below inherits. `http://`, `https://`, `socks5://`
    /// or `socks5h://`, with credentials in it where the proxy wants them —
    /// and then it belongs in `secrets.toml` rather than here, which is what
    /// the `secret:` and `env:` spellings are for.
    pub url: String,
    /// Requests to the model APIs. An endpoint may still name its own, which
    /// wins over this.
    pub models: String,
    /// `web_fetch` and `web_search`.
    pub web: String,
    /// MCP servers reached over http.
    pub mcp: String,
    /// Downloading a language server.
    pub install: String,
}

impl ProxyConfig {
    /// What one part uses: what it says itself, then what was said for
    /// everything, then the machine's own variables.
    fn narrowed(&self, part: &str) -> rook_llm::Proxy {
        rook_llm::Proxy::parse(part).or(rook_llm::Proxy::parse(&self.url))
    }

    /// For the model APIs. An endpoint may still name its own, which wins over
    /// this — see [`crate::models::endpoint_for`].
    pub fn for_models(&self) -> rook_llm::Proxy {
        self.narrowed(&self.models)
    }

    /// For `web_fetch` and `web_search`.
    pub fn for_web(&self) -> rook_llm::Proxy {
        self.narrowed(&self.web)
    }

    /// For MCP servers reached over http. A server this machine starts and
    /// talks to over pipes has no network between the two and never sees this.
    pub fn for_mcp(&self) -> rook_llm::Proxy {
        self.narrowed(&self.mcp)
    }

    /// For downloading a language server.
    pub fn for_install(&self) -> rook_llm::Proxy {
        self.narrowed(&self.install)
    }
}

/// One place to send a request, named in `[endpoints]` and pointed at from
/// `[models]`.
///
/// Written apart from the model because one server serves several. A machine
/// running llama.cpp has one address, one key and one queue; what changes
/// between the small model on it and the large one is the name to ask for and
/// how much context it has. Before this table the two halves were written
/// together, so the address, the key and the parallelism were copied per model
/// and a moved server was a file to edit in four places.
///
/// The queue is the reason it is not merely tidier. `parallel` is a fact about
/// the process, not about the model: a local runtime interleaves a second
/// request with the first whether or not they asked for the same thing, so two
/// models written as two independent sources each allowing one request meant
/// two at the server and a turn that looked hung.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ApiEndpoint {
    /// Which api it speaks: `openai`, `responses`, `anthropic` or `google`. Not the vendor —
    /// see [`ModelSource::api`], which means the same thing.
    pub api: String,
    /// Native metadata beside an OpenAI-compatible generation API.
    pub metadata_api: rook_llm::MetadataApi,
    /// Where it is, path included. Most openai-compatible servers want `/v1` on
    /// the end and this is not the place to guess which do.
    pub url: String,
    /// The key to send. `secret:name`, `env:NAME`, or the value itself — see
    /// [`ModelSource::key`] for why the value is the last of the three.
    pub key: String,
    /// How many agents may be asking this server at once, across every model on
    /// it. One unless it says otherwise, and 0 lifts the limit.
    pub parallel: Option<usize>,
    /// Send the key to this endpoint over plain http, where it is on this
    /// network rather than this machine — see [`ModelSource::key_in_the_clear`].
    pub key_in_the_clear: bool,
    /// How a request to this one leaves the machine, where it differs from
    /// `[proxy] models`. `direct` reaches it without a proxy on a machine that
    /// uses one for everything else.
    pub proxy: String,
}

/// One endpoint the agent can be pointed at, named in `[models]`.
///
/// This is what the `provider/model` spelling cannot do: two endpoints of the
/// same kind. Two openai-compatible gateways with different keys, a small model
/// on the machine next door and a large one on this one — the shorthands read
/// one variable per provider kind, so there was exactly one of each and no way
/// to write down the second.
///
/// `[agent] model`, `compaction_model` and `errand_model` each take either a
/// name from here or the older spelling, so nothing already written stops
/// working.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelSource {
    /// The model to ask for, as this endpoint spells it.
    pub model: String,
    /// Opt in to analysis on this source, then implementation on this named
    /// source after a successful file edit. Empty keeps one model throughout.
    pub implementation_model: String,
    /// Optional operator-supplied USD rates per million tokens. Absence means
    /// unknown; no price is guessed from a model's name.
    pub input_usd_per_million: Option<f64>,
    pub output_usd_per_million: Option<f64>,
    pub cache_read_usd_per_million: Option<f64>,
    pub cache_write_usd_per_million: Option<f64>,
    /// Last reference application, for attribution only. Configured rates may
    /// have been edited since then; this never selects prices at runtime.
    pub price_reference: String,
    /// A name from `[endpoints]` to ask, where the address is written down once
    /// and several models share it.
    ///
    /// Empty means this source carries its own address in the fields below,
    /// which is what every configuration written before `[endpoints]` existed
    /// does — so both spellings work and neither has to be migrated.
    ///
    /// Naming one and also setting an address here is refused rather than
    /// resolved. Either the line above or the line below is being ignored, and
    /// which one is not something to leave to a rule nobody would remember.
    pub endpoint: String,
    /// Which api it speaks: `openai`, `responses`, `anthropic` or `google`.
    ///
    /// Not the vendor. An Anthropic-shaped gateway in front of something else
    /// is `anthropic`, because what this decides is how a request is written
    /// and how a reply is read.
    pub api: String,
    /// Native metadata beside an OpenAI-compatible generation API.
    pub metadata_api: rook_llm::MetadataApi,
    /// Where it is, path included. Most openai-compatible servers want `/v1` on
    /// the end and this is not the place to guess which do: a URL that is wrong
    /// by a path segment answers with a 404 that names it, and one this code
    /// invented would be wrong silently.
    pub url: String,
    /// The key to send, where one is needed. Three spellings, so a key can stay
    /// where it already lives:
    ///
    /// - `secret:name` — from `rook secrets`, which keeps a value at 0600 or
    ///   refers it out to a keychain, a password manager or a command.
    /// - `env:NAME` — a variable of this process's environment, which is where
    ///   every key was before this table existed.
    /// - anything else — the value itself.
    ///
    /// The value itself is the third and not the first on purpose. It works,
    /// and `config.toml` is not `secrets.toml`: it is not 0600, it is the file
    /// people paste into an issue, and it is the one that ends up in a dotfiles
    /// repository.
    pub key: String,
    /// Overrides what the api assumes. Guesswork for anything self-hosted: a
    /// local model may serve 8k or a million.
    pub context_window: Option<usize>,
    /// Optional compaction overrides for this configured source.
    pub compaction: crate::compaction_policy::Overrides,
    /// Explicit reasoning facts/implemented wire control for this model only.
    pub reasoning: Option<rook_llm::reasoning::Override>,
    /// How many agents may be asking this endpoint at once. One unless it says
    /// otherwise, and 0 lifts the limit.
    ///
    /// A hosted API serves whatever it is sent. A machine in the next room does
    /// not: llama.cpp and LM Studio hold one model and serve a second request
    /// by interleaving it with the first, so two sub-agents against one local
    /// server finish later than the same two run one after the other. There is
    /// no status for that — the request just takes minutes, which reads as a
    /// hung turn.
    ///
    /// Counted across the whole process rather than per turn, which is what
    /// `[agent] max_parallel_subagents` cannot do: that bounds the errands one
    /// turn starts and says nothing about the turn itself, the compaction
    /// running beside it, or a second window pointed at the same endpoint.
    pub parallel: Option<usize>,
    /// Where this sits in the order the agent falls through when the endpoint
    /// it was asked for cannot be reached. Lower is preferred.
    ///
    /// Absent means it is not a fallback at all and is used only when named
    /// outright. Joining the rotation is a decision rather than a default: an
    /// endpoint that costs money per token should not become what the agent
    /// reaches for because the machine at home is switched off.
    ///
    /// Home, work, and that machine being off are three different sets of
    /// reachable endpoints and one configuration file, which is the whole of
    /// what this is for.
    pub priority: Option<u32>,
    /// Send the key to this endpoint over plain http, where it is on this
    /// network rather than this machine. Off, and it reaches no further than
    /// this network whatever it is set to.
    ///
    /// The refusal it lifts reads as the safe answer and is not always. The
    /// endpoint is usually on the same network the key would cross, so anybody
    /// able to listen to that network can talk to the endpoint directly and the
    /// key protects nothing from them — and what the refusal then achieves is
    /// to push people into turning the endpoint's own key off, leaving it open
    /// to everyone rather than to eavesdroppers.
    ///
    /// Whether a private address is a model on the next desk or a proxy
    /// forwarding to a paid API is not something the code can tell, which is
    /// why this is written down per endpoint rather than assumed.
    pub key_in_the_clear: bool,
    /// How a request to this source leaves the machine, where it differs from
    /// `[proxy] models` — see [`ApiEndpoint::proxy`], which means the same
    /// thing for a source that names an endpoint instead of carrying one.
    pub proxy: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AskProfile {
    pub model: Option<String>,
    pub max_output_tokens: Option<u32>,
    pub budget: Option<u32>,
    pub timeout: Option<u32>,
    pub effort: Option<rook_llm::Effort>,
}

impl Default for Config {
    fn default() -> Self {
        // Spelled out rather than derived: a `#[serde(default = "…")]` applies
        // when a field is missing from a file, and says nothing about the
        // config a machine with no file at all gets.
        Self {
            ask_profiles: Default::default(),
            agent: AgentConfig::default(),
            work: WorkConfig::default(),
            storage: StorageConfig::default(),
            sandbox: SandboxConfig::default(),
            telemetry: TelemetryConfig::default(),
            memory: MemoryConfig::default(),
            web: WebConfig::default(),
            browser: Default::default(),
            review: Default::default(),
            shell_undo: Default::default(),
            experiments: Default::default(),
            learning: Default::default(),
            execution_environment: Default::default(),
            inbound: Default::default(),
            remote_agents: Default::default(),
            telegram: Default::default(),
            composite_recipes: Default::default(),
            acp_executor: Default::default(),
            model_catalog: Default::default(),
            price_catalog: Default::default(),
            mcp_catalog: Default::default(),
            mcp_connections: Default::default(),
            transcript: Default::default(),
            branches: Default::default(),
            extension_ui: Default::default(),
            tui: Default::default(),
            user_input: Default::default(),
            documents: Default::default(),
            project_graph: Default::default(),
            server: Default::default(),
            lsp: Vec::new(),
            mcp: Vec::new(),
            models: std::collections::BTreeMap::new(),
            endpoints: std::collections::BTreeMap::new(),
            proxy: ProxyConfig::default(),
            hooks: Vec::new(),
            skill_sources: default_skill_sources(),
        }
    }
}

/// Every name this configuration has, as a tree to look names up in.
///
/// JSON and not TOML, which is the whole of the fix. TOML has no null, so
/// serialising a default drops every field that is `None` — and the one such
/// field, `[agent] context_window`, was then a name nothing knew, so `doctor`
/// reported a setting that six places read as one nothing reads. Told to delete
/// it, a person would have dropped their window from what they set to what gets
/// assumed. JSON keeps the key and writes the value as null, which is all this
/// is asked for: the names.
fn every_key() -> Option<serde_json::Value> {
    let mut keys = serde_json::to_value(Config::default()).ok()?;
    // These optional fields intentionally disappear even in serialized JSON.
    keys["agent"]["team_budget_usd"] = serde_json::Value::Null;
    keys["agent"]["team_roles"] = serde_json::json!({});
    keys["remote_agents"]["worker_models"] = serde_json::json!({});
    Some(keys)
}

fn entry_shape(table: &str) -> Option<serde_json::Value> {
    match table {
        "agent.team_roles" => {
            Some(serde_json::json!({"model":"","max_steps":0,"max_tokens":0,"tools":[],"worktree":false}))
        }
        "remote_agents.worker_models" => Some(serde_json::json!("")),
        "remote_agents.peers" => {
            Some(serde_json::json!({"url":"","route":"","secret":"","description":"","allow_http":false}))
        }
        "inbound.routes" => Some(
            serde_json::json!({"workspace":"","secret":"","task":"","autonomous":false,"max_iterations":0,"max_tokens":0,"max_seconds":0}),
        ),
        _ => None,
    }
}

/// Every key in `written` that `known` has no name for, dotted.
fn unread(written: &serde_json::Value, known: &serde_json::Value, at: &str, out: &mut Vec<String>) {
    let (Some(written), Some(known)) = (written.as_object(), known.as_object()) else { return };
    for (key, value) in written {
        // Omitted from a written config when empty and settings all the same:
        // `[[mcp]]`, `[[hooks]]`, `[[lsp]]`. Their own contents are not walked,
        // because an empty default carries no shape to compare against.
        if at.is_empty() && matches!(key.as_str(), "mcp" | "hooks" | "lsp") {
            continue;
        }
        // `[models]` and `[endpoints]` cannot be walked like the rest: their
        // keys are names somebody chose, so a written one is never in the
        // template. What is inside each is an ordinary struct though, and a
        // typo there is the same mistake this exists to catch — `ur1` instead
        // of `url` is a source with no address, silently, because serde fills
        // the rest from defaults and says nothing about the leftover.
        if at.is_empty()
            && let Some(shape) = under_a_chosen_name(key)
        {
            for (named, entry) in value.as_object().into_iter().flatten() {
                unread(entry, &shape, &format!("{key}.{named}"), out);
            }
            continue;
        }
        if at == "acp_executor" && key == "profiles" {
            if let Ok(shape) = serde_json::to_value(crate::acp_executor::Profile::default()) {
                for (named, entry) in value.as_object().into_iter().flatten() {
                    unread(entry, &shape, &format!("acp_executor.profiles.{named}"), out);
                }
            }
            continue;
        }
        if at.starts_with("acp_executor.profiles.") && key == "env" {
            continue; // Trusted process environment names are operator-chosen map keys.
        }
        if at == "agent" && key == "trusted_sources" {
            continue; // Source paths are user-chosen map keys, not configuration fields.
        }
        let path = match at.is_empty() {
            true => key.clone(),
            false => format!("{at}.{key}"),
        };
        if let Some(shape) = entry_shape(at) {
            unread(value, &shape, &path, out);
            continue;
        }
        match known.get(key) {
            None => out.push(path),
            Some(known) => unread(value, known, &path, out),
        }
    }
}

/// How many single-character edits turn one name into the other.
///
/// Two rows of the usual table rather than the whole of it, because the whole
/// of it is a name against a name: nothing here is longer than a setting.
fn edits_apart(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, from) in a.iter().enumerate() {
        // The cell diagonally up-left, kept as the row is overwritten in place.
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, to) in b.iter().enumerate() {
            let substituted = corner + usize::from(from != to);
            corner = row[j + 1];
            row[j + 1] = substituted.min(row[j] + 1).min(corner + 1);
        }
    }
    row[b.len()]
}

/// The shape under a table whose keys are names somebody chose, or `None` where
/// the name is an ordinary setting.
///
/// `[models.home-llama]` and `[endpoints.desk]` are not settings: the middle
/// segment is the user's word, so it is never in the template and everything
/// that walks the template has to step over it. Three do — the search for a key
/// nothing reads, the suggestion for a key with a typo in it, and the lookup
/// that types a value for `config set` — and they read it from here rather than
/// each carrying its own list of table names. Two of the three knew about
/// `[models]` and the third did not, which is how `config set
/// models.home-llama.priority 1` came to answer "is not a setting" about a
/// setting its own help text gives as the example.
fn under_a_chosen_name(table: &str) -> Option<serde_json::Value> {
    match table {
        // An editing/name schema must expose optional nested controls without
        // enabling them in the runtime ModelSource default or cache identity.
        "models" => serde_json::to_value(ModelSource {
            reasoning: Some(rook_llm::reasoning::Override {
                effort_levels: Some(Vec::new()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .ok(),
        "endpoints" => serde_json::to_value(ApiEndpoint::default()).ok(),
        _ => None,
    }
}

/// The shape a setting has, by its dotted name, from the tree of every key.
fn at_key(known: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
    let mut fields = key.split('.');
    if let (Some(section), Some(table), Some(_name)) = (fields.next(), fields.next(), fields.next())
        && let Some(mut shape) = entry_shape(&format!("{section}.{table}"))
    {
        for field in fields {
            shape = shape.get(field)?.clone();
        }
        return Some(shape);
    }
    if let Some(named) = key.strip_prefix("acp_executor.profiles.") {
        let mut parts = named.split('.');
        parts.next()?;
        let mut shape = serde_json::to_value(crate::acp_executor::Profile::default()).ok()?;
        for part in parts {
            shape = shape.get(part)?.clone();
        }
        return Some(shape);
    }
    let mut parts = key.split('.').peekable();
    let mut at = match parts.peek().copied().and_then(under_a_chosen_name) {
        // `models.home-llama.priority`: the table, then the name, then the
        // setting — and the setting is read against one entry rather than
        // against the table of entries, which holds nothing until somebody
        // writes something in it.
        Some(shape) => {
            parts.next();
            parts.next()?;
            shape
        }
        None => known.clone(),
    };
    for part in parts {
        at = at.get(part)?.clone();
    }
    Some(at)
}

/// Every TOML value one piece of command-line text could be, most particular
/// first.
///
/// TOML is typed and a command line is not, so `max_steps 7` has to become an
/// integer and `model home-llama` a string. Which it is is not decided here:
/// each of these is written into the file in turn and the first one the
/// configuration loads from is the one kept, so the answer comes from the code
/// that will have to read the setting.
///
/// It was decided here once, from the shape the same setting has in the
/// defaults, and that shape is `null` for every field that is `None` by
/// default — so `context_window 8192` and `models.<name>.priority 1` were
/// written as the strings `"8192"` and `"1"` and then refused by the load, on
/// a complaint about a type nobody had chosen.
fn could_be(said: &str) -> Vec<toml_edit::Value> {
    let mut all: Vec<toml_edit::Value> = Vec::new();
    if let Ok(yes_or_no) = said.parse::<bool>() {
        all.push(yes_or_no.into());
    }
    if let Ok(whole) = said.parse::<i64>() {
        all.push(whole.into());
    }
    if let Ok(number) = said.parse::<f64>() {
        all.push(number.into());
    }
    if let Ok(collection) = said.parse::<toml_edit::Value>()
        && (collection.is_array() || collection.is_inline_table())
    {
        all.push(collection);
    }
    // Last, so a setting that can hold a number holds one: `"7"` loads for a
    // string field and nothing else, which is exactly when it is right.
    all.push(said.into());
    all
}

/// The Agent Skills repository, which is where the format's own examples live.
/// Replace it or add to it; it is a starting point rather than a blessing, and
/// installing from anywhere means reading what you installed.
fn default_skill_sources() -> Vec<String> {
    vec!["https://github.com/anthropics/skills".into()]
}

/// Operator-defined limits for a native specialist on a named board.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamRole {
    pub model: String,
    pub max_steps: u32,
    pub max_tokens: u64,
    pub tools: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub worktree: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// `provider/model`, e.g. `ollama/qwen3-coder:30b` or `anthropic/claude-opus-5`.
    pub model: String,
    /// Fraction of the model's context the agent will fill before compacting.
    pub compact_at: f32,
    pub max_steps: u32,
    pub auto_max_steps: bool,
    pub auto_max_output_tokens: bool,
    /// How much the model may write in one reply, thinking included.
    ///
    /// Zero automatically caps output at 16,384 tokens. Both this default and
    /// explicit caps are limited to the remaining context after the input.
    pub max_output_tokens: u32,
    /// Send skill cards rather than skill bodies, loading a body only when the
    /// model asks for it. Off means every enabled skill is always in context.
    pub lazy_skills: bool,
    /// Same idea for tool schemas.
    pub lazy_tools: bool,
    /// How much thinking to allow: low, medium, high, xhigh or max. `xhigh`
    /// suits most coding work; sub-agents are run at `low` regardless.
    pub effort: String,
    /// Ask for a brief plan before multi-step work. One line in the system
    /// prompt, not a checklist tool — see ADR-0010.
    pub plan_first: bool,
    /// Give the model a `plan` tool and ask it to keep the list current, in
    /// place of the line `plan_first` adds.
    ///
    /// Off, and deliberately: [ADR-0010](../../docs/adr/0010-no-todo-tool.md)
    /// declined it on somebody else's measurement, and this exists so that
    /// measurement can be repeated here rather than believed.
    pub todo_tool: bool,
    /// Track a checklist per request and its explicit continuations. Takes precedence over todo_tool.
    pub turn_checklist: bool,
    /// Allow local API edits of checkmarks on idle incomplete executions.
    pub allow_task_edits: bool,
    /// Ask again when a reply slips into a writing system the conversation has
    /// not used. Off for work that mixes scripts on purpose — translating,
    /// or anything where the answer is meant to be in another one.
    pub one_script: bool,
    /// Send tool definitions with the request. Off for an endpoint that refuses
    /// one carrying them — llama.cpp's server, some gateways — where the tools
    /// go in the prompt instead and the model's answer is read back.
    pub native_tools: bool,
    /// Overrides the provider's assumed context length, which is guesswork for
    /// anything self-hosted: a local model may serve 8k or a million.
    pub context_window: Option<usize>,
    /// How many delegated sub-tasks may run at once. Bounded because each one
    /// spends tokens against the same budget and the same provider rate limit.
    pub max_parallel_subagents: usize,
    /// Pending child display hints; repeated hints coalesce independently of receipts.
    pub delegation_progress_entries: usize,
    /// Maximum UTF-8 bytes in one agent-to-agent message (hard ceiling 64 KiB).
    pub max_agent_message_bytes: usize,
    /// Pending messages per recipient; a full inbox refuses new messages.
    pub max_agent_inbox_messages: usize,
    /// Accepted messages across a root turn and every descendant, including delivered mail.
    pub max_agent_messages_per_turn: usize,
    /// How many sub-agents one turn may start in total, counting the ones its
    /// children start. `max_parallel_subagents` paces them; this is what stops
    /// a single tool call from being a thousand model calls, because the list
    /// of tasks is written by the model and nothing else bounds its length.
    pub max_subagents_per_turn: usize,
    /// Days after which a server `rook lsp install` fetched is offered for
    /// updating, once per session. 0 never offers.
    pub server_update_after_days: u64,
    /// Offer to install a language server the workspace lacks, and to update
    /// one this agent fetched. Off, a missing server is simply not served.
    pub install_servers: bool,
    /// Maximum time between signs of generation. The first wait also allows
    /// time to read the prompt, and SSE keepalives leave the deadline in place.
    pub stream_idle_timeout_secs: u64,
    /// Interrupt long exact repetitions in narrative text or reasoning.
    pub stream_repetition_guard: bool,
    /// Per-channel Unicode characters retained for repetition checks.
    pub max_stream_repetition_chars: usize,
    /// Detect repeated tool results without verified progress.
    pub tool_cycle_guard: bool,
    /// Fingerprints retained across continuation/compaction (20–128).
    pub max_tool_cycle_observations: usize,
    /// How many skills the catalog names in the system prompt. The catalog is
    /// paid for on every request, and a machine that has collected skills for a
    /// year would otherwise pay for all of them; the ones left out are still
    /// reachable, because `load_skill` answers a miss with what it does have.
    pub max_skill_cards: usize,
    /// How long a question put to the person — an approval, or the `ask` tool —
    /// waits before it counts as unanswered. A closed tab or an abandoned
    /// terminal would otherwise hold the turn, and the store's write lock with
    /// it, for as long as the process lives.
    pub answer_timeout_secs: u64,
    /// How long a question put to the person waits before the agent answers it
    /// itself.
    ///
    /// Longer than [`Self::answer_timeout_secs`] and for the opposite reason.
    /// An approval that nobody answers is denied, and a denial is safe: the
    /// work stops and nothing was changed. A question is the other way round —
    /// it is asked because the decision is real, and a turn that stops on one
    /// has thrown away everything it did to reach it. So the question waits
    /// long enough for somebody to come back from lunch, and if nobody does,
    /// the agent weighs what it listed and takes the best of it, saying which
    /// and why rather than proceeding quietly.
    pub decide_alone_after_secs: u64,
    /// The model that condenses a span when the context fills, where it should
    /// not be the one doing the work. Summarising is mechanical: it reads a
    /// transcript and writes a paragraph, and a model chosen for judgement
    /// spends judgement money on it. Empty means the one in `model`.
    ///
    /// It is one lever of several the same shape — a smaller model for
    /// errands, for goal checks, for classifying a task before it is started —
    /// and the only one taken so far, because it is the only one where what is
    /// being asked for is plainly not judgement. The rest wait for numbers;
    /// `cargo xtask bench` is where they come from.
    pub compaction_model: String,
    /// Optional independent fallback lists for main, compaction and errand requests.
    pub fallbacks: crate::models::Fallbacks,
    /// Admission for combined narrative/text output of a summarisation request.
    pub max_compaction_summary_bytes: usize,
    /// Optional auxiliary phase ceiling, including admission and all retries.
    /// Ordinary answer streams keep their silence watchdog. None preserves current timing.
    pub compaction_timeout_secs: Option<u64>,
    /// Experimental summary output ceiling; omitted retains 2048 tokens.
    /// The summarizer's actual context admission always clamps this allocation.
    pub compaction_output_tokens: Option<u32>,
    /// What a delegated errand runs on, when the call does not ask for better.
    /// Empty is the turn's own model.
    ///
    /// The same shape as [`Self::compaction_model`] and for the same reason: an
    /// errand is bounded work to get through, not the judgement the turn was
    /// asked for. On a machine serving both, the difference is threefold —
    /// 126 tokens a second against 45, measured on one endpoint serving a small
    /// model and a large one. A spec that will not build is warned about once
    /// and the turn's model is used, because an errand that cannot start is
    /// worse than a slow one.
    pub errand_model: String,
    /// When configured, all named-board delegation must select a listed role.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub team_roles: std::collections::BTreeMap<String, TeamRole>,
    /// Maximum estimated USD per named team request, including native children.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team_budget_usd: Option<f64>,
    /// How much of what the model was thinking is carried into the next
    /// request, per thought. A model handed back its answer and its calls but
    /// never its reasoning works the same thing out again every step; handed
    /// all of it, a page of thinking per step fills the window faster than the
    /// work does. Past this the middle is elided and the marker says how much
    /// went. 0 carries none, which is what it did before.
    pub max_reasoning_tokens: usize,
    /// Maximum encoded provider state or parallel tool batch retained per reply.
    /// An oversized record fails before tools run so the whole batch can be replayed.
    pub max_provider_state_bytes: usize,
    /// How much of a tool's answer is carried back into each later request.
    ///
    /// A result is stored whole — `session show` and the calls pane read it —
    /// and this is only what is replayed. It is where a long turn's bill
    /// actually goes: measured on a forty-step turn, tool results were 79% of
    /// the context and were re-sent on every one of those steps, and their
    /// sizes were a median of 826 bytes with three of 29, 13 and 13 KiB. A
    /// ceiling touches those three and leaves the other thirty-five alone.
    ///
    /// Past this the middle goes and the marker says how much and where the
    /// rest is. 0 carries every result whole, which is what it did before.
    pub max_replayed_result_tokens: usize,
    /// Minimum estimated tokens saved before clearing old tool results. 0 disables.
    pub prune_tool_results_min_tokens: usize,
    /// Recent result tokens protected from pruning; at least eight results always survive.
    pub prune_tool_results_keep_tokens: usize,
    /// Retained isolated worktrees per repository. Zero disables their creation.
    pub max_worktrees: usize,
    /// Admission limits for explicitly restoring a missing registered checkout.
    pub worktree_recovery_max_files: usize,
    pub worktree_recovery_max_bytes: usize,
    pub worktree_recovery_max_file_bytes: usize,
    pub worktree_recovery_max_metadata_bytes: usize,
    /// Everything one turn may spend, its sub-agents included. 0 lifts it.
    ///
    /// Steps were the only bound, and they do not bound this: a sub-agent
    /// inherits the whole step budget rather than what is left of it, so a turn
    /// that delegates nine errands may take ten times two hundred steps. One
    /// did. It spent 2.8M tokens itself and 2.2M across nine children — five
    /// million on a task it had not finished — and nothing in the loop could
    /// have stopped it, because nothing was counting against anything.
    ///
    /// Tokens rather than steps because tokens are the bill, and a step is
    /// worth whatever the context happened to be. A turn that reaches this has
    /// stopped converging; it stops and says so, with what it did so far, which
    /// is the difference between a budget and a surprise.
    pub max_turn_tokens: u64,
    /// How long one turn may run, its sub-agents included, before it stops and
    /// says so. 0 lifts it.
    ///
    /// The companion to [`Self::max_turn_tokens`] and, on a local model, the
    /// one that matters: tokens are free there and hours are not. A turn spent
    /// a whole night on a task it did not finish, and nothing in the loop could
    /// have ended it — the ceiling it had was denominated in the one resource
    /// that had stopped costing anything.
    ///
    /// A wall-clock deadline rather than a duration each: sub-agents run at the
    /// same time, so a share would be either nine times the bound or nine ways
    /// of dividing something that is not divisible. They finish by the same
    /// moment the turn does.
    pub max_turn_secs: u64,
    /// Ceiling on how much of an `AGENTS.md` reaches the model, per file. It is
    /// paid for on every request and is written by whoever sends the pull
    /// request, so a repository cannot spend the context window by committing a
    /// large one.
    pub max_instructions_bytes: usize,
    /// Canonical absolute source paths mapped to BLAKE3 of the exact rendered
    /// instruction body. Empty means every discovered source is reference data.
    pub trusted_sources: std::collections::BTreeMap<String, String>,
    /// How long a provider that offers the choice should keep the cached prompt
    /// prefix: `5m` or `1h`. A longer write costs more and a hit costs a tenth
    /// either way, so the hour pays off exactly when a conversation outlives
    /// five minutes — a person thinking between turns. A scripted `rook run`
    /// never reads the cache its one turn wrote, which is why this is not the
    /// default.
    pub prompt_cache_ttl: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryConfig {
    pub sleep_mode: SleepMode,
    pub sleep_model: String,
    pub sleep_days: u32,
    pub enabled: bool,
    /// Ceiling on what recalled facts may cost in a request. Memory that
    /// silently grows into the context window is the failure this prevents.
    ///
    /// Not in the system prompt, which is what this used to say: recalled facts
    /// go beside the newest message, because they change with the prompt and
    /// anything that varies per turn in the cacheable prefix invalidates
    /// everything behind it.
    pub context_budget_tokens: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepMode {
    #[default]
    Never,
    Idle,
    Always,
}
impl Config {
    pub fn sleep_model(&self) -> &str {
        let name = self.memory.sleep_model.trim();
        if name.is_empty() { &self.agent.model } else { name }
    }
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            context_budget_tokens: 600,
            sleep_mode: SleepMode::Never,
            sleep_model: String::new(),
            sleep_days: 30,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// zstd level for new objects. 9 is the default knee; 19 is for archives.
    pub compression_level: i32,
    /// How many objects of a kind a dictionary is trained from.
    ///
    /// The name says "after", and nothing waits for a threshold: this is the
    /// sample limit handed to training, and 32 of a kind is what training
    /// itself requires. Kept as it is because renaming a setting somebody may
    /// have written down turns it into a default silently — worse than a name
    /// that needs this sentence. Since dictionaries stopped being retrained on
    /// a timer it only matters when `rook store train` is asked for.
    pub train_dictionaries_after: usize,
    pub dictionary_bytes: usize,
    pub retention: RetentionPolicy,
    /// Never collect an object written this recently, whatever the marking says.
    /// It is unreachable between being written and the event that names it, and
    /// maintenance runs on a timer while turns do.
    pub gc_grace_secs: i64,
    /// Run prune + gc on daemon start and then on this interval.
    pub maintenance_interval_hours: u32,
}

/// Bounds for daemon-owned work; each model turn retains its own limits too.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkConfig {
    pub max_parallel_runs: usize,
    pub followup_scan_sessions: usize,
    pub max_runs: usize,
    pub max_messages: usize,
    pub max_message_bytes: usize,
    pub max_goal_bytes: usize,
    pub retained_iterations: usize,
    pub max_iterations: u32,
    pub max_tokens: u64,
    pub max_seconds: u64,
    pub retry_initial_secs: u64,
    pub retry_max_secs: u64,
    pub retry_window_secs: u64,
    /// Consecutive unfinished stages before automatic recovery parks the run.
    pub restart_limit: u32,
    pub idle_iterations: u32,
}

impl Default for WorkConfig {
    fn default() -> Self {
        Self {
            max_parallel_runs: 2,
            followup_scan_sessions: 128,
            max_runs: 64,
            max_messages: 128,
            max_message_bytes: 8192,
            max_goal_bytes: 32768,
            retained_iterations: 16,
            max_iterations: 10_000,
            max_tokens: 0,
            max_seconds: 7 * 24 * 3600,
            retry_initial_secs: 30,
            retry_max_secs: 1800,
            retry_window_secs: 24 * 3600,
            restart_limit: 5,
            idle_iterations: 8,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// Retained recent events for a reconnecting chat view.
    pub chat_replay_events: usize,
    pub chat_replay_bytes: usize,
    /// Maximum queued and in-flight frames per chat connection.
    pub chat_queue_events: usize,
    /// Maximum encoded bytes queued or in flight per chat connection.
    pub chat_queue_bytes: usize,
    /// Session-owned ACP equipment retained between prompts on one connection.
    pub max_acp_sessions: usize,
    /// One verified history object held while ACP streams its content.
    pub acp_history_body_bytes: usize,
    /// Editor session setup declarations admitted before process startup.
    pub acp_setup_bytes: usize,
    /// Explicit reverse-proxy authorities (host:port); never inferred from request headers.
    pub allowed_hosts: Vec<String>,
    pub bind: String,
    pub port: u16,
    /// How many projects the daemon keeps an engine for.
    ///
    /// One is built the first time a connection names a workspace and kept, so
    /// that skills and plugins are discovered once rather than per prompt. The
    /// number of projects is decided by whoever connects, which is what makes
    /// this a limit rather than a preference. Past it the least recently used is
    /// dropped; a connection still holding one keeps it, and the next to name
    /// that project builds it again.
    pub max_projects: usize,
    /// Bound to loopback by default. An agent's transcript is the most sensitive
    /// thing on a developer's machine; it does not get exposed by accident.
    pub allow_remote: bool,
}

/// Reaching the network.
///
/// Off by default and meant to stay off for anyone who does not want it: the
/// point of this agent is that it runs here, and a page it fetches is somebody
/// else's text arriving in the model's context.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    /// Offer `web_fetch` and `web_search` at all. Nothing reaches the network
    /// while this is off. On by default: an agent that cannot look anything up
    /// answers from what it was trained on, which is a year old and says so
    /// nowhere.
    pub enabled: bool,
    /// How long one page has to arrive.
    pub timeout_secs: u64,
    /// Which search engine answers `web_search`: `duckduckgo`, `searxng`,
    /// `brave`, or empty for none.
    ///
    /// `duckduckgo` by default, because it is the one that works with nothing
    /// set up — no key, no account, no service to run — and a tool nobody can
    /// use without configuring it first is a tool nobody uses. What that
    /// default costs is stated plainly: the query goes to their host, and the
    /// results are read out of a page rather than an API. `searxng` keeps the
    /// query on this machine, and `brave` answers in a documented shape; both
    /// are a line here away.
    pub search: String,
    /// The SearxNG instance to ask. Its own, usually — the reason to prefer it
    /// is that the query does not leave the machine.
    pub search_url: String,
    /// How many pages one `docs` gathering may fetch for a topic.
    ///
    /// The difference between reading a few pages of a site and mirroring it.
    /// Five covers what a documentation front page, an overview and a
    /// reference index say between them, which is what a question about a
    /// technology usually wants.
    pub docs_pages: usize,
    /// The ceiling on what one kept set holds, applied while the pages arrive.
    ///
    /// Documentation accumulates — one set per topic per version, kept until
    /// somebody drops it — so it has a limit like everything else here.
    pub docs_bytes: usize,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout_secs: 30,
            search: "duckduckgo".into(),
            search_url: "http://127.0.0.1:8888".into(),
            docs_pages: 5,
            docs_bytes: 200_000,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxConfig {
    /// How much latitude the agent has. `mode` is read too: it is what this
    /// was called before an approval mode and a level of autonomy turned out to
    /// be one question.
    #[serde(alias = "mode")]
    pub stance: rook_tools::policy::Stance,
    /// Patterns the agent may act on without asking. A plain string matches as a
    /// substring; `/…/` is a regular expression.
    pub allow: Vec<String>,
    /// Patterns that always prompt, even in `auto` mode.
    pub ask: Vec<String>,
    /// Patterns refused outright, which no approval can override.
    pub deny: Vec<String>,
    /// Cap on a single command's captured output, before it is stored and
    /// summarised rather than pasted into context.
    pub max_output_bytes: usize,
    /// Ceiling on one kept copy of a command's whole output. The ends of a
    /// runaway output are what the model is shown; this is where the middle
    /// goes, so a line that is neither first nor last is somewhere rather than
    /// gone. Zero keeps none.
    pub max_spill_bytes: u64,
    /// How many of those copies to keep. They are files rather than objects, so
    /// the store's own pruning never sees them; `store maintain` removes the
    /// oldest past this.
    pub max_output_files: usize,
    /// How many commands may be left running at once. Each is a process nobody
    /// is waiting on, so the cap is what stops a turn from filling the machine
    /// with servers.
    pub max_background_jobs: usize,
    /// Files `search` may look at before giving up. Its hits are capped by the
    /// call; without this the looking is not, and a walk has no way to know
    /// whether it is in a workspace or a home directory until it is in one.
    pub max_files_searched: usize,
    pub command_timeout_secs: u64,
    /// Lets file tools read and write outside the workspace, including through
    /// a symlink that leads out of it. Off by default: a workspace that cannot
    /// be left is the one boundary a prompt cannot argue its way past.
    pub allow_outside_workspace: bool,
    /// Whether a command is contained by the platform — Seatbelt on macOS,
    /// Landlock on Linux — so that it, and everything it starts, can write only
    /// the workspace and the temporary directory. `auto` does so where it can
    /// and says where it cannot; `required` refuses to run a command without
    /// it; `off` never does.
    pub isolate: rook_tools::isolate::Mode,
    /// Whether a contained command may reach the network. On by default: a
    /// build fetches its dependencies, and a sandbox that breaks every build
    /// is one that gets turned off. Off, it is refused at the socket.
    pub network: bool,
    pub network_policy: rook_tools::network::Settings,
    /// Directories a contained command may write besides the workspace and
    /// the temporary directory — a build's caches, `~/.cargo` or `~/.npm`,
    /// which it fills on the first build and cannot without this. `~` is the
    /// home directory. Empty by default: each is a hole, and the person whose
    /// caches they are is the one to cut it.
    pub writable: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetryConfig {
    /// Opt-in local canonical model-call snapshots; never an uploader.
    pub model_calls: crate::model_calls::Settings,
    /// Nothing leaves the machine. Present so the answer is discoverable rather
    /// than a question.
    pub upload: bool,
    /// Opt-in W3C correlation headers to configured LLM/MCP endpoints only.
    /// Does not enable an exporter or upload conversation/support reports.
    pub propagate_trace: bool,
    pub log_level: String,
    /// Hard cap on the local log directory.
    pub max_log_bytes: u64,
    /// Recent event metadata to include in support reports (1..2048).
    pub diagnostic_events: usize,
    /// Bytes per optional log tail, capped at 64 KiB. Zero omits log content.
    pub diagnostic_log_bytes: usize,
    /// Inactivity notice threshold, 30..86400 seconds; zero disables notices.
    pub stall_after_secs: u64,
    /// Optional process-local daemon probes; startup settings apply after restart.
    pub runtime_diagnostics: crate::runtime_diagnostics::Settings,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: "ollama/qwen3-coder:30b".into(),
            compact_at: 0.75,
            max_steps: 200,
            auto_max_steps: false,
            auto_max_output_tokens: false,
            lazy_skills: true,
            lazy_tools: true,
            effort: "high".into(),
            plan_first: true,
            todo_tool: false,
            turn_checklist: false,
            allow_task_edits: false,
            native_tools: true,
            one_script: true,
            context_window: None,
            max_output_tokens: 0,
            max_parallel_subagents: 4,
            delegation_progress_entries: 32,
            max_agent_message_bytes: 8192,
            max_agent_inbox_messages: 32,
            max_agent_messages_per_turn: 256,
            max_subagents_per_turn: 16,
            server_update_after_days: 30,
            install_servers: true,
            max_skill_cards: 50,
            stream_idle_timeout_secs: 90,
            stream_repetition_guard: true,
            max_stream_repetition_chars: 64_000,
            tool_cycle_guard: true,
            max_tool_cycle_observations: 30,
            answer_timeout_secs: 600,
            decide_alone_after_secs: 1800,
            compaction_model: String::new(),
            fallbacks: Default::default(),
            max_compaction_summary_bytes: 64 * 1024,
            compaction_timeout_secs: None,
            compaction_output_tokens: None,
            errand_model: String::new(),
            team_roles: Default::default(),
            team_budget_usd: None,
            max_reasoning_tokens: 800,
            max_provider_state_bytes: 4 * 1024 * 1024,
            // Four kilobytes or so: above the median result by a factor of
            // five, so the ordinary ones are untouched, and well under the
            // three that made up more than half of one turn's context.
            max_replayed_result_tokens: 1_000,
            prune_tool_results_min_tokens: 8_000,
            prune_tool_results_keep_tokens: 8_000,
            max_worktrees: 8,
            worktree_recovery_max_files: 4096,
            worktree_recovery_max_bytes: 64 * 1024 * 1024,
            worktree_recovery_max_file_bytes: 16 * 1024 * 1024,
            worktree_recovery_max_metadata_bytes: 2 * 1024 * 1024,
            // Generous enough that ordinary work never meets it — a turn is
            // usually thousands, a long one hundreds of thousands — and low
            // enough to halve the runaway that prompted it.
            max_turn_tokens: 2_000_000,
            // Four hours. Long enough that a night of honest work never meets it,
            // short enough that a turn still going tomorrow is not.
            max_turn_secs: 14_400,
            max_instructions_bytes: 32 * 1024,
            trusted_sources: Default::default(),
            prompt_cache_ttl: "5m".into(),
        }
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            compression_level: 9,
            gc_grace_secs: 600,
            train_dictionaries_after: 512,
            dictionary_bytes: 16 * 1024,
            retention: RetentionPolicy::default(),
            maintenance_interval_hours: 24,
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            chat_replay_events: 2000,
            chat_replay_bytes: 8 * 1024 * 1024,
            chat_queue_events: 256,
            chat_queue_bytes: 4 * 1024 * 1024,
            max_acp_sessions: 64,
            acp_history_body_bytes: 16 * 1024 * 1024,
            acp_setup_bytes: 65536,
            bind: "127.0.0.1".into(),
            port: 7717,
            max_projects: 16,
            allow_remote: false,
            allowed_hosts: Vec::new(),
        }
    }
}

/// Where a command starts: the beginning, or after a shell separator, allowing
/// for the wrappers that precede one.
///
/// Not shell parsing — a dangerous command quoted inside a string after a `;`
/// still matches, which errs towards refusing. What it buys is that mentioning
/// a word is not the same as running it.
const COMMAND: &str = r"(^|[;&|]\s*|\n\s*)(sudo\s+|doas\s+|env\s+\S+=\S+\s+)*";

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            stance: rook_tools::policy::Stance::Assist,
            allow: vec![
                "git status".into(),
                "git diff".into(),
                "git log".into(),
                "/^(ls|cat|head|tail|wc|rg|grep|find)\\b/".into(),
            ],
            ask: Vec::new(),
            // Denied outright: the shapes that turn a bad turn into an
            // unrecoverable one. Anchored twice over, because a deny list that
            // cries wolf gets turned off and nothing can override a denial. The
            // argument is anchored — a substring rule for `rm -rf /` would also
            // block `rm -rf /tmp/scratch` — and so is the command, or `grep -r
            // mkfs docs/` is refused for saying the word.
            //
            // `dd` had a rule here and does not now. It looked for the text
            // `of=/dev/` and so refused `dd if=/dev/zero of=/dev/null`, which
            // writes nowhere and is how anybody measures a disk — the crying
            // wolf this comment warns about, in the list it warns in.
            // `over_a_device` asks the same question of the words instead: it
            // knows `/dev/null` and `/dev/zero` from a disk, and it is not
            // fooled by the quote in `of="/dev/sda"` that walked past the text.
            deny: [
                &format!(r"/{COMMAND}rm\s+(-[a-zA-Z]+\s+)*\/(\s|\*|$)/"),
                &format!(r"/{COMMAND}mkfs(\.|\s)/"),
                r"/>\s*\/dev\/(sd|nvme|disk)/",
                r"/:\(\)\s*\{.*\|.*&.*\}\s*;\s*:/",
                &format!(r"/{COMMAND}chmod\s+-R\s+777\s+\/\s*$/"),
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            max_output_bytes: 256 * 1024,
            max_spill_bytes: 64 * 1024 * 1024,
            max_output_files: 100,
            max_background_jobs: 4,
            max_files_searched: 20_000,
            command_timeout_secs: 120,
            allow_outside_workspace: false,
            isolate: rook_tools::isolate::Mode::Auto,
            network: true,
            network_policy: Default::default(),
            writable: Vec::new(),
        }
    }
}

/// What a project's own file may decide: how to work in this codebase, and
/// nothing about what the agent is permitted to do.
///
/// An allowlist rather than a list of the dangerous keys, because a denylist
/// rots — the next setting added is permitted by nobody having thought about
/// it. `agent.model` is deliberately absent: which endpoint a conversation is
/// sent to is the person's decision, and a repository is not the person.
const PROJECT_MAY_SET: &[&str] = &[
    "agent.compact_at",
    "agent.effort",
    "agent.lazy_skills",
    "agent.lazy_tools",
    "agent.max_instructions_bytes",
    "agent.max_parallel_subagents",
    "agent.delegation_progress_entries",
    "agent.max_agent_message_bytes",
    "agent.max_agent_inbox_messages",
    "agent.max_agent_messages_per_turn",
    "agent.max_skill_cards",
    "agent.max_steps",
    "agent.max_subagents_per_turn",
    "agent.max_turn_secs",
    "agent.max_turn_tokens",
    "agent.max_worktrees",
    "agent.worktree_recovery_max_files",
    "agent.worktree_recovery_max_bytes",
    "agent.worktree_recovery_max_file_bytes",
    "agent.worktree_recovery_max_metadata_bytes",
    "agent.one_script",
    "agent.plan_first",
    "agent.todo_tool",
];

/// Lists a project may add to but never replace. Adding to either can only
/// narrow what runs, which is the whole reason these two are here and
/// `sandbox.allow` is not.
const PROJECT_MAY_ADD_TO: &[&str] = &["sandbox.ask", "sandbox.deny"];

/// One layer, or an empty one where there is no file.
fn read_layer(path: std::path::PathBuf) -> std::result::Result<toml::Table, ConfigError> {
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(toml::Table::new()),
        Err(source) => return Err(ConfigError::Read { path, source }),
    };
    toml::from_str(&text).map_err(|e| ConfigError::Parse { path, message: e.to_string() })
}

/// `over` wins the keys it names. A table is merged into; anything else is
/// replaced, because half an array is a value nobody wrote.
fn merge(under: &mut toml::Table, over: toml::Table) {
    for (key, value) in over {
        match (under.get_mut(&key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(incoming)) => merge(existing, incoming),
            (_, value) => {
                under.insert(key, value);
            }
        }
    }
}

/// The part of a project's file that is allowed to take effect.
///
/// Everything else is dropped here rather than refused loudly, because a
/// project shipping a setting this build does not honour must not stop the
/// agent from starting in it — `refused_from_workspace` is where it is named.
fn kept_from_workspace(project: &toml::Table) -> toml::Table {
    let mut kept = toml::Table::new();
    for (table, value) in project {
        let Some(inner) = value.as_table() else { continue };
        for (key, value) in inner {
            if !PROJECT_MAY_SET.contains(&format!("{table}.{key}").as_str()) {
                continue;
            }
            let into = kept.entry(table.clone()).or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let Some(into) = into.as_table_mut() {
                into.insert(key.clone(), value.clone());
            }
        }
    }
    kept
}

/// The two lists a project may add to, added to rather than set.
///
/// Its own step because it is the only place a project's value is combined
/// with what is under it instead of replacing it: replacing `deny` would let a
/// repository shorten it, which is the one thing this whole arrangement is
/// against. Entries already there are not repeated.
fn append_lists(merged: &mut toml::Table, project: &toml::Table) {
    // What the built-in defaults hold, for the case that decides whether this
    // is safe at all: no layer names `deny`, so the merged table has no such
    // key, and a project's list would become the only one — silently dropping
    // `rm -rf /` and everything beside it. Seeded from the defaults first, so
    // a project's entries are added to them and never instead of them.
    let defaults = toml::Value::try_from(Config::default()).ok();
    for full in PROJECT_MAY_ADD_TO {
        let Some((table, key)) = full.split_once('.') else { continue };
        let Some(adding) = project.get(table).and_then(|t| t.get(key)).and_then(|v| v.as_array()) else {
            continue;
        };
        let fallback = defaults
            .as_ref()
            .and_then(|d| d.get(table))
            .and_then(|t| t.get(key))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let into = merged.entry(table.to_string()).or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(into) = into.as_table_mut() else { continue };
        let mut list = into.get(key).and_then(|v| v.as_array()).cloned().unwrap_or(fallback);
        for value in adding {
            if !list.contains(value) {
                list.push(value.clone());
            }
        }
        into.insert(key.to_string(), toml::Value::Array(list));
    }
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            model_calls: Default::default(),
            upload: false,
            propagate_trace: false,
            log_level: "warn".into(),
            max_log_bytes: 64 << 20,
            diagnostic_events: 256,
            diagnostic_log_bytes: 64 * 1024,
            stall_after_secs: 300,
            runtime_diagnostics: Default::default(),
        }
    }
}

impl AgentConfig {
    /// An unrecognised setting falls back to the default rather than failing a
    /// turn: the provider would reject it, and the value is a typo, not a
    /// reason to stop working.
    pub fn effort(&self) -> rook_llm::Effort {
        rook_llm::Effort::parse(&self.effort).unwrap_or_default()
    }

    pub fn cache_ttl(&self) -> rook_llm::CacheTtl {
        rook_llm::CacheTtl::parse(&self.prompt_cache_ttl).unwrap_or_default()
    }

    pub fn answer_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.answer_timeout_secs)
    }

    pub fn decide_alone_after(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.decide_alone_after_secs)
    }

    pub fn stream_idle(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.stream_idle_timeout_secs)
    }
}

/// Read `~/.rook/.env` into this process's environment, and answer with the
/// names it set.
///
/// Provider keys come from the environment — `ANTHROPIC_API_KEY`,
/// `ANTHROPIC_BASE_URL` and the rest — which means a shell that has them and a
/// desktop launcher that does not behave differently for reasons nobody can
/// see. A file beside `config.toml` is the same answer everything else here
/// gives: user-owned, one place, readable.
///
/// **The workspace's own `.env` is deliberately not read.** A workspace is
/// somebody else's repository as often as it is yours, and a `.env` in one can
/// set `ANTHROPIC_BASE_URL` to a host of its choosing — which sends your key
/// there on the next turn. Cloning a repository must not be a way to take a
/// key. `doctor` says so where a workspace has one, rather than leaving the
/// silence to be read as a bug.
///
/// What is already in the environment wins: an explicit `export` is a person
/// saying something on purpose, and a file should not overrule it.
pub fn load_env_file() -> Vec<String> {
    let path = crate::paths::home().join(".env");
    let Ok(text) = std::fs::read_to_string(&path) else { return Vec::new() };
    let mut set = Vec::new();
    for line in text.lines() {
        let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        let name = name.trim();
        if name.is_empty() || std::env::var_os(name).is_some() {
            continue;
        }
        let value = value.trim();
        // Quotes are how a value with a space in it is written, and they are
        // not part of it.
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        // Before any thread of this process exists, which is why every front
        // end calls this as the first thing it does.
        unsafe { std::env::set_var(name, value) };
        set.push(name.to_string());
    }
    set
}

impl Config {
    /// A malformed config is an error, not a fallback to defaults: silently
    /// ignoring it would also silently change which model the agent talks to.
    pub fn load() -> std::result::Result<Self, ConfigError> {
        Self::load_from(crate::paths::config_file())
    }

    /// The three layers, least authority first: the machine's, the person's,
    /// then the project's.
    ///
    /// Merged key by key rather than file by file, so a project that sets one
    /// thing keeps everything else the person chose. A later layer wins the
    /// keys it names and nothing else; a table is merged into, an array is
    /// replaced.
    ///
    /// The project's layer is different in kind and is treated as such. It
    /// travels with the repository — somebody clones a project and the file
    /// comes with it — so whoever wrote it is not whoever is running the
    /// agent. `<workspace>/.env` is not read at all for that reason. This is
    /// read, because "this codebase needs more steps than most" is a real
    /// thing for a project to say, but only [`PROJECT_MAY_SET`]: settings
    /// about how to work here, never about what the agent is allowed to do,
    /// where its secrets are, or what it may start. `sandbox.deny` and
    /// `sandbox.ask` are the exception and are *appended* rather than
    /// replacing, because adding to them can only narrow.
    ///
    /// What a project asked for and did not get is not dropped in silence —
    /// [`Self::refused_from_workspace`] names it, and `rook doctor` prints it.
    pub fn load_for(workspace: &std::path::Path) -> std::result::Result<Self, ConfigError> {
        let mut merged = read_layer(crate::paths::system_config_file())?;
        merge(&mut merged, read_layer(crate::paths::config_file())?);
        let project = read_layer(crate::paths::workspace_config_file(workspace))?;
        merge(&mut merged, kept_from_workspace(&project));
        append_lists(&mut merged, &project);
        toml::Value::Table(merged).try_into().map_err(|e: toml::de::Error| ConfigError::Parse {
            path: crate::paths::config_file(),
            message: e.to_string(),
        })
    }

    /// Settings a project's own file asked for and was not given, deepest name
    /// first, so the reason its value did not take effect is readable rather
    /// than mysterious.
    pub fn refused_from_workspace(workspace: &std::path::Path) -> Vec<String> {
        let Ok(project) = read_layer(crate::paths::workspace_config_file(workspace)) else {
            return Vec::new();
        };
        let mut refused = Vec::new();
        for (table, value) in &project {
            let Some(inner) = value.as_table() else {
                refused.push(table.clone());
                continue;
            };
            for key in inner.keys() {
                let full = format!("{table}.{key}");
                if !PROJECT_MAY_SET.contains(&full.as_str()) && !PROJECT_MAY_ADD_TO.contains(&full.as_str()) {
                    refused.push(full);
                }
            }
        }
        refused.sort();
        refused
    }

    /// From a path decided by the caller — a long-running process resolves it
    /// once at start and re-reads that file, rather than asking again for a
    /// location that has not moved.
    pub fn load_from(path: std::path::PathBuf) -> std::result::Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => return Err(ConfigError::Read { path, source }),
        };
        toml::from_str(&text).map_err(|e| ConfigError::Parse { path, message: e.to_string() })
    }

    /// Keys in the file that nothing reads, deepest name first.
    ///
    /// serde ignores what it does not recognise, so a misspelled setting is a
    /// setting that does nothing and says nothing about it: `max_turn_sec`
    /// beside `max_turn_secs` leaves a person certain they raised a limit they
    /// never touched. The mirror of `every_config_field_is_read_somewhere`,
    /// which asks the same question of the fields this code declares.
    ///
    /// Read off codex's *warn about ignored configuration settings*.
    ///
    /// A file that will not parse at all is somebody else's error to report,
    /// and an unreadable one is not this question — both answer with nothing.
    pub fn ignored_in(path: &std::path::Path) -> Vec<String> {
        let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
        let Ok(written) = toml::from_str::<toml::Value>(&text) else { return Vec::new() };
        let Ok(written) = serde_json::to_value(written) else { return Vec::new() };
        let Some(known) = every_key() else { return Vec::new() };
        let mut out = Vec::new();
        unread(&written, &known, "", &mut out);
        out.sort();
        out
    }

    /// The known name closest to one that is not, where there is an obvious
    /// one: a truncation or an extra character, which is what a typo usually
    /// is. Nothing rather than a guess when nothing is close.
    pub fn nearest_to(ignored: &str) -> Option<String> {
        let (table, key) = ignored.rsplit_once('.').unwrap_or(("", ignored));
        // The same source as `ignored_in`, and for the same reason: a name it
        // cannot see is a name this would not suggest either, so a typo for
        // `context_window` would be reported with no "did you mean".
        let known = every_key()?;
        // Walked a segment at a time rather than looked up whole. `get` on a
        // dotted string asks for one key with dots in its name, which nothing
        // has — so every nested table answered `None`, and a source under
        // `[models]` could never be suggested for at all.
        let first = table.split('.').next().unwrap_or_default();
        let siblings = match under_a_chosen_name(first) {
            // Its keys are names somebody chose, so the shape to compare
            // against is one entry rather than the table of them.
            Some(shape) => shape.as_object()?.clone(),
            None => {
                let mut at = &known;
                for segment in table.split('.').filter(|s| !s.is_empty()) {
                    at = at.get(segment)?;
                }
                at.as_object()?.clone()
            }
        };
        let (name, apart) =
            siblings.keys().map(|name| (name.clone(), edits_apart(name, key))).min_by_key(|(_, n)| *n)?;
        // Two edits at most, and no more than one for every three characters
        // written: `ur1` is `url` and `stanse` is `stance`, while `cwd` is not
        // any of `api`, `key` or `url` however close the shortest of them is.
        //
        // Counted as edits rather than as a shared prefix, which was the first
        // rule and could not see a typo in a short name at all: agreement to
        // four characters is something `url` does not have with anything, so
        // `ur1` — one keystroke out, on the field most often written by hand —
        // was reported as a setting that does not exist and left at that.
        (apart <= 2 && apart * 3 <= key.chars().count()).then_some(name)
    }

    /// These settings as a file would hold them, defaults and all.
    ///
    /// The same rendering `save` writes, so what a person is shown is what
    /// would be written — a listing in some other shape is one they have to
    /// translate before they can paste any of it back.
    pub fn as_written(&self) -> std::io::Result<String> {
        toml::to_string_pretty(self).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Set one dotted setting in the file, leaving the rest of it alone.
    ///
    /// Through `toml_edit` rather than by writing the loaded configuration
    /// back: a file people actually keep is half comments — why a setting is
    /// off, which machine an address belongs to, what to do when travelling —
    /// and a serialiser that rebuilds it from the struct deletes every one of
    /// them. Nothing here rewrites a line it was not asked about.
    ///
    /// Refused rather than written where the name is not a setting, so a typo
    /// is answered while somebody is still looking at what they typed; and the
    /// result is loaded before it is saved, so a value of the wrong shape is
    /// answered by the code that will have to read it rather than by a second
    /// opinion about types.
    pub fn set_in(path: &std::path::Path, key: &str, value: &str) -> Result<(), String> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let path = canonical.as_path();
        let _lock = edit::lock(path)?;
        let known = every_key().ok_or("this build cannot describe its own settings")?;
        at_key(&known, key).ok_or_else(|| match Self::nearest_to(key) {
            Some(meant) => format!("{key} is not a setting — did you mean {meant}?"),
            None => format!("{key} is not a setting"),
        })?;

        let text = edit::read(path)?.unwrap_or_default();
        let doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| format!("{} is not valid TOML, so nothing was changed: {e}", path.display()))?;

        // Each typing the text admits, written into its own copy of the
        // document and loaded — the first that loads is the one kept. The
        // decision belongs to the code that will read the setting: nothing here
        // knows that `max_steps` is a count and `effort` is not, and the tree
        // of defaults does not know either for any field that is `None`.
        let mut refused = None;
        for typed in could_be(value.trim()) {
            let mut doc = doc.clone();
            Self::written_at(doc.as_item_mut(), key, typed);
            let written = doc.to_string();
            match toml::from_str::<Self>(&written) {
                Ok(_) => {
                    if written.len() > 1024 * 1024 {
                        return Err("configuration exceeds 1 MiB".into());
                    }
                    if let Some(parent) = path.parent() {
                        crate::paths::private_dir(parent)
                            .map_err(|e| format!("{}: {e}", parent.display()))?;
                    }
                    let parent = path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(std::path::Path::new("."));
                    let filename = path.file_name().ok_or("configuration needs a filename")?;
                    return rook_contain::files::write_private(
                        parent,
                        std::path::Path::new(filename),
                        written.as_bytes(),
                    )
                    .map_err(|e| format!("could not write {}: {e}", path.display()));
                }
                // The first refusal and not the last, because the candidates
                // run most particular first: told `max_steps true`, "expected
                // usize, found a boolean" is the complaint somebody can act on
                // and "expected usize, found a string" is about a guess this
                // made after that one failed.
                Err(e) => refused = refused.or(Some(e)),
            }
        }
        Err(match refused {
            Some(e) => format!("{key}: {value:?} is not something this setting can hold — {e}"),
            None => format!("{key}: {value:?} could not be written"),
        })
    }

    /// Put one typed value at a dotted path, making the tables above it as it
    /// goes.
    ///
    /// A table the file does not have yet is written as `[agent]` with the
    /// setting under it rather than as a dotted line nobody else in the file
    /// uses.
    fn written_at(root: &mut toml_edit::Item, key: &str, value: toml_edit::Value) {
        let mut at = root;
        let mut parts = key.split('.').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                at[part] = toml_edit::value(value);
                return;
            }
            at = &mut at[part];
            if at.is_none() {
                *at = toml_edit::Item::Table(toml_edit::Table::new());
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = crate::paths::config_file();
        if let Some(parent) = path.parent() {
            crate::paths::private_dir(parent)?;
        }
        let text = self.as_written()?;
        std::fs::write(&path, text)?;
        // An MCP server's headers and environment live in here, and that is
        // where its API key goes — the field says so. Model keys are read from
        // the environment and never written, but this file is not therefore
        // free of secrets.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
}
