use rook_core::{Config, Vault};

#[test]
fn browser_equipment_and_stdio_process_limits_validate_without_starting_equipment() {
    for (field, value) in [
        ("max_sessions", 17),
        ("max_calls", 0),
        ("idle_secs", 29),
        ("startup_timeout_secs", 121),
        ("call_timeout_secs", 0),
    ] {
        let config: Config = toml::from_str(&format!("[browser]\n{field}={value}\n")).unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains(&format!("browser.{field}"))));
    }
    for value in [0, 1025] {
        let config: Config = toml::from_str(&format!(
            "[[mcp]]\nname='offline'\ncommand='rook-no-such-equipment'\nstdio_max_processes={value}\n"
        ))
        .unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains("stdio_max_processes")));
    }
    let config: Config = toml::from_str("[browser]\nenabled=true\ncommand='rook-no-such-equipment'\nmax_sessions=1\nmax_calls=2\nidle_secs=30\nstartup_timeout_secs=1\ncall_timeout_secs=1\n[[mcp]]\nname='offline'\ncommand='rook-no-such-equipment'\nstdio_max_processes=1\n").unwrap();
    assert!(config.validation_errors().is_empty());
    let roundtrip: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
    assert_eq!(roundtrip.browser, config.browser);
    assert_eq!(roundtrip.mcp[0].stdio_max_processes, 1);
}

#[test]
fn prompt_key_overrides_validate_conflicts_and_history_limits_offline() {
    for source in [
        "[tui.keys]\n'prompt.undo'=['ctrl+p']",
        "[tui.keys]\n'prompt.undoo'=['ctrl+z']",
        "[tui]\nundo_bytes=0",
        "[tui]\nundo_events=4097",
    ] {
        let config: Config = toml::from_str(source).unwrap();
        assert!(config.validation_errors().iter().any(|error| error.contains("tui")), "{source}");
    }
    let config: Config = toml::from_str("[tui.keys]\n'prompt.undo'=['alt+u']\n'prompt.editor'=[]").unwrap();
    assert!(config.validation_errors().is_empty());
    let restored: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    let keys = restored.tui.bindings().unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(keys.action("alt+u", true), Some(rook_core::keybindings::Action::Undo));
    assert!(keys.action("ctrl+e", true).is_none());
}

#[test]
fn mcp_catalog_download_limits_are_shared_with_connection_validation() {
    for (field, value) in [
        ("catalog_max_bytes", 1023),
        ("catalog_max_tools", 0),
        ("catalog_max_pages", 257),
        ("catalog_timeout_secs", 0),
    ] {
        let config: Config = toml::from_str(&format!(
            "[[mcp]]\nname='remote'\nurl='https://example.invalid/mcp'\n{field}={value}"
        ))
        .unwrap();
        assert!(config.mcp[0].catalog_error().unwrap().contains(field));
        assert!(config.validation_errors().iter().any(|e| e.contains(field)));
    }
    let config: Config=toml::from_str("[[mcp]]\nname='remote'\nurl='https://example.invalid/mcp'\ncatalog_max_bytes=1024\ncatalog_max_tools=2\ncatalog_max_pages=3\ncatalog_timeout_secs=1").unwrap();
    assert!(config.validation_errors().is_empty());
    let read: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(read.mcp[0].catalog_max_bytes, 1024);
    assert_eq!(read.mcp[0].catalog_max_tools, 2);
    assert_eq!(read.mcp[0].catalog_max_pages, 3);
    assert_eq!(read.mcp[0].catalog_timeout_secs, 1);
}

#[test]
fn transcript_limits_validate_and_roundtrip_without_silent_clamping() {
    for (field, invalid) in [
        ("page_entries", 0),
        ("page_bytes", 4095),
        ("body_bytes", 65537),
        ("search_bytes", 4095),
        ("search_events", 4097),
        ("quote_bytes", 127),
    ] {
        let config: Config = toml::from_str(&format!("[transcript]\n{field}={invalid}")).unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains(&format!("transcript.{field}"))));
    }
    let config: Config = toml::from_str("[transcript]\npage_entries=3\npage_bytes=4096\nbody_bytes=128\nsearch_bytes=4096\nsearch_events=2\nquote_bytes=512").unwrap();
    assert!(config.validation_errors().is_empty());
    let written = config.as_written().unwrap();
    let reread: Config = toml::from_str(&written).unwrap();
    assert_eq!(
        serde_json::to_value(config.transcript).unwrap(),
        serde_json::to_value(reread.transcript).unwrap()
    );
}

