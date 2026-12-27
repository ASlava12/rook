//! A Model Context Protocol client.
//!
//! MCP is JSON-RPC 2.0, carried either over a subprocess's pipes or over HTTP.
//! The direct transports serve handshake, tool discovery/calls and explicit
//! resource/template discovery and reads. See the original SDK decision and
//! its subsequent scope notes in `docs/adr/0008-hand-written-mcp-client.md`.

#![warn(clippy::string_slice)]
//
// Indexing a `&str` by a computed byte panics when the byte is inside a
// character, and under `panic = "abort"` that is the whole process. One did:
// `start byte index 8185 is not a char boundary; it is inside 'т'` ended a
// daemon and the half-hour turn it was holding. CLAUDE.md had the rule and
// nothing asked the compiler, which knows the types and can tell a `String`
// from a `Vec` where a guard reading the text never could.
//
// On here rather than for the whole workspace, because the workspace slices its
// own ASCII in eighty places and a warning allowed eighty times is decoration.
// This is where the text comes from outside — a model, a server, the web — and
// so where the characters wider than a byte actually arrive. A slice here
// either uses an index the code just found, and says so, or it is a crash
// waiting for somebody who does not write in English.
mod catalog;
pub mod elicitation;
pub mod http;
pub mod oauth;
pub mod protocol;
mod reap;
mod resources;
pub mod stdio;
pub mod transport;

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use transport::Transport;

pub use catalog::CatalogStatus;
pub use protocol::{Content, PROTOCOL_VERSION, RpcError, ServerInfo, ToolDescriptor, ToolResult};
pub use resources::{ResourceContent, ResourcePage, ResourceRead};

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("could not start {command:?}: {source}")]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{server}: transport error: {message}")]
    Transport { server: String, message: String },
    #[error("{server}: {method} returned an error: {} (code {})", .error.message, .error.code)]
    Rpc { server: String, method: String, error: RpcError },
    #[error("{server}: {method} did not answer within {}s{}", timeout.as_secs(), last_words(said))]
    Timeout { server: String, method: String, timeout: Duration, said: String },
    #[error("{server}: the server exited{}", last_words(said))]
    Closed { server: String, said: String },
    #[error("{server}: could not parse the response to {method}: {message}")]
    Decode { server: String, method: String, message: String },
    #[error("{server}: needs either a command or a url")]
    NotConfigured { server: String },
    #[error(
        "{server}: the server wants authentication and this connection has none{}\n\
         Credentials go in the `[[mcp]]` table for it: `headers = {{ Authorization = \"Bearer …\" }}`.",
        challenged(offered)
    )]
    Unauthorized { server: String, offered: Vec<String> },
}

/// What the server said it would accept, verbatim and all of it.
///
/// `WWW-Authenticate` may appear more than once, and the one that matters is
/// not always the first: a server offering both Bearer and something else
/// names the authorisation server in only one of them. Dropping the rest — or
/// the header entirely, which is what reporting the status alone does — leaves
/// a person with "401" and nowhere to go.
fn challenged(offered: &[String]) -> String {
    match offered {
        [] => String::new(),
        challenges => format!(", and offers: {}", challenges.join("; ")),
    }
}

fn trace_params(mut params: serde_json::Value, trace: &rook_llm::TraceContext) -> serde_json::Value {
    if let Some(parent) = trace.traceparent() {
        params["_meta"] = serde_json::json!({"traceparent":parent});
    }
    params
}

/// A failing subprocess explains itself on stderr and nowhere else — the
/// protocol reports only that the pipe closed — so what it said is carried into
/// the error rather than left in a debug log nobody has enabled. Empty for a
/// server that said nothing, and for HTTP, which has no such channel.
fn last_words(said: &str) -> String {
    match said.is_empty() {
        true => String::new(),
        false => format!(", last saying: {said}"),
    }
}

