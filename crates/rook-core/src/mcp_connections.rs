//! Session-owned connections. A replacement is published only after discovery;
//! an agent already using the old catalog keeps its own connection alive.
use std::sync::{Arc, RwLock};

use futures_util::{StreamExt, stream};
use rook_mcp::{McpError, Server, ServerConfig, ToolDescriptor};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Advertise and host optional sandboxed MCP Apps.
    pub apps_enabled: bool,
    pub max_servers: usize,
    pub parallel_connects: usize,
    pub refresh_timeout_secs: u64,
    pub oauth_max_entries: usize,
    pub oauth_max_pending: usize,
    pub oauth_max_bytes: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            apps_enabled: false,
            max_servers: 32,
            parallel_connects: 4,
            refresh_timeout_secs: 30,
            oauth_max_entries: 64,
            oauth_max_pending: 16,
            oauth_max_bytes: 1048576,
        }
    }
}

impl Settings {
    pub fn error(self) -> Option<&'static str> {
        if !(1..=256).contains(&self.max_servers) {
            Some("mcp_connections.max_servers: expected 1..=256")
        } else if !(1..=32).contains(&self.parallel_connects) {
            Some("mcp_connections.parallel_connects: expected 1..=32")
        } else if !(1..=300).contains(&self.refresh_timeout_secs) {
            Some("mcp_connections.refresh_timeout_secs: expected 1..=300")
        } else if !(1..=64).contains(&self.oauth_max_pending) {
            Some("mcp_connections.oauth_max_pending: expected 1..=64")
        } else if !(1..=256).contains(&self.oauth_max_entries) {
            Some("mcp_connections.oauth_max_entries: expected 1..=256")
        } else if !(65536..=4194304).contains(&self.oauth_max_bytes) {
            Some("mcp_connections.oauth_max_bytes: expected 65536..=4194304")
        } else {
            None
        }
    }
}

type Connection = Arc<Server>;

struct Entry {
    name: String,
    enabled: bool,
    connecting: bool,
    transport: &'static str,
    installed: Option<Connection>,
    generation: u64,
    error: Option<&'static str>,
}

impl Entry {
    fn new(config: &ServerConfig) -> Self {
        Self {
            name: config.name.clone(),
            enabled: config.enabled,
            connecting: false,
            transport: if config.url.as_deref().is_some_and(|url| !url.is_empty()) {
                "http"
            } else {
                "stdio"
            },
            installed: None,
            generation: 0,
            error: None,
        }
    }
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    issue: Option<&'static str>,
    reconnecting: Option<String>,
    closed: bool,
}

/// This report deliberately contains no command, URL, headers, environment or
/// server-authored error text. A server can echo credentials in any response.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub servers: Vec<Status>,
    pub issue: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub name: String,
    pub transport: String,
    /// Installed catalog state, not a claim that an idle remote is still alive.
    pub state: String,
    pub reconnecting: bool,
    pub generation: u64,
    pub tools: usize,
    /// Resource support advertised by the installed connection, not a live probe.
    #[serde(default)]
    pub resources: bool,
    pub active_requests: usize,
    pub last_request_error: Option<String>,
    pub error: Option<String>,
    #[serde(default)]
    pub catalog: rook_mcp::CatalogStatus,
}

#[derive(Default)]
pub struct McpSession {
    pub(crate) apps: crate::mcp_apps::Pool,
    state: RwLock<State>,
    operation: tokio::sync::Mutex<()>,
    startup_cancel: tokio::sync::Notify,
    limits: Settings,
}

/// Owns an initial connection attempt, including before its future is polled.
/// Dropping it retires pending declarations without replacing connected servers.
pub struct Startup {
    session: Arc<McpSession>,
    configs: Vec<ServerConfig>,
    proxy: rook_llm::Proxy,
}

impl Startup {
    pub async fn run(mut self) {
        let configs = std::mem::take(&mut self.configs);
        self.session.initialize(configs, &self.proxy).await;
    }
}