#[test]
fn offline_validation_and_model_resolution_reject_the_same_structural_errors() {
    let base = "[endpoints.desk]\napi='openai'\nurl='http://localhost:8080/v1'\n\
                [models.local]\nmodel='example'\nendpoint='desk'\n";
    for extra in [
        "api='openai'",
        "metadata_api='ollama'",
        "url='http://elsewhere/v1'",
        "key='secret:missing'",
        "parallel=2",
        "key_in_the_clear=true",
        "proxy='direct'",
    ] {
        let config: Config = toml::from_str(&format!("{base}{extra}\n")).unwrap();
        let errors = config.validation_errors();
        let runtime = rook_core::models::endpoint_for(&config, &Vault::empty(), "local").unwrap_err();
        assert_eq!(errors, [runtime.to_string()], "conflict: {extra}");
        assert!(errors[0].contains("also sets"), "{errors:?}");
    }
    for (text, expected) in [
        ("[models.local]\nmodel='x'\nendpoint='missing'", "no `[endpoints.missing]`"),
        ("[models.local]\nmodel='x'", "api` is not set"),
        ("[models.local]\nmodel='x'\napi='unknown'", "not an api"),
        ("[models.local]\nmodel='x'\napi='openai'", "url` is not set"),
        ("[models.local]\napi='openai'\nurl='https://private:credential@host/v1'", "model` is not set"),
    ] {
        let config: Config = toml::from_str(text).unwrap();
        let errors = config.validation_errors();
        let runtime = rook_core::models::endpoint_for(&config, &Vault::empty(), "local").unwrap_err();
        assert_eq!(errors, [runtime.to_string()]);
        assert!(errors[0].contains(expected), "{errors:?}");
        assert!(!errors[0].contains("credential"), "diagnostics must not echo URL credentials");
    }
}

#[test]
fn offline_validation_accepts_external_secrets_and_runtime_endpoint_whitespace() {
    let config: Config = toml::from_str(
        "[endpoints.desk]\napi='openai'\nurl='http://localhost:8080/v1'\nkey='secret:missing'\n\
         [models.local]\nmodel='example'\nendpoint=' desk '\n",
    )
    .unwrap();
    assert!(config.validation_errors().is_empty());
    assert!(
        rook_core::models::endpoint_for(&config, &Vault::empty(), "local").is_err(),
        "offline checking must not require credentials that only runtime can resolve"
    );
}

#[test]
fn every_accepted_compaction_threshold_is_used_unchanged() {
    let mut config = Config::default();
    for value in [0.1, 0.5, 0.75, 0.9] {
        config.agent.compact_at = value;
        assert!(config.validation_errors().is_empty());
        assert_eq!(rook_core::context::ContextBudget::new(8192, value).compact_at, value);
    }
    for value in [f32::NAN, f32::INFINITY, -1.0, 0.0, 0.09, 0.91, 1.0] {
        config.agent.compact_at = value;
        assert!(config.validation_errors().iter().any(|e| e.contains("compact_at")), "{value}");
    }
}

#[test]
fn offline_validation_reports_independent_errors_together_and_allows_disabled_servers() {
    let config: Config = toml::from_str(
        "[agent]\ncompact_at=1.0\n[models.broken]\nmodel='example'\n\
         [[mcp]]\nname='duplicate'\n[[mcp]]\nname='duplicate'\nenabled=false\n",
    )
    .unwrap();
    let errors = config.validation_errors();
    assert_eq!(errors.len(), 4, "{errors:?}");
    let config: Config = toml::from_str("[[mcp]]\nname='later'\nenabled=false\n").unwrap();
    assert!(config.validation_errors().is_empty());
}