impl McpError {
    /// The pipe, not the server: something a restart could fix. A server that
    /// answered — with an rpc error, or an unparseable response — is working,
    /// and restarting it would only throw the answer away.
    pub fn is_transport(&self) -> bool {
        matches!(self, McpError::Transport { .. } | McpError::Closed { .. })
    }
}

pub type Result<T> = std::result::Result<T, McpError>;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ServerConfig {
    #[serde(skip)]
    pub apps: bool,
    pub name: String,
    /// A subprocess to speak to over its pipes.
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: Option<String>,
    /// An HTTP endpoint, used instead of `command` when set.
    pub url: Option<String>,
    /// Extra headers for the HTTP transport, which is where an API key goes.
    pub headers: HashMap<String, String>,
    pub oauth: oauth::OAuthConfig,
    /// A server that never completes the handshake must fail fast rather than
    /// stalling the agent's startup.
    pub startup_timeout_secs: u64,
    pub call_timeout_secs: u64,
    /// Shared stdio process admission, including drivers retained for cleanup.
    /// Applied before spawning; a process owns its cleanup capacity until reaped.
    pub stdio_max_processes: usize,
    /// Whole-catalog limits apply across tools/list pages, before retaining descriptors.
    pub catalog_max_bytes: usize,
    pub catalog_max_tools: usize,
    pub catalog_max_pages: usize,
    pub catalog_timeout_secs: u64,
    /// Refresh negotiated tool-list changes without replacing the connection.
    pub refresh_tools: bool,
    pub enabled: bool,
}

impl ServerConfig {
    /// Bind an opt-in stdio server at connection time. Daemon projects share
    /// configuration, so the launch directory cannot identify the current project.
    pub fn for_workspace(&self, workspace: &std::path::Path) -> Self {
        let mut server = self.clone();
        if let Some(value) = server.env.get_mut("ROOK_MCP_WORKSPACE")
            && value == "{workspace}"
        {
            *value = std::path::absolute(workspace)
                .ok()
                .and_then(|path| path.into_os_string().into_string().ok())
                .unwrap_or_default();
        }
        server
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            apps: false,
            command: String::new(),
            args: Vec::new(),
            env: HashMap::new(),
            cwd: None,
            url: None,
            headers: HashMap::new(),
            oauth: Default::default(),
            startup_timeout_secs: 20,
            call_timeout_secs: 120,
            stdio_max_processes: 128,
            catalog_max_bytes: 8 * 1024 * 1024,
            catalog_max_tools: 4096,
            catalog_max_pages: 64,
            catalog_timeout_secs: 30,
            refresh_tools: false,
            enabled: true,
        }
    }
}

pub struct Server {
    catalog_clock: std::sync::Arc<catalog::Clock>,
    catalog_cache: catalog::Cache,
    calls: tokio::sync::RwLock<()>,
    name: String,
    info: ServerInfo,
    /// Replaceable, because a subprocess that dies would otherwise take its
    /// tools out for the rest of the run: every later call returned the same
    /// transport error and nothing tried again.
    transport: tokio::sync::RwLock<Box<dyn Transport>>,
    call_timeout: Duration,
    config: ServerConfig,
    /// How this server is reached, kept for the restart that builds the
    /// transport again.
    proxy: rook_llm::Proxy,
    restarts: std::sync::atomic::AtomicU32,
    active: std::sync::atomic::AtomicUsize,
    last_error: std::sync::atomic::AtomicU8,
    token: Option<std::sync::Arc<dyn oauth::TokenSource>>,
}

/// Enough to survive a crash and a restart loop's first turns, and few enough
/// that a server dying on every call is not respawned on every call.
const MOST_RESTARTS: u32 = 3;

impl Server {
    /// Connect and complete the MCP handshake, over whichever transport the
    /// configuration describes.
    pub async fn connect(config: &ServerConfig, proxy: &rook_llm::Proxy) -> Result<Self> {
        Self::connect_with_token(config, proxy, None).await
    }

