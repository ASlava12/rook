//! Offline checks shared by the configuration editor and command line.
use super::Config;

impl Config {
    /// Structural errors only. This never opens the store, resolves credentials,
    /// spawns configured programs or contacts a provider. Loading stays separate
    /// so a broken file can still be inspected and repaired.
    pub fn validation_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        if !(1..=36500).contains(&self.memory.sleep_days) {
            errors.push("memory.sleep_days must be between 1 and 36500".into());
        }
        errors.extend(self.telemetry.runtime_diagnostics.errors());
        if let Some(usd) = self.agent.team_budget_usd
            && let Err(why) = crate::team_budget::Ledger::new(usd)
        {
            errors.push(why.to_string());
        }
        errors.extend(self.remote_agents.errors());
        for (route, alias) in &self.remote_agents.worker_models {
            if let Err(why) = crate::models::worker_destination(self, alias) {
                errors.push(format!("remote_agents.worker_models.{route}: {why}"));
            }
        }
        for route in &self.remote_agents.routes {
            if !self.inbound.enabled || !self.inbound.routes.contains_key(route) {
                errors.push(format!(
                    "remote_agents.routes: {route} requires an existing enabled inbound route"
                ));
            }
        }
        if let Err(error) = self.sandbox.network_policy.validate() {
            errors.push(error);
        }
        if self.sandbox.network_policy.enabled
            && (!self.sandbox.network
                || self.sandbox.isolate == rook_tools::isolate::Mode::Off
                || !self.execution_environment.local())
        {
            errors.push(
                "sandbox.network_policy requires local execution, network=true and isolate auto/required"
                    .into(),
            );
        }