#[test]
fn model_catalog_limits_reject_values_the_runtime_would_clamp() {
    for (field, invalid) in [
        ("max_bytes", 100),
        ("max_models", 0),
        ("max_pages", 0),
        ("timeout_secs", 61),
        ("cache_max_bytes", 1024),
        ("cache_max_entries", 0),
        ("learned_window_entries", 0),
        ("cache_ttl_secs", 86401),
    ] {
        let config: Config = toml::from_str(&format!("[model_catalog]\n{field}={invalid}\n")).unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains(&format!("model_catalog.{field}"))));
    }
    let config: Config =
        toml::from_str("[model_catalog]\nmax_bytes=2048\nmax_models=2\ntimeout_secs=1\n").unwrap();
    assert!(config.validation_errors().is_empty());
    assert_eq!(config.model_catalog.limits.bounded().max_bytes, 2048);
    assert_eq!(config.model_catalog.limits.bounded().max_models, 2);
    assert_eq!(config.model_catalog.limits.bounded().timeout_secs, 1);
}

#[test]
fn model_catalog_settings_keep_the_flat_configuration_shape() {
    let config: Config = toml::from_str("[model_catalog]\nmax_bytes=2048\nmax_models=2\ntimeout_secs=1\ncache_enabled=false\ncache_ttl_secs=0\ncache_max_entries=4\ncache_max_bytes=8192\n").unwrap();
    assert!(config.validation_errors().is_empty());
    let value = serde_json::to_value(&config).unwrap();
    assert_eq!(value["model_catalog"]["max_bytes"], 2048);
    assert_eq!(value["model_catalog"]["cache_max_entries"], 4);
    assert_eq!(value["model_catalog"]["cache_enabled"], false);
    assert!(value["model_catalog"].get("limits").is_none());
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("config.toml");
    std::fs::write(&path, config.as_written().unwrap()).unwrap();
    assert!(Config::ignored_in(&path).is_empty());
}

#[test]
fn native_metadata_requires_a_matching_generation_api_and_known_mode() {
    let config: Config = toml::from_str(
        "[models.local]\nmodel='x'\napi='anthropic'\nurl='http://localhost:1234'\nmetadata_api='ollama'\n",
    )
    .unwrap();
    let errors = config.validation_errors();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("metadata_api"));
    assert_eq!(
        errors[0],
        rook_core::models::endpoint_for(&config, &Vault::empty(), "local").unwrap_err().to_string()
    );
    assert!(toml::from_str::<Config>("[endpoints.local]\nmetadata_api='typo'\n").is_err());
}

#[test]
fn responses_is_available_in_named_sources_shared_endpoints_and_editor_choices() {
    for api in ["responses", "openai-responses"] {
        let text = format!(
            "[endpoints.cloud]\napi='{api}'\nurl='https://api.openai.com/v1'\nkey='literal-key'\n[models.reasoner]\nendpoint='cloud'\nmodel='gpt-6-astra'\n"
        );
        let config: Config = toml::from_str(&text).unwrap();
        assert!(config.validation_errors().is_empty());
        let endpoint =
            rook_core::models::endpoint_for(&config, &Vault::empty(), "reasoner").unwrap().unwrap();
        assert_eq!(endpoint.api, rook_llm::Api::Responses);
    }
    assert!(rook_llm::Api::ALL.iter().any(|api| api.as_str() == "responses"));
}

#[test]
fn provider_state_limits_are_validated_without_connecting() {
    for (limit, valid) in [
        (0, false),
        (1023, false),
        (1024, true),
        (4 * 1024 * 1024, true),
        (32 * 1024 * 1024, true),
        (32 * 1024 * 1024 + 1, false),
    ] {
        let mut config = Config::default();
        config.agent.max_provider_state_bytes = limit;
        assert_eq!(
            !config.validation_errors().iter().any(|error| error.contains("max_provider_state_bytes")),
            valid
        );
    }
}