impl Drop for Startup {
    fn drop(&mut self) {
        let mut state = self.session.state.write().unwrap_or_else(|e| e.into_inner());
        for entry in &mut state.entries {
            if entry.connecting {
                entry.connecting = false;
                entry.error = Some("initial connection cancelled; reconnect this server to try again");
            }
        }
    }
}

impl McpSession {
    /// No store lock is needed: probes and the long-lived frontends share the
    /// same admission and discovery rules.
    pub async fn connect<'a>(
        configs: impl IntoIterator<Item = &'a ServerConfig>,
        proxy: &rook_llm::Proxy,
        limits: Settings,
    ) -> Self {
        let (session, configs) = Self::prepare(configs, limits);
        session.initialize(configs, proxy).await;
        session
    }

    /// Declare bounded connection state immediately; the caller owns when to
    /// poll or cancel startup. Ready servers publish independently, in the
    /// original declaration order. Turns still take fixed catalog snapshots.
    pub fn start<'a>(
        configs: impl IntoIterator<Item = &'a ServerConfig>,
        proxy: rook_llm::Proxy,
        limits: Settings,
    ) -> (Arc<Self>, Startup) {
        let (session, configs) = Self::prepare(configs, limits);
        let session = Arc::new(session);
        let startup = Startup { session: session.clone(), configs, proxy };
        (session, startup)
    }

    fn prepare<'a>(
        configs: impl IntoIterator<Item = &'a ServerConfig>,
        limits: Settings,
    ) -> (Self, Vec<ServerConfig>) {
        let mut state = State::default();
        let configs = match admitted(configs, limits) {
            Err(issue) => {
                state.issue = Some(issue);
                Vec::new()
            }
            Ok(configs) => {
                let configs: Vec<ServerConfig> = configs.into_iter().cloned().collect();
                state.entries = configs
                    .iter()
                    .map(|config| {
                        let mut entry = Entry::new(config);
                        entry.connecting = config.enabled;
                        entry
                    })
                    .collect();
                configs
            }
        };
        (
            Self {
                state: RwLock::new(state),
                operation: Default::default(),
                startup_cancel: Default::default(),
                apps: Default::default(),
                limits,
            },
            configs,
        )
    }

    async fn initialize(&self, configs: Vec<ServerConfig>, proxy: &rook_llm::Proxy) {
        // Invalid settings and empty/disabled configurations must not create a
        // zero-capacity stream or postpone an otherwise ready local window.
        if !configs.iter().any(|config| config.enabled) {
            return;
        }
        let _operation = self.operation.lock().await;
        let mut pending =
            stream::iter(
                configs.into_iter().enumerate().filter(|(_, c)| c.enabled).map(
                    |(index, config)| async move { (index, candidate(&config, proxy, self.limits).await) },
                ),
            )
            .buffer_unordered(self.limits.parallel_connects);
        loop {
            if self.state.read().unwrap_or_else(|e| e.into_inner()).closed {
                return;
            }
            let next = tokio::select! {
                _ = self.startup_cancel.notified() => return,
                next = pending.next() => next,
            };
            let Some((index, result)) = next else { return };
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return;
            }
            if let Some(entry) = state.entries.get_mut(index) {
                entry.connecting = false;
                match result {
                    Ok(connection) => {
                        entry.installed = Some(connection);
                        entry.generation = 1;
                    }
                    Err(error) => entry.error = Some(error),
                }
            }
        }
    }

    pub fn pending_connections(&self) -> usize {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .iter()
            .filter(|entry| entry.connecting)
            .count()
    }

    /// A fixed snapshot for one turn: swapping the manager cannot move an
    /// already-approved invocation onto a different server halfway through.
    pub fn servers(&self) -> Vec<(Arc<Server>, Vec<ToolDescriptor>)> {
        self.bound_servers().into_iter().map(|(server, _, tools)| (server, tools)).collect()
    }

    pub(crate) fn bound_servers(&self) -> Vec<(Arc<Server>, u64, Vec<ToolDescriptor>)> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .iter()
            .filter_map(|entry| entry.installed.as_ref())
            .map(|server| {
                let (generation, tools) = server.cached_tools().unwrap_or_else(|| (0, Vec::new()));
                (server.clone(), generation, tools)
            })
            .collect()
    }

    pub fn failures(&self) -> Vec<(String, String)> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        let mut failures: Vec<_> = state
            .entries
            .iter()
            .filter_map(|entry| entry.error.map(|error| (entry.name.clone(), error.to_owned())))
            .collect();
        if let Some(issue) = state.issue {
            failures.push(("MCP".into(), issue.into()));
        }
        failures
    }

    pub(crate) fn connection_generation(&self, server: &Arc<Server>) -> Option<u64> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        state
            .entries
            .iter()
            .find(|entry| entry.installed.as_ref().is_some_and(|current| Arc::ptr_eq(current, server)))
            .map(|entry| entry.generation)
    }

    pub fn tool_count(&self) -> usize {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .iter()
            .filter_map(|entry| entry.installed.as_ref())
            .map(|server| server.catalog_status().tools)
            .sum()
    }

    pub fn report(&self) -> Report {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        Report {
            issue: state.issue.map(str::to_owned),
            servers: state
                .entries
                .iter()
                .map(|entry| {
                    let catalog =
                        entry.installed.as_ref().map(|server| server.catalog_status()).unwrap_or_default();
                    Status {
                        name: entry.name.clone(),
                        transport: entry.transport.into(),
                        state: if state.closed {
                            "closed"
                        } else if !entry.enabled {
                            "disabled"
                        } else if entry.connecting {
                            "connecting"
                        } else if entry.installed.is_some() {
                            "connected"
                        } else {
                            "failed"
                        }
                        .into(),
                        reconnecting: state.reconnecting.as_deref() == Some(&entry.name),
                        generation: entry.generation,
                        tools: catalog.tools,
                        resources: entry.installed.as_ref().is_some_and(|server| server.has_resources()),
                        active_requests: entry
                            .installed
                            .as_ref()
                            .map_or(0, |server| server.active_requests()),
                        last_request_error: entry
                            .installed
                            .as_ref()
                            .and_then(|server| server.last_request_error())
                            .map(str::to_owned),
                        error: entry.error.map(str::to_owned),
                        catalog,
                    }
                })
                .collect(),
        }
    }

    /// Reload only trusted declarations. Config edits apply to the selected
    /// connection without rebuilding language servers or the conversation.
    pub async fn reconnect_in(&self, workspace: &std::path::Path, name: &str) -> Result<Report, String> {
        let config = crate::Config::load_for(workspace)
            .map_err(|_| "could not load configuration; run rook config check".to_owned())?;
        let (plugins, errors) = crate::plugins::discover(workspace);
        if !errors.is_empty() {
            return Err("could not load trusted plugin declarations; check installed plugin manifests".into());
        }
        let servers: Vec<_> = config
            .mcp
            .iter()
            .chain(plugins.iter().flat_map(|p| &p.mcp))
            .map(|s| s.for_workspace(workspace))
            .collect();
        self.reconnect(name, &servers, &config.proxy.for_mcp()).await.map_err(str::to_owned)
    }

    pub async fn reconnect<'a>(
        &self,
        name: &str,
        configs: impl IntoIterator<Item = &'a ServerConfig>,
        proxy: &rook_llm::Proxy,
    ) -> Result<Report, &'static str> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| "an MCP connection change is already running; try again when it finishes")?;
        let configs = admitted(configs, self.limits)?;
        let config = configs
            .into_iter()
            .find(|config| config.name == name)
            .ok_or("server is not configured; add it with rook config edit first")?;
        {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return Err("MCP session is closed; open a new session");
            }
            if state.entries.iter().any(|entry| entry.connecting) {
                return Err("initial MCP connections are still running; wait for them before reconnecting");
            }
            if !state.entries.iter().any(|entry| entry.name == name) {
                if state.entries.len() >= self.limits.max_servers {
                    return Err(
                        "MCP session is full; restart after removing unused declarations or increase mcp_connections.max_servers",
                    );
                }
                state.entries.push(Entry::new(config));
            }
            state.reconnecting = Some(name.to_owned());
        }
        // Cancellation, timeout and early return must all clear the busy mark.
        let _reset = ResetBusy(&self.state);
        let result =
            if config.enabled { candidate(config, proxy, self.limits).await.map(Some) } else { Ok(None) };
        {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            if state.closed {
                return Err("MCP session is closed; open a new session");
            }
            let entry = state
                .entries
                .iter_mut()
                .find(|entry| entry.name == name)
                .ok_or("MCP declaration disappeared; retry the connection change")?;
            match result {
                Ok(connection) => {
                    // Dropping our Arc does not shut down tools still held by an
                    // active turn. Never replay a tool call during replacement.
                    *entry = Entry {
                        installed: connection,
                        generation: entry.generation.saturating_add(1),
                        ..Entry::new(config)
                    };
                    state.issue = None;
                }
                Err(error) => {
                    entry.error = Some(error);
                    return Err(error);
                }
            }
            state.reconnecting = None;
        }
        Ok(self.report())
    }

    pub async fn shutdown(&self) {
        {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            for entry in &mut state.entries {
                entry.connecting = false;
            }
        }
        self.startup_cancel.notify_one();
        let _operation = self.operation.lock().await;
        let servers: Vec<_> = {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            state.entries.iter_mut().filter_map(|entry| entry.installed.take()).collect()
        };
        for server in servers {
            server.shutdown().await;
        }
    }
}