    pub async fn connect_with_token(
        config: &ServerConfig,
        proxy: &rook_llm::Proxy,
        token: Option<std::sync::Arc<dyn oauth::TokenSource>>,
    ) -> Result<Self> {
        if let Some(message) = config.catalog_error().or_else(|| config.oauth.error()) {
            return Err(McpError::Decode {
                server: config.name.clone(),
                method: "configuration".into(),
                message: message.into(),
            });
        }
        let catalog_clock = std::sync::Arc::new(catalog::Clock::default());
        let transport = Self::transport_for(config, proxy, token.clone(), catalog_clock.clone())?;
        let info = Self::handshake(transport.as_ref(), config).await?;
        catalog_clock.negotiate(
            info.capabilities.pointer("/tools/listChanged").and_then(serde_json::Value::as_bool)
                == Some(true),
        );
        if config.refresh_tools
            && info.capabilities.pointer("/tools/listChanged").and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            transport.watch_catalog(Duration::from_secs(config.startup_timeout_secs.clamp(1, 300)));
        }
        Ok(Self {
            catalog_clock,
            catalog_cache: Default::default(),
            calls: tokio::sync::RwLock::new(()),
            name: config.name.clone(),
            info,
            transport: tokio::sync::RwLock::new(transport),
            call_timeout: Duration::from_secs(config.call_timeout_secs),
            config: config.clone(),
            // Kept because a restart builds the transport again, and a server
            // that came back without its proxy would be one nobody could reach
            // after the first crash.
            proxy: proxy.clone(),
            restarts: std::sync::atomic::AtomicU32::new(0),
            active: std::sync::atomic::AtomicUsize::new(0),
            last_error: std::sync::atomic::AtomicU8::new(0),
            token,
        })
    }

    fn transport_for(
        config: &ServerConfig,
        proxy: &rook_llm::Proxy,
        token: Option<std::sync::Arc<dyn oauth::TokenSource>>,
        catalog_clock: std::sync::Arc<catalog::Clock>,
    ) -> Result<Box<dyn Transport>> {
        match config.url.as_deref() {
            Some(url) if !url.is_empty() => Ok(Box::new(http::Http::new(
                &config.name,
                url,
                &config.headers,
                proxy,
                token,
                catalog_clock,
            )?)),
            // A server this machine starts and talks to over its own pipes has
            // no network between the two, so there is nothing for a proxy to
            // sit in.
            _ if !config.command.trim().is_empty() => {
                Ok(Box::new(stdio::Stdio::spawn(config, catalog_clock)?))
            }
            _ => Err(McpError::NotConfigured { server: config.name.clone() }),
        }
    }

    /// Straight at the transport, never through the retrying path: a server
    /// that cannot complete its handshake is not one a restart brings back, and
    /// routing this through `request_with` would have restart call connect call
    /// restart.
    async fn handshake(transport: &dyn Transport, config: &ServerConfig) -> Result<ServerInfo> {
        let timeout = Duration::from_secs(config.startup_timeout_secs);
        tokio::time::timeout(timeout, async {
            let mut capabilities = serde_json::json!({ "tools": {}, "elicitation":{"form":{},"url":{}} });
            if config.apps { capabilities["extensions"] = serde_json::json!({"io.modelcontextprotocol/ui":{"mimeTypes":["text/html;profile=mcp-app"]}}); }
            let message = transport
                .request(
                    "initialize",
                    Some(serde_json::json!({
                        "protocolVersion": protocol::PROTOCOL_VERSION,
                        "capabilities": capabilities,
                        "clientInfo": { "name": "rook", "version": env!("CARGO_PKG_VERSION") },
                    })),
                    Duration::from_secs(config.startup_timeout_secs),
                )
                .await?;
            if let Some(error) = message.error {
                return Err(McpError::Rpc {
                    server: config.name.clone(),
                    method: "initialize".into(),
                    error,
                });
            }
            let info: ServerInfo = serde_json::from_value(message.result.unwrap_or(serde_json::Value::Null))
                .map_err(|e| McpError::Decode {
                    server: config.name.clone(),
                    method: "initialize".into(),
                    message: e.to_string(),
                })?;
            transport.negotiated(&info.protocol_version)?;
            transport.notify("notifications/initialized", None).await?;
            Ok(info)
        })
        .await
        .map_err(|_| McpError::Timeout {
            server: config.name.clone(),
            method: "initialize".into(),
            timeout,
            said: String::new(),
        })?
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Requests currently using this connection, including catalog discovery.
    pub fn active_requests(&self) -> usize {
        self.active.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Last completed request only; status reads do not probe an idle server.
    /// Server-authored text is excluded because it may echo secrets.
    pub fn last_request_error(&self) -> Option<&'static str> {
        match self.last_error.load(std::sync::atomic::Ordering::Relaxed) {
            0 => None,
            1 => Some("authentication required"),
            2 => Some("tool outcome unknown; inspect its effects before calling again"),
            3 => Some("connection failed; check server availability or reconnect"),
            4 => Some("request timed out"),
            5 => Some("server refused the request"),
            _ => Some("invalid protocol response or configuration"),
        }
    }

    pub fn info(&self) -> &ServerInfo {
        &self.info
    }

    pub async fn child_pid(&self) -> Option<u32> {
        self.transport.read().await.child_pid()
    }

    pub async fn call_tool(&self, tool: &str, arguments: &serde_json::Value) -> Result<ToolResult> {
        self.request("tools/call", Some(serde_json::json!({ "name": tool, "arguments": arguments }))).await
    }

    pub async fn call_tool_interactive(
        &self,
        tool: &str,
        arguments: &serde_json::Value,
        context: &elicitation::Interaction,
    ) -> Result<ToolResult> {
        self.request_interactive(
            "tools/call",
            serde_json::json!({"name":tool,"arguments":arguments}),
            context,
        )
        .await
    }

    async fn request_interactive<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        mut params: serde_json::Value,
        context: &elicitation::Interaction,
    ) -> Result<T> {
        let lease_error = |_| McpError::Timeout {
            server: self.name.clone(),
            method: method.into(),
            timeout: self.call_timeout,
            said: String::new(),
        };
        // HTTP callbacks arrive on their own POST stream. Stdio has a shared
        // pipe, so only one invocation may own its uncorrelated callbacks.
        let (_shared, _exclusive) = if self.config.url.is_some() {
            (
                Some(tokio::time::timeout(self.call_timeout, self.calls.read()).await.map_err(lease_error)?),
                None,
            )
        } else {
            (
                None,
                Some(tokio::time::timeout(self.call_timeout, self.calls.write()).await.map_err(lease_error)?),
            )
        };
        if let Some(trace) = &context.trace {
            params = trace_params(params, trace);
        }
        let reusable = { self.transport.read().await.reusable() };
        if !reusable && !self.restart().await {
            return Err(McpError::Closed { server: self.name.clone(), said: String::new() });
        }
        self.active.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _active = ActiveRequest(&self.active);
        let result = self
            .transport
            .read()
            .await
            .request_interactive(method, Some(params), self.call_timeout, context.elicitor.clone())
            .await
            .and_then(|message| self.decode(method, message));
        self.record_status(method, &result);
        result
    }

    pub async fn call_tool_traced(
        &self,
        tool: &str,
        arguments: &serde_json::Value,
        trace: &rook_llm::TraceContext,
    ) -> Result<ToolResult> {
        self.request(
            "tools/call",
            Some(trace_params(serde_json::json!({"name":tool,"arguments":arguments}), trace)),
        )
        .await
    }

    pub async fn shutdown(&self) {
        self.transport.read().await.shutdown().await;
    }

    async fn request<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<T> {
        self.request_with(method, params, self.call_timeout).await
    }

    /// Replace a dead transport, up to a few times per run. `false` when the
    /// cap is reached or the server will not come back, and then the caller
    /// reports what actually went wrong.
    async fn restart(&self) -> bool {
        use std::sync::atomic::Ordering;
        if self.restarts.fetch_add(1, Ordering::Relaxed) >= MOST_RESTARTS {
            return false;
        }
        let Ok(fresh) =
            Self::transport_for(&self.config, &self.proxy, self.token.clone(), self.catalog_clock.clone())
        else {
            return false;
        };
        let Ok(info) = Self::handshake(fresh.as_ref(), &self.config).await else {
            return false;
        };
        let mut transport = self.transport.write().await;
        self.catalog_clock.negotiate(
            info.capabilities.pointer("/tools/listChanged").and_then(serde_json::Value::as_bool)
                == Some(true),
        );
        if self.config.refresh_tools
            && info.capabilities.pointer("/tools/listChanged").and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            fresh.watch_catalog(Duration::from_secs(self.config.startup_timeout_secs.clamp(1, 300)));
        }
        tracing::warn!(server = %self.name, "restarted after a transport failure");
        *transport = fresh;
        self.catalog_clock.changed();
        true
    }

    async fn request_with<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        timeout: Duration,
    ) -> Result<T> {
        let _lease =
            tokio::time::timeout(timeout, self.calls.read()).await.map_err(|_| McpError::Timeout {
                server: self.name.clone(),
                method: method.into(),
                timeout,
                said: String::new(),
            })?;
        self.active.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _active = ActiveRequest(&self.active);
        let result = self.request_inner(method, params, timeout).await;
        self.record_status(method, &result);
        result
    }

    fn record_status<T>(&self, method: &str, result: &Result<T>) {
        let code = match result {
            Ok(_) => 0,
            Err(McpError::Unauthorized { .. }) => 1,
            Err(error)
                if method == "tools/call"
                    && (error.is_transport() || matches!(error, McpError::Timeout { .. })) =>
            {
                2
            }
            Err(error) if error.is_transport() => 3,
            Err(McpError::Timeout { .. }) => 4,
            Err(McpError::Rpc { .. }) => 5,
            Err(_) => 6,
        };
        self.last_error.store(code, std::sync::atomic::Ordering::Relaxed);
    }

    async fn request_inner<T: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
        timeout: Duration,
    ) -> Result<T> {
        let reusable = { self.transport.read().await.reusable() };
        if !reusable && !self.restart().await {
            return Err(McpError::Closed { server: self.name.clone(), said: String::new() });
        }
        // Bound, so the read guard is dropped before the arms below run: a
        // guard in the scrutinee lives to the end of the match, and `restart`
        // wants the write side of the same lock.
        let first = self.transport.read().await.request(method, params.clone(), timeout).await;
        let message = match first {
            Ok(message) => message,
            // A dead subprocess is worth one restart and one retry. Anything the
            // server itself answered — an rpc error, a decode failure — is the
            // server working, and restarting it would only lose the answer.
            Err(e)
                if e.is_transport()
                    && !matches!(method, "tools/call" | "resources/read")
                    && self.restart().await =>
            {
                self.transport.read().await.request(method, params, timeout).await?
            }
            Err(e) if matches!(method, "tools/call" | "resources/read") && e.is_transport() => {
                // Repair the connection for a later explicit call, without
                // repeating an action whose result was lost.
                self.restart().await;
                return Err(McpError::Transport {
                    server: self.name.clone(),
                    message: format!(
                        "{method} outcome is unknown; it may have completed and was not retried: {e}"
                    ),
                });
            }
            Err(e) => return Err(e),
        };
        self.decode(method, message)
    }

    fn decode<T: for<'de> Deserialize<'de>>(&self, method: &str, message: protocol::Incoming) -> Result<T> {
        if let Some(error) = message.error {
            return Err(McpError::Rpc { server: self.name.clone(), method: method.into(), error });
        }
        serde_json::from_value(message.result.unwrap_or(serde_json::Value::Null)).map_err(|e| {
            McpError::Decode { server: self.name.clone(), method: method.into(), message: e.to_string() }
        })
    }
}

struct ActiveRequest<'a>(&'a std::sync::atomic::AtomicUsize);
impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}