#[test]
fn mcp_advertisement_limits_validate_and_keep_zero_as_deferred_only() {
    for (field, invalid) in [
        ("max_bytes", 4095),
        ("max_bytes", 1048577),
        ("max_server_bytes", 262145),
        ("max_server_tools", 129),
        ("max_tools", 1),
        ("max_tools", 65),
    ] {
        let config: Config = toml::from_str(&format!("[mcp_catalog]\n{field}={invalid}\n")).unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains(&format!("mcp_catalog.{field}"))));
    }
    let config: Config =
        toml::from_str("[mcp_catalog]\nmax_bytes=4096\nmax_server_bytes=0\nmax_server_tools=0\n").unwrap();
    assert!(config.validation_errors().is_empty());
}

#[test]
fn connection_limits_validate_offline_and_roundtrip() {
    for (field, value) in
        [("max_servers", 0), ("max_servers", 257), ("parallel_connects", 0), ("parallel_connects", 33)]
    {
        let config: Config = toml::from_str(&format!("[mcp_connections]\n{field}={value}")).unwrap();
        assert!(config.mcp_connections.error().unwrap().contains(field));
        assert!(config.validation_errors().iter().any(|e| e.contains(field)));
    }
    let config: Config = toml::from_str("[mcp_connections]\nmax_servers=1\nparallel_connects=1\n[[mcp]]\nname='one'\nenabled=false\n[[mcp]]\nname='two'\nenabled=false").unwrap();
    assert!(config.mcp.len() > config.mcp_connections.max_servers);
    assert!(config.validation_errors().iter().any(|e| e.contains("too many")));
    let reread: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(reread.mcp_connections.max_servers, 1);
    assert_eq!(reread.mcp_connections.parallel_connects, 1);
}

#[test]
fn oauth_limits_are_the_same_in_offline_config_and_protocol_setup() {
    for (field, value) in [("max_response_bytes", 4095), ("timeout_secs", 0), ("login_timeout_secs", 1801)] {
        let config: Config = toml::from_str(&format!(
            "[[mcp]]\nname='server'\nurl='https://example.com/mcp'\n[mcp.oauth]\n{field}={value}"
        ))
        .unwrap();
        assert!(config.mcp[0].oauth.error().unwrap().contains(field));
        assert!(config.validation_errors().iter().any(|error| error.contains(field)));
    }
    for (field, value) in [
        ("oauth_max_entries", 0),
        ("oauth_max_bytes", 65535),
        ("oauth_max_pending", 0),
        ("oauth_max_pending", 65),
    ] {
        let config: Config = toml::from_str(&format!("[mcp_connections]\n{field}={value}")).unwrap();
        assert!(config.validation_errors().iter().any(|error| error.contains(field)));
    }
    let config:Config=toml::from_str("[[mcp]]\nname='server'\nurl='https://example.com/mcp'\n[mcp.oauth]\nclient_id='public-client'\ncallback_port=9321\nscopes=['files:read']").unwrap();
    assert!(config.validation_errors().is_empty());
    let reread: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(reread.mcp[0].oauth.client_id, "public-client");
    assert_eq!(reread.mcp[0].oauth.scopes, ["files:read"]);
    assert_eq!(reread.mcp[0].oauth.callback_port, 9321);
}
#[test]
fn chat_delivery_limits_are_bounded_and_checked_offline() {
    for (field, value) in [
        ("chat_replay_events", 0),
        ("chat_replay_events", 4097),
        ("chat_replay_bytes", 4095),
        ("chat_replay_bytes", 33_554_433),
        ("chat_queue_events", 0),
        ("chat_queue_events", 4097),
        ("chat_queue_bytes", 4095),
        ("chat_queue_bytes", 33_554_433),
    ] {
        let config: rook_core::Config = toml::from_str(&format!("[server]\n{field} = {value}\n")).unwrap();
        assert!(config.validation_errors().iter().any(|error| error.contains(field)), "{field}={value}");
    }
    assert!(rook_core::Config::default().validation_errors().is_empty());
}

#[test]
fn pending_input_limits_are_validated_before_saving_or_connecting() {
    for (field, value) in
        [("max_requests", 0), ("max_requests", 4097), ("max_bytes", 4095), ("max_bytes", 33_554_433)]
    {
        let config: rook_core::Config = toml::from_str(&format!("[user_input]\n{field}={value}\n")).unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains(&format!("user_input.{field}"))));
    }
}