        if self.sandbox.network_policy.enabled && !self.hooks.is_empty() {
            errors.push("sandbox.network_policy does not support uncontained hooks".into());
        }
        if let Err(error) = self.documents.validate() {
            errors.push(error.to_string());
        }
        for (name, value, low, high) in [
            ("max_agent_message_bytes", self.agent.max_agent_message_bytes, 0, 65536),
            ("max_agent_inbox_messages", self.agent.max_agent_inbox_messages, 0, 256),
            ("max_agent_messages_per_turn", self.agent.max_agent_messages_per_turn, 0, 4096),
            ("delegation_progress_entries", self.agent.delegation_progress_entries, 1, 128),
            ("worktree_recovery_max_files", self.agent.worktree_recovery_max_files, 1, 65536),
            ("worktree_recovery_max_bytes", self.agent.worktree_recovery_max_bytes, 1, 256 * 1024 * 1024),
            (
                "worktree_recovery_max_file_bytes",
                self.agent.worktree_recovery_max_file_bytes,
                1,
                64 * 1024 * 1024,
            ),
            (
                "worktree_recovery_max_metadata_bytes",
                self.agent.worktree_recovery_max_metadata_bytes,
                1024,
                16 * 1024 * 1024,
            ),
        ] {
            if !(low..=high).contains(&value) {
                errors.push(format!("agent.{name}: expected {low}..={high}"));
            }
        }
        if self.agent.compaction_timeout_secs.is_some_and(|v| !(1..=86400).contains(&v)) {
            errors.push("agent.compaction_timeout_secs: expected 1..=86400 or omit".into());
        }
        if self.agent.compaction_output_tokens.is_some_and(|v| !(128..=131072).contains(&v)) {
            errors.push("agent.compaction_output_tokens: expected 128..=131072 or omit".into());
        }
        errors.extend(self.agent.fallbacks.errors(self));
        errors.extend(self.price_catalog.errors());
        if let Err(error) = self.project_graph.validate() {
            errors.push(error.into());
        }
        errors.extend(self.review.errors());
        errors.extend(self.shell_undo.errors());
        errors.extend(self.experiments.errors());
        errors.extend(self.learning.errors());
        errors.extend(self.execution_environment.errors());
        errors.extend(self.inbound.errors());
        errors.extend(self.telegram.errors());
        errors.extend(self.composite_recipes.errors());
        errors.extend(self.acp_executor.errors());
        if let Some(error) = self.browser.error() {
            errors.push(error.into());
        }
        if self.hooks.iter().any(|hook| hook.ui_stream && !hook.ui) {
            errors.push("hooks.ui_stream requires ui = true".into());
        }
        if !self.extension_ui.valid() {
            errors.push("extension_ui: expected update bytes 1024..=32768, entries 1..=128 and state bytes 4096..=1048576".into());
        }
        for (name, value, low, high) in [
            ("max_requests", self.user_input.max_requests, 1, 4096),
            ("max_bytes", self.user_input.max_bytes, 4096, 32 * 1024 * 1024),
        ] {
            if !(low..=high).contains(&value) {
                errors.push(format!("user_input.{name}: expected {low}..={high}"));
            }
        }
        if let Err(key_errors) = self.tui.bindings() {
            errors.extend(key_errors);
        }
        for (name, value, low, high) in [
            ("chat_replay_events", self.server.chat_replay_events, 1, 4096),
            ("chat_replay_bytes", self.server.chat_replay_bytes, 4096, 32 * 1024 * 1024),
            ("chat_queue_events", self.server.chat_queue_events, 1, 4096),
            ("max_acp_sessions", self.server.max_acp_sessions, 1, 256),
            ("acp_setup_bytes", self.server.acp_setup_bytes, 4096, 1024 * 1024),
            ("acp_history_body_bytes", self.server.acp_history_body_bytes, 65536, 64 * 1024 * 1024),
            ("chat_queue_bytes", self.server.chat_queue_bytes, 4096, 32 * 1024 * 1024),
        ] {
            if !(low..=high).contains(&value) {
                errors.push(format!("server.{name}: expected {low}..={high}"));
            }
        }
        if let Some(error) = self.mcp_connections.error() {
            errors.push(error.into());
        }
        if self.mcp.len() > self.mcp_connections.max_servers {
            errors.push("mcp: too many servers for mcp_connections.max_servers".into());
        }
        if let Err(why) = crate::context::check_compact_at(self.agent.compact_at) {
            errors.push(why);
        }
        if !(1024..=1024 * 1024).contains(&self.agent.max_compaction_summary_bytes) {
            errors.push("agent.max_compaction_summary_bytes: expected 1024..=1048576".into());
        }
        for (name, valid, range) in [
            (
                "max_bytes",
                (1024..=4 * 1024 * 1024).contains(&self.model_catalog.limits.max_bytes),
                "1024..=4194304",
            ),
            ("max_models", (1..=4096).contains(&self.model_catalog.limits.max_models), "1..=4096"),
            ("max_pages", (1..=64).contains(&self.model_catalog.limits.max_pages), "1..=64"),
            ("timeout_secs", (1..=60).contains(&self.model_catalog.limits.timeout_secs), "1..=60"),
        ] {
            if !valid {
                errors.push(format!("model_catalog.{name}: expected {range}"));
            }
        }
        for (name, valid, range) in [
            (
                "cache_max_bytes",
                (4096..=16 * 1024 * 1024).contains(&self.model_catalog.cache_max_bytes),
                "4096..=16777216",
            ),
            (
                "learned_window_entries",
                (1..=128).contains(&self.model_catalog.learned_window_entries),
                "1..=128",
            ),
            ("cache_max_entries", (1..=128).contains(&self.model_catalog.cache_max_entries), "1..=128"),
            ("cache_ttl_secs", self.model_catalog.cache_ttl_secs <= 86400, "0..=86400"),
        ] {
            if !valid {
                errors.push(format!("model_catalog.{name}: expected {range}"));
            }
        }
        if !(1024..=32 * 1024 * 1024).contains(&self.agent.max_provider_state_bytes) {
            errors.push("agent.max_provider_state_bytes: expected 1024..=33554432".into());
        }
        if !(16_000..=262_144).contains(&self.agent.max_stream_repetition_chars) {
            errors.push("agent.max_stream_repetition_chars: expected 16000..=262144".into());
        }
        if !(20..=128).contains(&self.agent.max_tool_cycle_observations) {
            errors.push("agent.max_tool_cycle_observations: expected 20..=128".into());
        }
        for (name, valid, range) in [
            ("max_bytes", (4096..=1048576).contains(&self.mcp_catalog.max_bytes), "4096..=1048576"),
            ("max_tools", (2..=64).contains(&self.mcp_catalog.max_tools), "2..=64"),
            ("max_server_bytes", self.mcp_catalog.max_server_bytes <= 262144, "0..=262144"),
            ("max_server_tools", self.mcp_catalog.max_server_tools <= 128, "0..=128"),
        ] {
            if !valid {
                errors.push(format!("mcp_catalog.{name}: expected {range}"));
            }
        }
        for (name, value, low, high) in [
            ("page_entries", self.transcript.page_entries, 1, 256),
            ("page_bytes", self.transcript.page_bytes, 4096, 1048576),
            ("body_bytes", self.transcript.body_bytes, 128, 65536),
            ("search_bytes", self.transcript.search_bytes, 4096, 16777216),
            ("search_events", self.transcript.search_events, 1, 4096),
            ("quote_bytes", self.transcript.quote_bytes, 128, 65536),
        ] {
            if !(low..=high).contains(&value) {
                errors.push(format!("transcript.{name}: expected {low}..={high}"));
            }
        }
        if !(1..=4096).contains(&self.work.followup_scan_sessions) {
            errors.push("work.followup_scan_sessions: expected 1..=4096".into());
        }
        if !(1..=100).contains(&self.work.restart_limit) {
            errors.push("work.restart_limit: expected 1..=100".into());
        }
        errors.extend(self.branches.errors());
        errors.extend(crate::models::source_errors(self));
        for (name, source) in &self.models {
            errors.extend(crate::compaction_policy::errors(name, source));
        }
        let mut names = std::collections::BTreeSet::new();
        for (index, server) in self.mcp.iter().enumerate() {
            if !(1..=1024).contains(&server.stdio_max_processes) {
                errors.push(format!("mcp[{index}].stdio_max_processes: expected 1..=1024"));
            }
            if let Some(error) = server.catalog_error().or_else(|| server.oauth.error()) {
                errors.push(format!("mcp[{index}]: {error}"));
            }
            if server.name.trim().is_empty()
                || server.name.len() > 256
                || server.name.chars().any(char::is_control)
            {
                errors.push(format!(
                    "mcp[{index}].name: use a nonempty name, at most 256 bytes, without control characters"
                ));
            }
            if !names.insert(&server.name) {
                errors.push(format!("duplicate MCP server name: {}", server.name));
            }
            if server.enabled
                && server.command.trim().is_empty()
                && server.url.as_deref().unwrap_or_default().trim().is_empty()
            {
                errors.push(format!("MCP {}: set command or url, or disable this server", server.name));
            }
        }
        errors
    }
}