struct ResetBusy<'a>(&'a RwLock<State>);
impl Drop for ResetBusy<'_> {
    fn drop(&mut self) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).reconnecting = None;
    }
}

pub(crate) fn admitted<'a>(
    configs: impl IntoIterator<Item = &'a ServerConfig>,
    limits: Settings,
) -> Result<Vec<&'a ServerConfig>, &'static str> {
    if let Some(error) = limits.error() {
        return Err(error);
    }
    let mut kept: Vec<&ServerConfig> = Vec::new();
    for config in configs {
        if kept.len() == limits.max_servers {
            return Err(
                "too many MCP declarations; increase mcp_connections.max_servers or remove unused servers",
            );
        }
        if config.name.trim().is_empty()
            || config.name.len() > 256
            || config.name.chars().any(char::is_control)
        {
            return Err("MCP names must be nonempty, at most 256 bytes and contain no control characters");
        }
        if kept.iter().any(|previous| previous.name == config.name) {
            return Err("duplicate MCP server name; give each configured or plugin server a unique name");
        }
        kept.push(config);
    }
    Ok(kept)
}

async fn candidate(
    config: &ServerConfig,
    proxy: &rook_llm::Proxy,
    limits: Settings,
) -> Result<Connection, &'static str> {
    let mut declared = config.clone();
    declared.apps = limits.apps_enabled;
    let config = &declared;
    let token = crate::mcp_auth::credentials(config, proxy, limits)?;
    let server = Arc::new(
        match token {
            Some(token) => Server::connect_with_token(config, proxy, Some(token)).await,
            None => Server::connect(config, proxy).await,
        }
        .map_err(safe_error)?,
    );
    // Resources-only servers need not implement tools/list. Legacy servers
    // omitting capabilities still receive the original discovery probe.
    if !(server.has_resources() && server.info().capabilities.get("tools").is_none()) {
        // The server owns the complete cached snapshot. Do not retain an
        // obsolete startup copy after later notification-driven publications.
        server.list_tools().await.map_err(safe_error)?;
    }
    Ok(server)
}

fn safe_error(error: McpError) -> &'static str {
    match error {
        McpError::Unauthorized { .. } => "authentication required; configure this server's credentials",
        McpError::Spawn { .. } => {
            "could not start server; check command, working directory and executable permissions"
        }
        McpError::Transport { .. } | McpError::Closed { .. } => {
            "connection failed; check server availability and transport configuration"
        }
        McpError::Timeout { .. } => {
            "server did not finish startup or discovery within its configured timeout"
        }
        McpError::Decode { .. } => {
            "invalid or oversized catalog/protocol response; check server configuration and catalog limits"
        }
        McpError::Rpc { .. } => "server refused initialization or discovery; check its configuration",
        McpError::NotConfigured { .. } => "set command or url with rook config edit, or disable this server",
    }
}