#[test]
fn telegram_requires_explicit_access_and_finite_trusted_transport_bounds() {
    for source in [
        "[telegram]\nenabled=true",
        "[telegram]\nmax_turn_tokens=0",
        "[telegram]\nmax_attempts=0",
        "[telegram]\nmax_chats=0",
        "[telegram]\napi_url='http://example.com'",
        "[telegram]\napi_url='https://u:p@example.com'",
        "[telegram]\npoll_secs=30\nrequest_secs=30",
    ] {
        let config: Config = toml::from_str(source).unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains("telegram")), "{source}");
    }
    let workspace = tempfile::tempdir().unwrap();
    let config: Config = toml::from_str(&format!(
        "[telegram]\nenabled=true\nsecret='bot'\nworkspace={}\nallowed_users=[1]\nallowed_chats=[-10]\n",
        serde_json::to_string(workspace.path().to_str().unwrap()).unwrap()
    ))
    .unwrap();
    assert!(config.validation_errors().is_empty(), "{:?}", config.validation_errors());
    let roundtrip: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(roundtrip.telegram, config.telegram);
}

#[test]
fn composite_recipe_bounds_validate_and_roundtrip_without_starting_a_model() {
    for (field, value) in [
        ("max_depth", 9),
        ("max_definitions", 0),
        ("max_stages", 0),
        ("max_calls", 129),
        ("source_bytes", 4095),
        ("result_bytes", 0),
        ("state_bytes", 0),
    ] {
        let config: Config = toml::from_str(&format!("[composite_recipes]\n{field}={value}")).unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains(&format!("composite_recipes.{field}"))));
    }
    let config:Config=toml::from_str("[composite_recipes]\nmax_depth=1\nmax_definitions=2\nmax_stages=2\nmax_calls=1\nsource_bytes=4096\nresult_bytes=1024\nstate_bytes=4096").unwrap();
    assert!(config.validation_errors().is_empty());
    let roundtrip: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(config.composite_recipes).unwrap(),
        serde_json::to_value(roundtrip.composite_recipes).unwrap()
    );
}

#[test]
fn acp_session_equipment_limit_validates_and_roundtrips() {
    for invalid in [0, 257] {
        let config: Config = toml::from_str(&format!("[server]\nmax_acp_sessions={invalid}")).unwrap();
        assert!(config.validation_errors().iter().any(|error| error.contains("server.max_acp_sessions")));
    }
    let config: Config = toml::from_str("[server]\nmax_acp_sessions=2").unwrap();
    assert!(config.validation_errors().is_empty());
    let read: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(read.server.max_acp_sessions, 2);
}

#[test]
fn acp_history_body_budget_validates_and_roundtrips() {
    for invalid in [65535, 67108865] {
        let config: Config = toml::from_str(&format!("[server]\nacp_history_body_bytes={invalid}")).unwrap();
        assert!(
            config.validation_errors().iter().any(|error| error.contains("server.acp_history_body_bytes"))
        );
    }
    let config: Config = toml::from_str("[server]\nacp_history_body_bytes=65536").unwrap();
    assert!(config.validation_errors().is_empty());
    let restored: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(restored.server.acp_history_body_bytes, 65536);
}

#[test]
fn acp_setup_declaration_budget_validates_and_roundtrips() {
    for invalid in [4095, 1048577] {
        let config: Config = toml::from_str(&format!("[server]\nacp_setup_bytes={invalid}")).unwrap();
        assert!(config.validation_errors().iter().any(|error| error.contains("server.acp_setup_bytes")));
    }
    let config: Config = toml::from_str("[server]\nacp_setup_bytes=4096").unwrap();
    assert!(config.validation_errors().is_empty());
    let restored: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(restored.server.acp_setup_bytes, 4096);
}

#[test]
fn named_acp_executors_validate_bounds_and_report_profile_typos_without_launching() {
    let source =
        "[acp_executor.profiles.owned]\ncommand='rook-no-such-executable'\nargs=['acp']\ntrusted=true\n";
    let config: Config = toml::from_str(source).unwrap();
    assert!(config.validation_errors().is_empty());
    let scratch = tempfile::tempdir().unwrap();
    let file = scratch.path().join("config.toml");
    std::fs::write(&file, source).unwrap();
    assert!(Config::ignored_in(&file).is_empty());
    std::fs::write(&file, format!("{source}trustedd=true\n")).unwrap();
    assert_eq!(Config::ignored_in(&file), vec!["acp_executor.profiles.owned.trustedd"]);
    let restored: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert!(restored.acp_executor.profiles["owned"].trusted);
    for (field, value) in [
        ("frame_bytes", 4095),
        ("result_bytes", 1023),
        ("file_bytes", 4095),
        ("max_messages", 15),
        ("idle_secs", 0),
    ] {
        let config: Config = toml::from_str(&format!("[acp_executor]\n{field}={value}\n")).unwrap();
        assert!(config.validation_errors().iter().any(|e| e.contains("acp_executor")), "{field}");
    }
    assert!(
        toml::from_str::<Config>("[acp_executor.profiles.owned]\ncommand='x'\ntrustedd=true\n").is_err(),
        "profile misspellings cannot silently imply trust"
    );
}

#[test]
fn acp_profile_environment_overrides_are_bounded_named_and_keep_secret_aliases_unresolved() {
    let source = "[acp_executor.profiles.owned]\ncommand='not-installed'\ntrusted=true\n[acp_executor.profiles.owned.env]\nROOK_HOME='/scratch/foreign'\nAPI_TOKEN='secret:owned-token'\n";
    let config: Config = toml::from_str(source).unwrap();
    assert!(config.validation_errors().is_empty());
    assert_eq!(config.acp_executor.profiles["owned"].env["API_TOKEN"], "secret:owned-token");
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("config.toml");
    std::fs::write(&path, source).unwrap();
    assert!(Config::ignored_in(&path).is_empty());
    for kind in ["name", "value", "aggregate"] {
        let mut broken = config.clone();
        let env = &mut broken.acp_executor.profiles.get_mut("owned").unwrap().env;
        match kind {
            "name" => {
                env.insert("bad=name".into(), "x".into());
            }
            "value" => {
                env.insert("VALUE".into(), "x".repeat(16385));
            }
            _ => {
                for i in 0..5 {
                    env.insert(format!("VALUE_{i}"), "x".repeat(14000));
                }
            }
        }
        if kind == "aggregate" {
            assert!(env.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > 65536);
        }
        assert!(broken.validation_errors().iter().any(|e| e.contains("acp_executor.profiles")), "{kind}");
    }
    let restored: Config = toml::from_str(&config.as_written().unwrap()).unwrap();
    assert_eq!(restored.acp_executor.profiles["owned"].env, config.acp_executor.profiles["owned"].env);
}

#[test]
fn team_and_remote_settings_are_known_but_nested_typos_still_have_names() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("config.toml");
    let source = r#"
[agent]
team_budget_usd=1.5
[agent.team_roles.qa]
model="review"
max_steps=4
max_tokens=30000
tools=["read_file"]
[remote_agents.worker_models]
qa="review"
[remote_agents.peers.desktop]
url="http://127.0.0.1"
route="qa"
secret="vault"
[inbound.routes.qa]
workspace="/project"
secret="vault"
task="Review"
"#;
    std::fs::write(&path, source).unwrap();
    assert_eq!(Config::ignored_in(&path), Vec::<String>::new());
    std::fs::write(
        &path,
        source.replace("max_steps", "max_step").replace("task=", "taskk=").replace("url=", "url1="),
    )
    .unwrap();
    assert_eq!(
        Config::ignored_in(&path),
        vec!["agent.team_roles.qa.max_step", "inbound.routes.qa.taskk", "remote_agents.peers.desktop.url1"]
    );
    let bad: Config = toml::from_str("[agent]\nteam_budget_usd=-1.0").unwrap();
    assert!(bad.validation_errors().iter().any(|e| e.contains("team_budget_usd")));
}
