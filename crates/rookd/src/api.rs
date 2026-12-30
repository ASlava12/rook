//! The HTTP surface. Every handler is a thin projection of `rook-core`, so the
//! web UI cannot learn anything the CLI does not also expose.

pub(crate) mod mcp_oauth;

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use rook_core::CoreError;
use rook_proto::{API_VERSION, ApiError, Health, Page};

use crate::AppState;

type Shared = Arc<AppState>;
// Pixel decoding is much heavier than a normal bounded history body. Admit
// work before spawning it; the owned permit also survives an HTTP disconnect.
static IMAGE_READS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
static ENVIRONMENT_OPS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
static LEARNING_OPS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));
static EXPERIMENT_OPS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));
static REVIEW_OPS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
static WORKTREE_RECOVERIES: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
static SKILL_RESOURCE_OPS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));
static MODEL_SELECTION_OPS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));
static PRIVATE_INPUT_OPS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));

pub fn router(state: Shared) -> Router {
    let allowed = state.rook.try_read().map(|r| r.config.server.allowed_hosts.clone()).unwrap_or_default();
    Router::new()
        .merge(crate::work::routes())
        .merge(crate::inbound::routes())
        .merge(crate::a2a::routes())
        .merge(crate::agent_api::routes())
        .merge(crate::telegram::routes())
        .route("/api/health", get(health))
        .route(
            "/api/daemon/drain",
            get(crate::drain::status)
                .post(crate::drain::change)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route("/api/presets", post(preset_request).layer(axum::extract::DefaultBodyLimit::max(65536)))
        .route("/api/store/stats", get(stats))
        .route("/api/store/objects", get(objects))
        .route("/api/store/objects/{id}", get(object))
        .route("/api/store/refs", get(refs))
        .route("/api/sessions", get(sessions))
        .route("/api/attention", get(attention))
        .route("/api/history/recall", post(session_recall).layer(axum::extract::DefaultBodyLimit::max(4096)))
        .route(
            "/api/sessions/{id}/tasks",
            get(task_progress).post(edit_tasks).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route("/api/sessions/{id}/recovery", get(execution).post(acknowledge_operation))
        .route(
            "/api/sessions/{parent}/worktrees/{child}",
            get(worktree_diagnosis).post(restore_worktree).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route("/api/sessions/{id}/diagnostics", get(diagnostics))
        .route("/api/sessions/{id}/background", get(background))
        .route(
            "/api/sessions/{session}/private-input/{id}",
            post(private_input).layer(axum::extract::DefaultBodyLimit::max(65536)),
        )
        .route("/api/sessions/{id}/transcript", get(transcript))
        .route(
            "/api/sessions/{id}/aside",
            post(side_question).layer(axum::extract::DefaultBodyLimit::max(65536)),
        )
        .route("/api/sessions/{id}/turns", get(turns))
        .route("/api/sessions/{id}/tree", get(branches))
        .route("/api/sessions/{id}/branch", post(branch_from_event))
        .route("/api/sessions/{id}/summary", post(branch_summary))
        .route("/api/sessions/{id}/summary-draft", get(branch_summary_draft))
        .route("/api/sessions/{id}/summary-suggest", post(branch_summary_suggest))
        .route("/api/sessions/{id}/rename", post(rename_branch))
        .route("/api/sessions/{id}/bookmarks", get(bookmarks).post(mark_bookmark))
        .route("/api/sessions/{id}/history", get(history_page))
        .route("/api/sessions/{id}/last-answer", get(last_answer))
        .route("/api/sessions/{id}/teams", get(team_boards))
        .route("/api/team-roles", get(team_roles))
        .route("/api/sessions/{id}/delegated-results", get(delegated_results))
        .route(
            "/api/sessions/{id}/export",
            post(conversation_export).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/sessions/{id}/model-calls",
            post(model_calls).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/sessions/{id}/model-selection",
            get(model_selection).post(select_model).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route("/api/sessions/{id}/history/search", get(history_search))
        .route("/api/sessions/{id}/history/{seq}", get(history_entry))
        .route("/api/sessions/{id}/history/{seq}/images/{index}", get(history_image))
        .route("/api/sessions/{id}/history/{seq}/quote", get(history_quote))
        .route("/api/sessions/{id}/changes", get(changes))
        .route(
            "/api/sessions/{id}/reviews",
            post(review_request).layer(axum::extract::DefaultBodyLimit::max(65536)),
        )
        .route(
            "/api/sessions/{id}/shell-undo",
            post(shell_undo_request).layer(axum::extract::DefaultBodyLimit::max(65536)),
        )
        .route(
            "/api/sessions/{id}/experiments",
            post(experiment_request).layer(axum::extract::DefaultBodyLimit::max(65536)),
        )
        .route(
            "/api/sessions/{id}/learning",
            post(learning_request).layer(axum::extract::DefaultBodyLimit::max(65536)),
        )
        .route(
            "/api/sessions/{id}/environment",
            post(environment_request).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/sessions/{id}/recipes",
            post(composite_request).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route("/api/sessions/{id}/context", get(context))
        .route("/api/sessions/{id}/extension-ui", get(extension_ui))
        .route("/api/sessions/{id}/goal", post(set_goal))
        .route("/api/sessions/{id}/rewind", post(rewind))
        .route("/api/sessions/{id}/move", post(move_session))
        .route("/api/memory/sleep", get(sleep_view).post(sleep_action))
        .route("/api/project/graph", post(project_graph).layer(axum::extract::DefaultBodyLimit::max(16384)))
        .route("/api/memory", get(memory).post(forget))
        .route("/api/memory/search", get(memory_search))
        .route("/api/memory/add", post(remember))
        .route("/api/memory/history", get(memory_history))
        .route("/api/memory/diff", get(memory_diff))
        .route("/api/memory/since", get(memory_since))
        .route("/api/models/offline", get(offline_models))
        .route("/api/models/recheck", post(recheck_models))
        .route("/api/models/prices", get(price_references))
        .route("/api/models/prices/refresh", post(refresh_prices))
        .route(
            "/api/models/prices/apply",
            post(apply_prices).layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route("/api/secrets", get(secrets).post(set_secret))
        .route("/api/secrets/forget", post(forget_secret))
        .route("/api/docs", get(docs_kept).post(gather_docs))
        .route("/api/docs/forget", post(forget_docs))
        .route("/api/docs/{topic}", get(docs))
        .merge(mcp_oauth::routes())
        .route("/api/mcp", get(mcp_status))
        .route(
            "/api/sessions/{id}/mcp-apps",
            post(mcp_app_request).layer(axum::extract::DefaultBodyLimit::max(65536)),
        )
        .route("/api/mcp/{name}/reconnect", post(mcp_reconnect))
        .route("/api/skills", get(skills))
        .route("/api/skills/{name}/resources", get(skill_resources))
        .route(
            "/api/skills/{name}/resource",
            post(skill_resource).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route("/api/skills/{name}", get(skill))
        .route("/api/skills/{name}/history", get(skill_history))
        .route("/api/skills/{name}/why", get(skill_why))
        .route("/api/skills/offered", get(skills_offered))
        .route("/api/skills/diff", get(skill_diff))
        .route("/api/skills/install", post(install_skill))
        .route("/api/skills/update", post(update_skills))
        .route("/api/update", get(check_for_update).post(apply_update))
        .route("/api/update/rollback", post(rollback_update))
        .route("/api/skills/new", post(new_skill))
        .route("/api/skills/{name}/capture", post(capture_skill))
        .route("/api/skills/{name}/rollback", post(rollback_skill))
        .route("/api/checkpoints", get(checkpoints).post(create_checkpoint))
        .route("/api/checkpoints/restore", post(restore_checkpoint))
        .route("/api/writing", get(writing))
        .route("/api/maintenance", post(maintenance))
        .route("/api/shutdown", post(stop))
        .route("/api/store/gc", post(gc))
        .route("/api/store/prune", post(prune))
        .route("/api/store/verify", post(verify))
        .route("/api/store/train", post(train))
        .route("/api/sessions/{id}/fork", post(fork))
        .route("/api/sessions/{id}", get(session_metadata).delete(delete_session))
        .route(
            "/api/chat",
            get(crate::chat::upgrade).layer(axum::middleware::from_fn(crate::chat::only_from_this_daemon)),
        )
        .route("/api/jobs", get(jobs))
        .route("/api/jobs/{id}", get(job))
        .route("/api/jobs/{id}/stop", post(stop_job))
        .route("/api/search", get(search))
        .route("/api/files", get(naming))
        .layer(axum::middleware::from_fn_with_state(state.clone(), crate::drain::fence))
        .layer(axum::middleware::from_fn_with_state(allowed, crate::chat::trusted_authority))
        .with_state(state)
}

/// Errors carry a machine-readable kind and, where one exists, a hint. A UI that
/// only gets a string can do nothing but display it.
struct Fail(StatusCode, ApiError);

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<CoreError> for Fail {
    fn from(e: CoreError) -> Self {
        let (status, kind, hint) = match &e {
            CoreError::NoSession(_) => (StatusCode::NOT_FOUND, "not_found", None),
            CoreError::InvalidConversationRecall(_) | CoreError::InvalidInspectionNote => {
                (StatusCode::BAD_REQUEST, "bad_request", None)
            }
            CoreError::RecoveryConflict(_) => (StatusCode::CONFLICT, "recovery_conflict", None),
            CoreError::Skill(rook_skills::SkillError::NotFound(_)) => {
                (StatusCode::NOT_FOUND, "not_found", None)
            }
            CoreError::Skill(rook_skills::SkillError::NoCompatibleVersion { .. }) => (
                StatusCode::CONFLICT,
                "no_compatible_version",
                Some("check `rook skills why <name>` for the full list of mismatches"),
            ),
            CoreError::CaptureTooBig { .. } => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "capture_too_big",
                Some("narrow the paths, or raise the limits under [storage] in config.toml"),
            ),
            CoreError::NoTranscriptEvent(_)
            | CoreError::NoToolImage(_, _)
            | CoreError::Store(rook_store::StoreError::MissingObject(_)) => {
                (StatusCode::NOT_FOUND, "not_found", None)
            }
            _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal", None),
        };
        let mut api = ApiError::new(kind, e.to_string());
        if let Some(h) = hint {
            api = api.with_hint(h);
        }
        Fail(status, api)
    }
}

type ApiResult<T> = std::result::Result<Json<T>, Fail>;

/// Deliberately does not wait for the store.
///
/// A liveness check that blocks behind a running turn reports the one thing it
/// exists to rule out — a daemon that has stopped answering — for a daemon that
/// is working perfectly. What it can say without the lock is enough to tell a
/// client it reached the right process at a version it understands.
async fn health(State(s): State<Shared>) -> ApiResult<Health> {
    Ok(Json(Health {
        ok: true,
        version: rook_core::AGENT_VERSION.to_string(),
        api_version: API_VERSION,
        store_root: s.about.store_root.clone(),
        workspace: s.about.workspace.clone(),
        os: s.about.os.clone(),
        arch: s.about.arch.clone(),
        uptime_secs: s.started.elapsed().as_secs(),
        turns_running: s.turns_running(),
        busy_for_secs: s.busy_for().map(|d| d.as_secs()),
        binary_replaced: s.binary_replaced(),
    }))
}

async fn stats(State(s): State<Shared>) -> ApiResult<rook_store::StoreStats> {
    let rook = s.rook.read().await;
    Ok(Json(rook.stats()?))
}

#[derive(Deserialize)]
struct ListQuery {
    kind: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    100
}

async fn objects(
    State(s): State<Shared>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Page<rook_store::ObjectRow>> {
    let rook = s.rook.read().await;
    let kind = q.kind.as_deref().and_then(parse_kind);
    Ok(Json(Page::new(rook.store.object_rows(kind, q.limit.min(1000)).map_err(CoreError::from)?)))
}

fn parse_kind(s: &str) -> Option<rook_store::Kind> {
    rook_store::Kind::ALL.into_iter().find(|k| k.as_str() == s)
}

#[derive(Deserialize)]
struct ObjectQuery {
    /// Cap on how much of the payload to return. Viewing a 200 MB tool result
    /// must not be the thing that takes the browser down.
    #[serde(default = "default_bytes")]
    max_bytes: usize,
}

fn default_bytes() -> usize {
    64 * 1024
}

async fn object(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<ObjectQuery>,
) -> ApiResult<serde_json::Value> {
    let rook = s.rook.read().await;
    let object =
        rook.store.resolve_prefix(&id).map_err(CoreError::from)?.ok_or_else(|| {
            Fail(StatusCode::NOT_FOUND, ApiError::new("not_found", format!("no object {id}")))
        })?;
    let data = rook.store.get(&object).map_err(CoreError::from)?;
    let (window, truncated) = rook_core::context::window_bytes(&data, q.max_bytes.min(4 << 20));
    Ok(Json(serde_json::json!({
        "id": object.to_hex(),
        "bytes": data.len(),
        "truncated": truncated,
        "body": String::from_utf8_lossy(&window),
    })))
}

#[derive(Deserialize)]
struct PrefixQuery {
    #[serde(default)]
    prefix: String,
}

async fn refs(State(s): State<Shared>, Query(q): Query<PrefixQuery>) -> ApiResult<Page<rook_store::RefRow>> {
    let rook = s.rook.read().await;
    Ok(Json(Page::new(rook.store.ref_rows(&q.prefix).map_err(CoreError::from)?)))
}

async fn edit_tasks(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(edit): Json<rook_core::execution::TaskEdit>,
) -> ApiResult<u64> {
    let session = session_id(&id)?;
    tokio::task::spawn_blocking(move || {
        let rook = s.rook.blocking_read();
        // Check the operator file at write time. Revocation must also work
        // while a long-running turn elsewhere prevents the usual config reload.
        if !rook_core::Config::load_from(s.config_path.clone())
            .is_ok_and(|c| c.agent.allow_task_edits && c.agent.turn_checklist)
        {
            return Err(Fail(
                StatusCode::FORBIDDEN,
                ApiError::new(
                    "task_edits_disabled",
                    "enable agent.turn_checklist and agent.allow_task_edits",
                ),
            ));
        }
        let revision = rook.edit_incomplete_tasks(session, edit).map_err(|_| {
            Fail(
                StatusCode::CONFLICT,
                ApiError::new(
                    "task_conflict",
                    "requires enabled checklist, valid marks and matching idle incomplete execution",
                ),
            )
        })?;
        Ok(Json(revision))
    })
    .await
    .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("internal", e.to_string())))?
}

async fn task_progress(
    State(s): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Option<rook_core::execution::TaskProgress>> {
    let session = session_id(&id)?;
    history_read(s, move |rook| rook.task_progress(session)).await
}

#[derive(Deserialize)]
struct RecoveryQuery {
    #[serde(default)]
    family: bool,
    after: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum RecoveryView {
    Local(Vec<rook_core::execution::Execution>),
    Family(rook_core::execution::ReviewPage),
}

async fn execution(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(query): Query<RecoveryQuery>,
) -> ApiResult<RecoveryView> {
    let session = session_id(&id)?;
    let after = query.after.as_deref().map(session_id).transpose()?;
    history_read(s, move |rook| {
        if query.family {
            rook.review_page(session, after).map(RecoveryView::Family)
        } else {
            rook.execution(session).map(RecoveryView::Local)
        }
    })
    .await
}

async fn composite_request(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::composite_recipes::Request>,
) -> ApiResult<serde_json::Value> {
    let permit = EXPERIMENT_OPS
        .clone()
        .try_acquire_owned()
        .map_err(|_| CoreError::Other("Recipe inspection is busy; retry after completion".into()))?;
    let session = session_id(&id)?;
    let rook = s.rook.clone().read_owned().await;
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        rook.composite_request(session, request)
    })
    .await
    .map_err(|e| CoreError::Other(e.to_string()))??;
    Ok(Json(result))
}

async fn environment_request(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::environments::Request>,
) -> ApiResult<serde_json::Value> {
    let permit = ENVIRONMENT_OPS
        .clone()
        .try_acquire_owned()
        .map_err(|_| CoreError::Other("environment operations are busy; retry after completion".into()))?;
    let session = session_id(&id)?;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(session, 256 * 1024)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await.map_err(CoreError::Other)?;
    let rook = engine.read_owned().await;
    let handle = tokio::runtime::Handle::current();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        handle.block_on(rook.environment_request(session, request))
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    Ok(Json(result))
}

async fn learning_request(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::learning::Request>,
) -> ApiResult<serde_json::Value> {
    let permit = LEARNING_OPS
        .clone()
        .try_acquire_owned()
        .map_err(|_| CoreError::Other("learning operations are busy; retry after completion".into()))?;
    let session = session_id(&id)?;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(session, 256 * 1024)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await.map_err(CoreError::Other)?;
    let rook = engine.read_owned().await;
    let handle = tokio::runtime::Handle::current();
    let vault = Arc::new(rook_core::Vault::load()?);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        handle.block_on(rook.learning_request(session, request, vault))
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    Ok(Json(result))
}

async fn experiment_request(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::experiments::Request>,
) -> ApiResult<serde_json::Value> {
    let permit = EXPERIMENT_OPS
        .clone()
        .try_acquire_owned()
        .map_err(|_| CoreError::Other("experiment operations are busy; retry after completion".into()))?;
    let session = session_id(&id)?;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(session, 256 * 1024)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await.map_err(CoreError::Other)?;
    let rook = engine.read_owned().await;
    let handle = tokio::runtime::Handle::current();
    let vault = Arc::new(rook_core::Vault::load()?);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        handle.block_on(rook.experiment_request(session, request, vault))
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    Ok(Json(result))
}

async fn shell_undo_request(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::shell_undo::Request>,
) -> ApiResult<serde_json::Value> {
    let permit = REVIEW_OPS
        .clone()
        .try_acquire_owned()
        .map_err(|_| CoreError::Other("snapshot operations are busy; retry after completion".into()))?;
    let session = session_id(&id)?;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(session, 256 * 1024)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await.map_err(CoreError::Other)?;
    let rook = engine.read_owned().await;
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        rook.shell_undo_request(session, request)
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    Ok(Json(result))
}

async fn review_request(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::review::Request>,
) -> ApiResult<serde_json::Value> {
    let permit = REVIEW_OPS.clone().try_acquire_owned().map_err(|_| {
        Fail(
            StatusCode::TOO_MANY_REQUESTS,
            ApiError::new("busy", "Review operations are busy; retry after an operation finishes."),
        )
    })?;
    let session = session_id(&id)?;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(session, 256 * 1024)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await.map_err(CoreError::Other)?;
    let vault = rook_core::Vault::load().map_err(|error| CoreError::Other(error.to_string()))?;
    let rook = engine.read_owned().await;
    let result = tokio::task::spawn_blocking(move || {
        // The worker retains admission through a disconnected HTTP caller.
        let _permit = permit;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| CoreError::Other(error.to_string()))?;
        runtime.block_on(rook.review_request(session, request, &vault))
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    Ok(Json(result))
}

async fn worktree_request(
    s: &Shared,
    parent: u128,
    child: u128,
) -> std::result::Result<rook_core::worktree_recovery::Request, Fail> {
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(parent, 256 * 1024)
        .map_err(CoreError::from)?
        .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(parent)))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await.map_err(CoreError::Other)?;
    let request = rook_core::worktree_recovery::prepare(&*engine.read().await, parent, child)?;
    Ok(request)
}

async fn worktree_operation(
    s: Shared,
    parent: u128,
    child: u128,
    token: Option<String>,
) -> ApiResult<rook_core::worktree_recovery::Report> {
    let permit = WORKTREE_RECOVERIES.clone().try_acquire_owned().map_err(|_| {
        CoreError::Other("worktree recovery is busy; try again after the current operation finishes".into())
    })?;
    let request = worktree_request(&s, parent, child).await?;
    let report = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| CoreError::Other(e.to_string()))?;
        runtime.block_on(async {
            match token {
                Some(token) => request.restore(&token).await,
                None => request.inspect().await,
            }
        })
    })
    .await
    .map_err(|e| CoreError::Other(e.to_string()))??;
    Ok(Json(report))
}

async fn worktree_diagnosis(
    State(s): State<Shared>,
    Path((parent, child)): Path<(String, String)>,
) -> ApiResult<rook_core::worktree_recovery::Report> {
    worktree_operation(s, session_id(&parent)?, session_id(&child)?, None).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorktreeRestore {
    review_token: String,
}

async fn restore_worktree(
    State(s): State<Shared>,
    Path((parent, child)): Path<(String, String)>,
    Json(body): Json<WorktreeRestore>,
) -> ApiResult<rook_core::worktree_recovery::Report> {
    worktree_operation(s, session_id(&parent)?, session_id(&child)?, Some(body.review_token)).await
}

#[derive(Deserialize)]
struct DiagnosticQuery {
    #[serde(default)]
    logs: bool,
}

async fn background(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(query): Query<rook_core::branches::Query>,
) -> ApiResult<rook_core::background::Page> {
    let sid = session_id(&id)?;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session(sid)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    // Saved family metadata remains readable when its old workspace/config is unavailable.
    let engine =
        s.engine_for(Some(std::path::Path::new(&workspace))).await.unwrap_or_else(|_| s.rook.clone());
    let mut page = rook_core::background::page(&*engine.read().await, sid, &query, None)?;
    let ids = page.entries.iter().filter_map(|e| rook_store::parse_session_id(&e.session)).collect();
    // All already-created project registries, including delegated worktrees.
    // Reading this map never constructs equipment or launches a process.
    for equipment in s.equipment.read().await.values() {
        if let Some(shared) = equipment.get() {
            let overview = shared.jobs.overview(&ids, 256usize.saturating_sub(page.jobs.len()));
            page.jobs.extend(overview.jobs);
            page.omitted_jobs += overview.omitted;
            page.unassigned_jobs += overview.unassigned;
            page.jobs_observed = true;
        }
    }
    let lives: Vec<_> = s.live.read().await.values().cloned().collect();
    for entry in &mut page.entries {
        let Some(id) = rook_store::parse_session_id(&entry.session) else { continue };
        let activity =
            lives.iter().filter_map(|live| live.family_activity(id)).find(|a| a.owner_live == Some(true));
        let activity = match activity {
            Some(a) => Some(a),
            None => s.work.activity(id).await,
        };
        entry.owner_live = Some(activity.as_ref().is_some_and(|a| a.owner_live == Some(true)));
        if let Some(activity) = activity {
            entry.activity = Some(activity);
        } else if let Some(activity) = &mut entry.activity {
            activity.owner_live = Some(false);
        }
    }
    Ok(Json(page))
}

async fn diagnostics(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(query): Query<DiagnosticQuery>,
) -> ApiResult<rook_core::diagnostics::Report> {
    let sid = session_id(&id)?;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(sid, rook_core::diagnostics::MAX_SESSION_METADATA)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await;
    let (report, fallback) = match engine {
        Ok(engine) => (engine.read().await.diagnostics(sid, query.logs)?, false),
        Err(_) => (s.rook.read().await.diagnostics(sid, query.logs)?, true),
    };
    let mut report = report;
    // Supervision holds the work admission lock before taking the live map.
    // Release this read before consulting unattended workers in that order.
    let live = s.live.read().await.get(&sid).filter(|live| live.running()).cloned();
    if let Some(live) = live {
        report.activity = live.activity().or(report.activity);
    } else if let Some(activity) = s.work.activity(sid).await {
        report.activity = Some(activity);
    } else if let Some(activity) = &mut report.activity {
        activity.owner_live = Some(false);
    }
    if fallback {
        report.notices.push(
            "workspace configuration unavailable; current settings come from the daemon's main workspace"
                .into(),
        );
    }
    report.json()?;
    Ok(Json(report))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Acknowledgement {
    operation: String,
    note: String,
}

async fn acknowledge_operation(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<Acknowledgement>,
) -> ApiResult<serde_json::Value> {
    s.rook.read().await.acknowledge_operation(session_id(&id)?, &body.operation, &body.note)?;
    Ok(Json(serde_json::json!({"acknowledged":body.operation})))
}

#[derive(Deserialize)]
struct SessionListQuery {
    #[serde(default)]
    tree: bool,
}

#[derive(serde::Serialize)]
struct ListedSession {
    #[serde(flatten)]
    session: rook_core::SessionSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    tree: Option<rook_core::session_list::Row>,
}

async fn attention(
    State(s): State<Shared>,
    Query(query): Query<rook_core::attention::Query>,
) -> ApiResult<rook_core::attention::Page> {
    let after = query.cursor()?;
    let live = {
        let owners = s.live.read().await;
        let mut selected = std::collections::BTreeMap::new();
        for (&id, owner) in owners.iter() {
            if after.is_some_and(|after| id <= after) {
                continue;
            }
            if let Some(state) = owner.attention().filter(|s| s.questions + s.approvals + s.secrets > 0) {
                selected.insert(id, state);
                if selected.len() > query.count() + 1 {
                    selected.pop_last();
                }
            }
        }
        selected
    };
    history_read(s, move |rook| rook.live_attention_page(&query, &live)).await
}

async fn session_metadata(
    State(s): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<rook_store::SessionMeta> {
    let meta = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(session_id(&id)?, 256 * 1024)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?;
    Ok(Json(meta))
}

async fn sessions(
    State(s): State<Shared>,
    Query(query): Query<SessionListQuery>,
) -> ApiResult<Page<ListedSession>> {
    let summaries = s.rook.read().await.session_summaries()?;
    let items = if query.tree {
        rook_core::session_list::rows(&summaries)
            .into_iter()
            .map(|row| ListedSession { session: summaries[row.index].clone(), tree: Some(row) })
            .collect()
    } else {
        summaries.into_iter().map(|session| ListedSession { session, tree: None }).collect()
    };
    Ok(Json(Page::new(items)))
}

#[derive(Deserialize)]
struct TranscriptQuery {
    #[serde(default)]
    from: u64,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default = "default_body")]
    max_body: usize,
}

fn default_body() -> usize {
    8192
}

async fn transcript(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<TranscriptQuery>,
) -> ApiResult<Page<rook_core::TranscriptEntry>> {
    let rook = s.rook.read().await;
    let sid = rook_store::parse_session_id(&id)
        .ok_or_else(|| Fail(StatusCode::BAD_REQUEST, ApiError::new("bad_request", "not a session id")))?;
    let entries = rook.transcript(sid, q.from, q.limit.min(2000), q.max_body.min(1 << 20))?;
    let next = entries.last().map(|e| (e.seq + 1).to_string());
    Ok(Json(Page::new(entries).with_cursor(next)))
}

// Large compressed events are read on a blocking worker, never on the socket
// executor that also carries running turns and cancellation messages.
async fn history_read<T: Send + 'static>(
    s: Shared,
    read: impl FnOnce(&rook_core::Rook) -> rook_core::Result<T> + Send + 'static,
) -> ApiResult<T> {
    let queued =
        rook_core::runtime_diagnostics::queued(rook_core::runtime_diagnostics::Operation::HistoryRead);
    let result = tokio::task::spawn_blocking(move || {
        let _running = queued.map(|p| p.start());
        let waiting =
            rook_core::runtime_diagnostics::queued(rook_core::runtime_diagnostics::Operation::HistoryRead);
        let rook = s.rook.blocking_read();
        if let Some(waiting) = waiting {
            waiting.waited(rook_core::runtime_diagnostics::Metric::EngineLockWait);
        }
        read(&rook)
    })
    .await
    .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("internal", e.to_string())))??;
    Ok(Json(result))
}
#[derive(Deserialize, Default)]
struct LastAnswerQuery {
    #[serde(default)]
    summary: bool,
}
async fn last_answer(
    State(state): State<Shared>,
    Path(id): Path<String>,
    Query(query): Query<LastAnswerQuery>,
) -> ApiResult<rook_core::last_answer::Answer> {
    let session = session_id(&id)?;
    history_read(state, move |rook| rook.last_answer(session, query.summary)).await
}

async fn team_roles(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    history_read(s, |rook| Ok(serde_json::json!({"team_budget_usd":rook.config.agent.team_budget_usd,"roles":rook.config.agent.team_roles}))).await
}

async fn team_boards(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult<serde_json::Value> {
    let session = session_id(&id)?;
    history_read(s, move |rook| {
        if rook.store.get_session_limited(session, rook_core::diagnostics::MAX_SESSION_METADATA)?.is_none() {
            return Err(CoreError::NoSession(id));
        }
        Ok(serde_json::json!({"team_budget_usd":rook.config.agent.team_budget_usd,"roles":rook.config.agent.team_roles,"boards":rook.team_boards(session)?}))
    })
    .await
}

async fn delegated_results(
    State(s): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<Vec<rook_core::delegated_results::Receipt>> {
    let session = session_id(&id)?;
    history_read(s, move |rook| rook.delegated_results(session)).await
}

async fn model_selection(
    State(s): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<rook_core::model_selection::View> {
    let session = session_id(&id)?;
    history_read(s, move |rook| rook.model_selection(session)).await
}
async fn select_model(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::model_selection::Request>,
) -> ApiResult<rook_core::model_selection::Receipt> {
    let session = session_id(&id)?;
    // A confirmed picker edit may have added the selected alias on disk.
    s.config_if_changed().await;
    let permit = MODEL_SELECTION_OPS.clone().try_acquire_owned().map_err(|_| {
        Fail(
            StatusCode::TOO_MANY_REQUESTS,
            ApiError::new("busy", "model selection is busy; retry the same request later"),
        )
    })?;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session(session)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await.map_err(CoreError::Other)?;
    let queued =
        rook_core::runtime_diagnostics::queued(rook_core::runtime_diagnostics::Operation::ModelSelection);
    let receipt = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let _running = queued.map(|p| p.start());
        engine.blocking_read().select_model(session, &request)
    })
    .await
    .map_err(|e| CoreError::Other(e.to_string()))??;
    Ok(Json(receipt))
}

async fn conversation_export(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::conversation_export::Request>,
) -> ApiResult<rook_core::conversation_export::Export> {
    let session = session_id(&id)?;
    static READS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
    let permit = READS.clone().try_acquire_owned().map_err(|_| {
        Fail(StatusCode::TOO_MANY_REQUESTS, ApiError::new("busy", "export is busy; try again"))
    })?;
    history_read(s, move |r| {
        let _permit = permit;
        r.conversation_export(session, &request)
    })
    .await
}

async fn model_calls(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::model_calls::ReadRequest>,
) -> ApiResult<rook_core::model_calls::Artifact> {
    let session = session_id(&id)?;
    static READS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
    let permit = READS.clone().try_acquire_owned().map_err(|_| {
        Fail(StatusCode::TOO_MANY_REQUESTS, ApiError::new("busy", "model-call reader is busy; try again"))
    })?;
    history_read(s, move |r| {
        let _permit = permit;
        r.model_calls(session, &request)
    })
    .await
}

async fn history_page(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<rook_core::transcript::PageRequest>,
) -> ApiResult<rook_core::transcript::Page> {
    let session = session_id(&id)?;
    if q.from.is_some() && q.before.is_some() {
        return Err(Fail(
            StatusCode::BAD_REQUEST,
            ApiError::new("bad_request", "choose from or before, not both"),
        ));
    }
    history_read(s, move |r| r.transcript_page(session, &q)).await
}

async fn session_recall(
    State(s): State<Shared>,
    Query(q): Query<WorkspaceQuery>,
    Json(request): Json<rook_core::session_recall::Request>,
) -> ApiResult<rook_core::session_recall::Response> {
    static READS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
    let permit = READS.clone().try_acquire_owned().map_err(|_| {
        Fail(StatusCode::TOO_MANY_REQUESTS, ApiError::new("busy", "conversation recall is busy; try again"))
    })?;
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let response = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        engine.blocking_read().session_recall(&request)
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    Ok(Json(response))
}
async fn turns(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<rook_core::turns::Query>,
) -> ApiResult<rook_core::turns::Page> {
    let session = session_id(&id)?;
    history_read(s, move |r| rook_core::turns::page(r, session, &q)).await
}
async fn branches(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<rook_core::branches::Query>,
) -> ApiResult<rook_core::branches::Page> {
    let session = session_id(&id)?;
    history_read(s, move |r| rook_core::branches::page(r, session, &q)).await
}
#[derive(Deserialize)]
struct BranchEvent {
    event: u64,
}
async fn branch_from_event(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(q): Json<BranchEvent>,
) -> ApiResult<rook_core::branches::Forked> {
    let session = session_id(&id)?;
    history_read(s, move |r| rook_core::branches::from_event(r, session, q.event)).await
}
#[derive(Deserialize)]
struct RenameBranch {
    title: String,
}
async fn rename_branch(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(q): Json<RenameBranch>,
) -> ApiResult<rook_core::branches::Node> {
    let session = session_id(&id)?;
    history_read(s, move |r| rook_core::branches::rename(r, session, &q.title)).await
}
#[derive(Deserialize)]
struct BranchSummary {
    source: String,
    text: String,
    #[serde(default)]
    source_through: Option<u64>,
}
/// The response body owns the auxiliary future: disconnecting drops it rather
/// than leaving a detached model call running after its window closes.
async fn side_question(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_proto::aside::Request>,
) -> std::result::Result<Response, Fail> {
    request.validate().map_err(|why| Fail(StatusCode::BAD_REQUEST, ApiError::new("bad_request", why)))?;
    let session = session_id(&id)?;
    // Review the same route as the next foreground turn, even after a settings edit.
    s.config_if_changed().await;
    let workspace = s
        .rook
        .read()
        .await
        .store
        .get_session_limited(session, 256 * 1024)
        .map_err(CoreError::from)?
        .ok_or(CoreError::NoSession(id))?
        .workspace;
    let engine = s.engine_for(Some(std::path::Path::new(&workspace))).await.map_err(CoreError::Other)?;
    let stream = futures_util::stream::once(async move {
        let rook = engine.read().await;
        let reply = rook_core::asides::reply(&rook, session, request).await;
        serde_json::to_vec(&reply).map(axum::body::Bytes::from).map_err(std::io::Error::other)
    });
    Ok(([(axum::http::header::CONTENT_TYPE, "application/json")], axum::body::Body::from_stream(stream))
        .into_response())
}

#[derive(Deserialize)]
struct BranchSummaryQuery {
    source: String,
}
async fn branch_summary_draft(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<BranchSummaryQuery>,
) -> ApiResult<rook_core::branches::SummaryDraft> {
    let target = session_id(&id)?;
    let source = session_id(&q.source)?;
    history_read(s, move |r| rook_core::branches::draft_summary(r, source, target)).await
}
async fn branch_summary_suggest(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(q): Json<BranchSummaryQuery>,
) -> ApiResult<rook_core::branches::SummaryDraft> {
    let target = session_id(&id)?;
    let source = session_id(&q.source)?;
    let Json(suggestion) =
        history_read(s, move |r| rook_core::branches::prepare_summary_suggestion(r, source, target)).await?;
    Ok(Json(suggestion.generate().await?))
}
async fn branch_summary(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(q): Json<BranchSummary>,
) -> ApiResult<serde_json::Value> {
    let target = session_id(&id)?;
    let source = session_id(&q.source)?;
    history_read(s, move |r| {
        let event = rook_core::branches::transfer_summary_at(r, source, target, q.source_through, &q.text)?;
        Ok(serde_json::json!({ "event": event }))
    })
    .await
}
async fn bookmarks(
    State(s): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<rook_core::branches::Bookmarks> {
    let session = session_id(&id)?;
    history_read(s, move |r| rook_core::branches::bookmarks(r, session)).await
}
#[derive(Deserialize)]
struct MarkBookmark {
    event: u64,
    label: String,
}
async fn mark_bookmark(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(q): Json<MarkBookmark>,
) -> ApiResult<rook_core::branches::Bookmarks> {
    let session = session_id(&id)?;
    history_read(s, move |r| rook_core::branches::mark(r, session, q.event, &q.label)).await
}
#[derive(Deserialize)]
struct HistorySearch {
    q: String,
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    offset: u64,
    through: Option<u64>,
}
async fn history_search(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<HistorySearch>,
) -> ApiResult<rook_core::transcript::Matches> {
    let session = session_id(&id)?;
    if q.q.trim().is_empty() || q.q.len() > 256 {
        return Err(Fail(
            StatusCode::BAD_REQUEST,
            ApiError::new("bad_request", "history search needs 1–256 bytes of literal text"),
        ));
    }
    history_read(s, move |r| {
        r.transcript_search(
            session,
            &q.q,
            rook_core::transcript::Cursor { seq: q.seq, offset: q.offset, through: q.through },
        )
    })
    .await
}
#[derive(Deserialize, Default)]
struct HistoryOffset {
    #[serde(default)]
    offset: u64,
}
async fn history_entry(
    State(s): State<Shared>,
    Path((id, seq)): Path<(String, u64)>,
    Query(q): Query<HistoryOffset>,
) -> ApiResult<rook_core::transcript::EntryPage> {
    let session = session_id(&id)?;
    history_read(s, move |r| r.transcript_entry(session, seq, q.offset)).await
}
async fn history_quote(
    State(s): State<Shared>,
    Path((id, seq)): Path<(String, u64)>,
    Query(q): Query<HistoryOffset>,
) -> ApiResult<rook_core::transcript::Quote> {
    let session = session_id(&id)?;
    history_read(s, move |r| r.transcript_quote(session, seq, q.offset)).await
}
async fn history_image(
    State(s): State<Shared>,
    Path((id, seq, index)): Path<(String, u64, usize)>,
) -> ApiResult<rook_core::transcript::SavedToolImage> {
    if index >= rook_llm::images::MAX_IMAGES_PER_MESSAGE {
        return Err(Fail(
            StatusCode::BAD_REQUEST,
            ApiError::new("bad_request", "image index must be between 0 and 3"),
        ));
    }
    let session = session_id(&id)?;
    let permit = IMAGE_READS.clone().try_acquire_owned().map_err(|_| {
        Fail(
            StatusCode::TOO_MANY_REQUESTS,
            ApiError::new("busy", "saved image reader is busy; try again after it finishes"),
        )
    })?;
    history_read(s, move |r| {
        let _permit = permit;
        r.transcript_image(session, seq, index)
    })
    .await
}

#[derive(Deserialize)]
struct DiffQuery {
    #[serde(default)]
    diff: bool,
}

/// What a session did to the workspace, from its own checkpoints. The diffs are
/// opt-in: a session that rewrote a large file is a large answer.
async fn context(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<ContextQuery>,
) -> ApiResult<rook_core::ContextUsage> {
    // Scoped like `/api/memory`: what fraction of the window a session fills
    // depends on the model that project configured, and this daemon serves
    // several projects.
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    Ok(Json(rook.context_usage(session_id(&id)?, q.window)?))
}

async fn extension_ui(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<ContextQuery>,
) -> ApiResult<rook_proto::ChatEvent> {
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    Ok(Json(rook.extension_ui_snapshot(session_id(&id)?)?))
}

#[derive(serde::Deserialize)]
struct ContextQuery {
    /// Ask how the session would sit in a different model.
    #[serde(default)]
    window: Option<usize>,
    #[serde(default)]
    workspace: Option<std::path::PathBuf>,
}

async fn changes(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<DiffQuery>,
) -> ApiResult<rook_core::changes::Changes> {
    let rook = s.rook.read().await;
    Ok(Json(rook.changes(session_id(&id)?, q.diff)?))
}

fn session_id(id: &str) -> std::result::Result<u128, Fail> {
    rook_store::parse_session_id(id)
        .ok_or_else(|| Fail(StatusCode::BAD_REQUEST, ApiError::new("bad_request", "not a session id")))
}

#[derive(Deserialize)]
struct MemoryQuery {
    /// Facts from every workspace, not only this one.
    #[serde(default)]
    all: bool,
    /// Rank against this instead of listing, the way a turn would recall.
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    workspace: Option<std::path::PathBuf>,
}

#[derive(Deserialize)]
struct SleepQuery {
    workspace: Option<std::path::PathBuf>,
    #[serde(default)]
    global: bool,
}
async fn sleep_view(State(s): State<Shared>, Query(q): Query<SleepQuery>) -> ApiResult<serde_json::Value> {
    s.config_if_changed().await;
    Ok(Json(s.rook.read().await.sleep_view(q.global, q.workspace.as_deref())?))
}
async fn sleep_action(
    State(s): State<Shared>,
    Json(choice): Json<rook_core::service::sleep::Selection>,
) -> ApiResult<serde_json::Value> {
    s.config_if_changed().await;
    let engine = &s.rook;
    let review = engine.read().await.prepare_sleep(&choice)?;
    if let Some(review) = review {
        let _permit = crate::auto_sleep::RUN
            .try_acquire()
            .map_err(|_| CoreError::Other("A review is already running".into()))?;
        let results = review.run().await?;
        if let Some(text) = results.draft() {
            return Ok(Json(serde_json::json!({"draft":text})));
        }
        let count = engine.read().await.finish_sleep(results)?;
        return Ok(Json(serde_json::json!({"reviewed":count})));
    }
    Ok(Json(serde_json::json!({"ok":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphRequest {
    workspace: std::path::PathBuf,
    selection: rook_tools::project_graph::Browse,
}

async fn project_graph(
    State(s): State<Shared>,
    Json(body): Json<GraphRequest>,
) -> ApiResult<serde_json::Value> {
    static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let permit = READS.try_acquire().map_err(|_| CoreError::Other("graph busy".into()))?;
    let engine = s.engine_for(Some(&body.workspace)).await.map_err(CoreError::Other)?;
    // Release the engine read lock before walking the project or ranking source lines.
    let (cache, root, limit) = {
        let rook = engine.read().await;
        (rook.graph_cache(), rook.workspace.clone(), rook.config.sandbox.max_files_searched)
    };
    let page = tokio::spawn(async move {
        let _permit = permit;
        cache.browse(root, limit, body.selection).await
    })
    .await
    .map_err(|e| CoreError::Other(e.to_string()))?
    .map_err(|e| CoreError::Other(e.to_string()))?;
    Ok(Json(page))
}

async fn memory(
    State(s): State<Shared>,
    Query(query): Query<MemoryQuery>,
) -> ApiResult<Page<rook_core::Fact>> {
    // Scoped to the project asked about rather than to the daemon's own. A fact
    // is remembered against a workspace, so answering from the wrong one is not
    // a smaller answer but a different question.
    let engine = s.engine_for(query.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    let book = rook.memory()?;
    let workspace = rook.workspace.display().to_string();
    let facts: Vec<rook_core::Fact> = match &query.q {
        // The budget a turn would spend, doubled: this is a person reading, and
        // seeing one fact more than the agent gets is not a problem.
        Some(text) => rook.recall(text, rook.config.memory.context_budget_tokens * 2)?,
        None if query.all => book.facts.clone(),
        None => book.in_scope(&workspace).cloned().collect(),
    };
    Ok(Json(Page::new(facts)))
}

/// Put every configured endpoint back in the rotation and ask each one.
///
/// Here rather than only in the CLI because the set of endpoints that are out
/// lives in the memory of the process that talks to them, and that process is
/// this one: a terminal that rechecked on its own would clear its own empty
/// set and leave the daemon believing what it believed a minute ago.
async fn recheck_models(State(s): State<Shared>) -> ApiResult<Page<rook_core::models::Answered>> {
    s.config_if_changed().await;
    let vault = rook_core::Vault::load().unwrap_or_else(|_| rook_core::Vault::empty());
    let config = s.rook.read().await.config.clone();
    Ok(Json(Page::new(rook_core::models::recheck(&config, &vault).await)))
}

async fn offline_models(State(s): State<Shared>) -> ApiResult<Page<rook_core::models::Answered>> {
    s.config_if_changed().await;
    let config = s.rook.read().await.config.clone();
    tokio::task::spawn_blocking(move || {
        let vault = rook_core::Vault::load().unwrap_or_else(|_| rook_core::Vault::empty());
        Json(Page::new(rook_core::models::offline_catalog(
            &config,
            &vault,
            &rook_core::paths::home().join("cache"),
        )))
    })
    .await
    .map_err(|_| {
        Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("offline_models", "model cache reader stopped"))
    })
}

static PRICE_OPS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
fn price_fail(message: impl Into<String>) -> Fail {
    Fail(StatusCode::CONFLICT, ApiError::new("price_reference", message.into()))
}
fn price_permit() -> Result<tokio::sync::OwnedSemaphorePermit, Fail> {
    PRICE_OPS
        .clone()
        .try_acquire_owned()
        .map_err(|_| price_fail("price reference work is busy; retry after it finishes"))
}
async fn price_references() -> ApiResult<rook_core::price_catalog::Listing> {
    let permit = price_permit()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let vault = rook_core::Vault::load().map_err(|e| price_fail(e.to_string()))?;
        rook_core::price_catalog::inspect(
            &rook_core::paths::config_file(),
            &rook_core::paths::home().join("cache"),
            &vault,
            None,
        )
        .map(Json)
        .map_err(price_fail)
    })
    .await
    .map_err(|e| price_fail(e.to_string()))?
}
async fn refresh_prices() -> ApiResult<rook_core::price_catalog::Listing> {
    let permit = price_permit()?;
    let settings =
        tokio::task::spawn_blocking(|| rook_core::Config::load().map(|config| config.price_catalog))
            .await
            .map_err(|e| price_fail(e.to_string()))?
            .map_err(|e| price_fail(e.to_string()))?;
    rook_core::price_catalog::refresh(&rook_core::paths::home().join("cache"), settings)
        .await
        .map_err(price_fail)?;
    drop(permit);
    price_references().await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyPrices {
    source: String,
    review_token: String,
}
async fn apply_prices(Json(body): Json<ApplyPrices>) -> ApiResult<rook_core::price_catalog::Listing> {
    if body.source.len() > 256 || body.review_token.len() != 64 {
        return Err(price_fail("invalid source or review token; inspect again"));
    }
    let permit = price_permit()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let vault = rook_core::Vault::load().map_err(|e| price_fail(e.to_string()))?;
        rook_core::price_catalog::apply(
            &rook_core::paths::config_file(),
            &rook_core::paths::home().join("cache"),
            &vault,
            &body.source,
            &body.review_token,
        )
        .map(Json)
        .map_err(price_fail)
    })
    .await
    .map_err(|e| price_fail(e.to_string()))?
}

/// What is set and whether it answers. There is no endpoint that returns a
/// value, and adding one would undo the rest of this: a browser that can read a
/// secret is a browser that can leak one, and the page never needs to.
async fn secrets(State(_): State<Shared>) -> ApiResult<Page<rook_core::Named>> {
    let vault = rook_core::Vault::load().map_err(Fail::from)?;
    Ok(Json(Page::new(vault.named())))
}

/// Values use this write-only route, never websocket answers or chat history.
async fn private_input(
    State(state): State<Shared>,
    Path((session, id)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> ApiResult<serde_json::Value> {
    use rook_proto::SecretStatus;
    let invalid = || Fail(StatusCode::BAD_REQUEST, ApiError::new("bad_request", "invalid private response"));
    // Generic parse errors: serde's diagnostic must never echo submitted values.
    let body: serde_json::Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
    let fields = body.as_object().ok_or_else(invalid)?;
    if fields.len() > 2 || fields.keys().any(|key| key != "status" && key != "value") {
        return Err(invalid());
    }
    let status = match fields.get("status").and_then(|s| s.as_str()) {
        Some("saved") => SecretStatus::Saved,
        Some("declined") => SecretStatus::Declined,
        Some("skipped") => SecretStatus::Skipped,
        Some("cancelled") => SecretStatus::Cancelled,
        _ => return Err(invalid()),
    };
    let value = match fields.get("value") {
        None => None,
        Some(serde_json::Value::String(value)) if !value.is_empty() && value.len() <= 8192 => {
            Some(value.clone())
        }
        _ => return Err(invalid()),
    };
    if (status == SecretStatus::Saved) != value.is_some() || session.len() > 64 || id.len() > 128 {
        return Err(invalid());
    }
    let stale = || {
        Fail(
            StatusCode::CONFLICT,
            ApiError::new("expired_input", "this private request is no longer waiting"),
        )
    };
    let input = {
        let live = state.live.read().await;
        // Delegated sessions share their root's broker. Bind both the session
        // and nonce instead of assuming the session has its own live entry.
        let mut candidates = live
            .values()
            .filter(|live| live.running())
            .filter_map(|live| live.private_input())
            .filter(|input| input.accepts(&id, &session));
        let input = candidates.next().ok_or_else(stale)?;
        if candidates.next().is_some() {
            return Err(stale());
        }
        input
    };
    let permit = PRIVATE_INPUT_OPS.clone().try_acquire_owned().map_err(|_| {
        Fail(StatusCode::TOO_MANY_REQUESTS, ApiError::new("busy", "private input is busy; try again"))
    })?;
    let actual = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        input.respond(&id, &session, status, value.as_deref())
    })
    .await
    .map_err(|_| {
        Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("private_input_failed", "private input failed"))
    })?
    .ok_or_else(stale)?;
    Ok(Json(serde_json::json!({ "status": actual })))
}

#[derive(Deserialize)]
struct SetSecret {
    name: String,
    /// The value itself, typed by a person into a page or a terminal. It
    /// travels this way once, over the loopback connection the daemon listens
    /// on, and is never sent back.
    #[serde(default)]
    value: Option<String>,
    /// Or where the value already lives, which is better when it does.
    #[serde(default)]
    source: Option<String>,
}

async fn set_secret(State(_): State<Shared>, Json(body): Json<SetSecret>) -> ApiResult<serde_json::Value> {
    let mut vault = rook_core::Vault::load().map_err(Fail::from)?;
    match (body.value, body.source) {
        (_, Some(source)) => {
            let parsed = rook_core::Source::parse(&source).ok_or_else(|| {
                Fail(
                    StatusCode::BAD_REQUEST,
                    ApiError::new(
                        "bad_request",
                        format!("{source:?} is not a source — env:NAME, cmd:…, keychain:service/account"),
                    ),
                )
            })?;
            vault.refer(&body.name, &parsed).map_err(Fail::from)?;
        }
        (Some(value), None) if !value.trim().is_empty() => {
            vault.keep(&body.name, &value).map_err(Fail::from)?;
        }
        _ => {
            return Err(Fail(
                StatusCode::BAD_REQUEST,
                ApiError::new("bad_request", "a secret needs a value or a source"),
            ));
        }
    }
    Ok(Json(serde_json::json!({ "kept": body.name })))
}

#[derive(Deserialize)]
struct ForgetSecret {
    name: String,
}

async fn forget_secret(
    State(_): State<Shared>,
    Json(body): Json<ForgetSecret>,
) -> ApiResult<serde_json::Value> {
    let mut vault = rook_core::Vault::load().map_err(Fail::from)?;
    let dropped = vault.forget(&body.name).map_err(Fail::from)?;
    Ok(Json(serde_json::json!({ "dropped": dropped })))
}

#[derive(Deserialize)]
struct DocsQuery {
    #[serde(default)]
    version: Option<String>,
}

async fn docs_kept(State(s): State<Shared>) -> ApiResult<Page<rook_core::docs::Kept>> {
    let rook = s.rook.read().await;
    Ok(Json(Page::new(rook.docs_kept()?)))
}

async fn docs(
    State(s): State<Shared>,
    Path(topic): Path<String>,
    Query(query): Query<DocsQuery>,
) -> ApiResult<rook_core::DocSet> {
    let rook = s.rook.read().await;
    match rook.docs(&topic, query.version.as_deref())? {
        Some(set) => Ok(Json(set)),
        // Not an error, but not a set either: 404 is how the caller tells "no
        // copy yet" from "the store would not answer", and the two lead
        // different places.
        None => Err(Fail(
            StatusCode::NOT_FOUND,
            ApiError::new("no_docs", format!("nothing is kept for {topic:?}")),
        )),
    }
}

#[derive(Deserialize)]
struct GatherDocs {
    topic: String,
    #[serde(default)]
    version: Option<String>,
    /// Ask the sources what changed in a set already here, rather than
    /// gathering one that is not.
    #[serde(default)]
    refresh: bool,
}

/// Read a topic's documentation off the web and keep it.
///
/// The one endpoint here that reaches the network on purpose, and it does it
/// because the daemon is the process that may write to the store: a window
/// that gathered its own copy would have nowhere to put it.
async fn gather_docs(State(s): State<Shared>, Json(body): Json<GatherDocs>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.read().await;
    let version = body.version.unwrap_or_else(|| rook_core::docs::LATEST.into());
    let sources = rook.doc_sources()?;
    // A refresh of something already here asks each page's source with the
    // validator it gave, so a set that has not moved costs a round trip per
    // page and no bodies at all.
    if body.refresh
        && let Some(kept) = rook.docs(&body.topic, Some(&version))?
    {
        let (reference, checked) = rook.recheck_docs(&kept, &sources).await?;
        return Ok(Json(serde_json::json!({
            "ref": reference,
            "set": checked.set,
            // Said, because "none had changed" is a result and "nothing was
            // checked, it was gathered" is a different one — and a caller that
            // cannot tell them apart prints the wrong sentence.
            "checked": true,
            "changed": checked.changed,
            "notes": checked.unreadable,
        })));
    }
    let (reference, set, notes) = rook.gather_docs(&body.topic, &version, &sources).await?;
    Ok(Json(
        serde_json::json!({ "ref": reference, "set": set, "checked": false, "changed": [], "notes": notes }),
    ))
}

#[derive(Deserialize)]
struct ForgetDocs {
    topic: String,
    #[serde(default)]
    version: Option<String>,
}

async fn forget_docs(State(s): State<Shared>, Json(body): Json<ForgetDocs>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.read().await;
    let dropped = rook.forget_docs(&body.topic, body.version.as_deref())?;
    Ok(Json(serde_json::json!({ "dropped": dropped })))
}

#[derive(Deserialize)]
struct SearchMemory {
    q: String,
    #[serde(default)]
    workspace: Option<std::path::PathBuf>,
}

/// Scored search, which is not what `GET /api/memory?q=` does: that ranks by
/// what would fit in a turn's budget. Both exist because both are asked.
async fn memory_search(
    State(s): State<Shared>,
    Query(query): Query<SearchMemory>,
) -> ApiResult<Page<rook_core::memory::Hit>> {
    let engine = s.engine_for(query.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    Ok(Json(Page::new(rook.memory_search(&query.q)?)))
}

#[derive(Deserialize)]
struct Remember {
    #[serde(default)]
    exact_project: bool,
    text: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    global: bool,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    workspace: Option<std::path::PathBuf>,
}

async fn remember(State(s): State<Shared>, Json(body): Json<Remember>) -> ApiResult<serde_json::Value> {
    let engine = s.engine_for(body.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    let scope = if body.global {
        rook_core::Scope::Global
    } else {
        rook_core::Scope::Project(rook.workspace.display().to_string())
    };
    let mut fact = rook_core::Fact::new(body.text, scope).with_tags(body.tags);
    fact.pinned = body.pinned;
    let id = fact.id.clone();
    let learned = if body.exact_project {
        if body.global || body.pinned || fact.text.is_empty() || fact.text.len() > 65536 {
            return Err(CoreError::Other("Invalid project note".into()).into());
        }
        rook.remember_project_fact(&fact.text)?
    } else {
        rook.remember(fact, Some("added over the API".into()))?
    };
    Ok(Json(serde_json::json!({ "id": id, "learned": learned })))
}

async fn memory_history(State(s): State<Shared>) -> ApiResult<Page<rook_core::MemoryVersion>> {
    let rook = s.rook.read().await;
    Ok(Json(Page::new(rook.memory_history()?)))
}

#[derive(Deserialize)]
struct Pair {
    a: String,
    b: String,
}

type Changes = Page<(rook_core::memory::Change, rook_core::Fact)>;

async fn memory_diff(State(s): State<Shared>, Query(pair): Query<Pair>) -> ApiResult<Changes> {
    let rook = s.rook.read().await;
    // The prefixes are resolved here because only the process holding the store
    // can say whether one is ambiguous.
    let (a, b) = (rook.object_named(&pair.a)?, rook.object_named(&pair.b)?);
    Ok(Json(Page::new(rook.memory_diff(&a, &b)?)))
}

#[derive(Deserialize)]
struct Since {
    days: i64,
}

async fn memory_since(State(s): State<Shared>, Query(since): Query<Since>) -> ApiResult<Changes> {
    let rook = s.rook.read().await;
    Ok(Json(Page::new(rook.memory_since(rook_store::now_unix() - since.days * 86_400)?)))
}

#[derive(Deserialize)]
struct Forget {
    /// An id or the exact text, the same two things `rook memory rm` takes.
    id: String,
}

async fn forget(State(s): State<Shared>, Json(body): Json<Forget>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.read().await;
    match rook.forget(&body.id, Some("forgotten from the web UI".into()))? {
        Some(fact) => Ok(Json(serde_json::json!({ "forgot": fact }))),
        None => {
            Err(Fail(StatusCode::NOT_FOUND, ApiError::new("not_found", format!("no fact {:?}", body.id))))
        }
    }
}

#[derive(Deserialize)]
struct GoalBody {
    goal: String,
}

async fn set_goal(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<GoalBody>,
) -> ApiResult<serde_json::Value> {
    let rook = s.rook.read().await;
    rook.set_goal(session_id(&id)?, &body.goal)?;
    Ok(Json(serde_json::json!({ "goal": body.goal })))
}

#[derive(Deserialize)]
struct RewindBody {
    /// Where to rewind to. The transcript numbers every event.
    to_seq: u64,
    /// Put the workspace files back as well. Off is a fork of the conversation
    /// alone, which is the reversible half.
    #[serde(default)]
    restore_files: bool,
}

/// Forks rather than truncating, so the rewound-past turns stay readable —
/// which is why this is a POST that answers with a new session id.
/// Move a session to another workspace. See `Rook::move_session` for why this
/// is a named act and not something a connection can do by standing elsewhere.
async fn move_session(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<MoveBody>,
) -> ApiResult<rook_store::SessionMeta> {
    let rook = s.rook.read().await;
    Ok(Json(rook.move_session(session_id(&id)?, std::path::Path::new(&body.to))?))
}

#[derive(Deserialize)]
struct MoveBody {
    /// Where the session's turns should run from now on.
    to: String,
}

async fn rewind(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<RewindBody>,
) -> ApiResult<rook_core::Rewind> {
    let rook = s.rook.read().await;
    Ok(Json(rook.rewind(session_id(&id)?, body.to_seq, body.restore_files)?))
}

#[derive(Deserialize)]
struct McpQuery {
    workspace: Option<std::path::PathBuf>,
    session: Option<String>,
}

async fn mcp_session(
    s: &Shared,
    q: &McpQuery,
) -> Result<(Arc<rook_core::McpSession>, std::path::PathBuf), Fail> {
    if q.workspace.is_some() && q.session.is_some() {
        return Err(Fail(
            StatusCode::BAD_REQUEST,
            ApiError::new("invalid_scope", "choose workspace or session, not both"),
        ));
    }
    let workspace = match &q.session {
        Some(id) => {
            let id = session_id(id)?;
            let rook = s.rook.read().await;
            Some(
                rook.store
                    .get_session(id)
                    .map_err(CoreError::from)?
                    .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(id)))?
                    .workspace
                    .into(),
            )
        }
        None => q.workspace.clone(),
    };
    let engine = s.engine_for(workspace.as_deref()).await.map_err(CoreError::Other)?;
    let equipment = s.equipment_for(&engine).await;
    let shared = equipment
        .get_or_init(|| async {
            let rook = engine.read().await;
            crate::chat::Shared::for_project(&rook).await
        })
        .await;
    let workspace = engine.read().await.workspace.clone();
    Ok((shared.mcp.clone(), workspace))
}

async fn mcp_status(
    State(s): State<Shared>,
    Query(q): Query<McpQuery>,
) -> ApiResult<rook_core::mcp_connections::Report> {
    Ok(Json(mcp_session(&s, &q).await?.0.report()))
}

async fn mcp_reconnect(
    State(s): State<Shared>,
    Path(name): Path<String>,
    Query(q): Query<McpQuery>,
) -> ApiResult<rook_core::mcp_connections::Report> {
    let (session, workspace) = mcp_session(&s, &q).await?;
    session
        .reconnect_in(&workspace, &name)
        .await
        .map(Json)
        .map_err(|message| Fail(StatusCode::CONFLICT, ApiError::new("mcp_reconnect_failed", message)))
}

async fn skills(
    State(s): State<Shared>,
    Query(q): Query<WorkspaceQuery>,
) -> ApiResult<Page<rook_skills::SkillCard>> {
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    Ok(Json(Page::new(rook.catalog())))
}

/// Which project is being asked about. A skill can come from the project as
/// well as from the user, so the daemon's own is not an answer for another's.
#[derive(Deserialize)]
struct WorkspaceQuery {
    #[serde(default)]
    workspace: Option<std::path::PathBuf>,
}

async fn skill(
    State(s): State<Shared>,
    Path(name): Path<String>,
    Query(q): Query<WorkspaceQuery>,
) -> ApiResult<rook_skills::SkillDetail> {
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    Ok(Json(rook.skills().resolve(&name, rook.env()).map_err(CoreError::from)?.detail()))
}

async fn skill_history(
    State(s): State<Shared>,
    Path(name): Path<String>,
) -> ApiResult<Page<rook_core::SkillVersionRecord>> {
    let rook = s.rook.read().await;
    Ok(Json(Page::new(rook.skill_history(&name)?)))
}

#[derive(Deserialize)]
struct Named {
    name: String,
    source: Option<String>,
}

/// Fetching a source and unpacking it is not something to hold a runtime
/// worker for, and neither is walking a skill's files into the store.
async fn install_skill(State(s): State<Shared>, Json(body): Json<Named>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.clone().read_owned().await;
    let path =
        tokio::task::spawn_blocking(move || rook.install_skill_from(&body.name, body.source.as_deref()))
            .await
            .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("panic", e.to_string())))??;
    Ok(Json(serde_json::json!({ "path": path })))
}

/// Takes a body it does not read, and that is the point: a JSON body is what
/// makes a cross-origin simple POST impossible without a preflight, and this
/// rewrites skills from the network.
async fn update_skills(
    State(s): State<Shared>,
    Json(_): Json<serde_json::Value>,
) -> ApiResult<serde_json::Value> {
    let rook = s.rook.clone().read_owned().await;
    let skills = tokio::task::spawn_blocking(move || rook.update_skills())
        .await
        .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("panic", e.to_string())))??;
    Ok(Json(serde_json::json!({ "skills": skills })))
}

/// What the latest release is. A `GET`, because asking changes nothing — and
/// the answer is a network round trip, so nothing calls it on a timer.
async fn check_for_update(State(s): State<Shared>) -> ApiResult<serde_json::Value> {
    let proxy = s.rook.read().await.config.proxy.for_install();
    let found = rook_core::upgrade::check(&proxy)
        .await
        .map_err(|e| Fail(StatusCode::BAD_GATEWAY, ApiError::new("update", e)))?;
    Ok(Json(serde_json::json!(found)))
}

/// Fetch it and put it in place. The daemon replaces its own binary here: the
/// process keeps running on the bytes it started with, so the answer says what
/// has to happen before the new one is the one serving.
async fn apply_update(
    State(s): State<Shared>,
    Json(_): Json<serde_json::Value>,
) -> ApiResult<serde_json::Value> {
    let proxy = s.rook.read().await.config.proxy.for_install();
    let found = rook_core::upgrade::check(&proxy)
        .await
        .map_err(|e| Fail(StatusCode::BAD_GATEWAY, ApiError::new("update", e)))?;
    if !found.newer {
        return Ok(Json(serde_json::json!({ "applied": false, "check": found })));
    }
    let layout = rook_core::upgrade::Layout::here()
        .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("update", e)))?;
    let done = rook_core::upgrade::apply(&found, &layout, &proxy)
        .await
        .map_err(|e| Fail(StatusCode::BAD_GATEWAY, ApiError::new("update", e)))?;
    Ok(Json(serde_json::json!({ "applied": true, "update": done })))
}

/// Put back what the last update replaced. Asks the network nothing: the
/// version to go back to is already on the disk, which is what makes this
/// available when an update is the thing that went wrong.
async fn rollback_update(Json(_): Json<serde_json::Value>) -> ApiResult<serde_json::Value> {
    let layout = rook_core::upgrade::Layout::here()
        .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("update", e)))?;
    let done = rook_core::upgrade::rollback(&layout)
        .map_err(|e| Fail(StatusCode::CONFLICT, ApiError::new("update", e)))?;
    Ok(Json(serde_json::json!(done)))
}

#[derive(Deserialize)]
struct NewSkill {
    name: String,
    description: String,
}

async fn new_skill(State(s): State<Shared>, Json(body): Json<NewSkill>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.read().await;
    Ok(Json(serde_json::json!({ "dir": rook.new_skill(&body.name, &body.description)? })))
}

#[derive(Deserialize)]
struct Note {
    #[serde(default)]
    message: Option<String>,
}

async fn capture_skill(
    State(s): State<Shared>,
    Path(name): Path<String>,
    Json(body): Json<Note>,
) -> ApiResult<serde_json::Value> {
    let rook = s.rook.clone().read_owned().await;
    let (set, id) = tokio::task::spawn_blocking(move || rook.capture_skill(&name, body.message))
        .await
        .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("panic", e.to_string())))??;
    Ok(Json(serde_json::json!({ "set": set, "object": id.to_hex() })))
}

#[derive(Deserialize)]
struct Object {
    object: String,
}

async fn rollback_skill(
    State(s): State<Shared>,
    Path(name): Path<String>,
    Json(body): Json<Object>,
) -> ApiResult<rook_core::Rollback> {
    let rook = s.rook.clone().read_owned().await;
    let done = tokio::task::spawn_blocking(move || {
        let id = rook.object_named(&body.object)?;
        rook.rollback_skill(&name, &id)
    })
    .await
    .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("panic", e.to_string())))??;
    Ok(Json(done))
}

type SkillChanges = Page<(String, rook_core::fileset::Change)>;

async fn skill_diff(State(s): State<Shared>, Query(pair): Query<Pair>) -> ApiResult<SkillChanges> {
    let rook = s.rook.read().await;
    let (a, b) = (rook.object_named(&pair.a)?, rook.object_named(&pair.b)?);
    Ok(Json(Page::new(rook.skill_diff(&a, &b)?)))
}

async fn skill_why(
    State(s): State<Shared>,
    Path(name): Path<String>,
    Query(q): Query<WorkspaceQuery>,
) -> ApiResult<rook_core::SkillWhy> {
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    Ok(Json(rook.why_skill(&name)?))
}

#[derive(Deserialize)]
struct Offered {
    #[serde(default)]
    q: String,
    /// Fetch the sources again rather than answering from the cache.
    #[serde(default)]
    refresh: bool,
}

/// What the configured sources offer, and what went wrong reaching any of them
/// — the errors travel with the answer because a shorter list and a source
/// that was down look identical without them.
async fn skills_offered(State(s): State<Shared>, Query(q): Query<Offered>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.clone().read_owned().await;
    let (offered, errors) =
        tokio::task::spawn_blocking(move || rook.skills_offered(&q.q, q.refresh))
            .await
            .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("panic", e.to_string())))?;
    Ok(Json(serde_json::json!({ "items": offered, "errors": errors })))
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default = "default_limit")]
    limit: usize,
    /// The same two filters the command line has. Without them a client routing
    /// a narrowed search through here would get a wider answer and no sign that
    /// its narrowing was dropped.
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    conversation: bool,
}

/// A job without what it printed. The list is polled, and four jobs are four
/// capped outputs; the one being read asks for itself.
#[derive(serde::Serialize)]
struct JobLine {
    id: String,
    command: String,
    started_at: i64,
    exit_code: Option<i32>,
}

#[derive(Deserialize)]
struct Which {
    workspace: Option<std::path::PathBuf>,
}

/// The commands a project has left running, or nothing if it has run no turn:
/// the registry is built with the rest of its equipment when the first one is
/// served, and asking is not a reason to build it.
async fn running_in(s: &Shared, which: &Which) -> Result<Option<Arc<rook_tools::jobs::Jobs>>, Fail> {
    let engine = s.engine_for(which.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let equipment = s.equipment_for(&engine).await;
    let running = equipment.get().map(|shared| shared.jobs.clone());
    Ok(running)
}

fn no_such_job(id: &str) -> Fail {
    Fail(StatusCode::NOT_FOUND, ApiError::new("not_found", format!("no background command {id}")))
}

async fn jobs(State(s): State<Shared>, Query(which): Query<Which>) -> ApiResult<Page<JobLine>> {
    let Some(jobs) = running_in(&s, &which).await? else { return Ok(Json(Page::new(Vec::new()))) };
    let listed = jobs
        .list()
        .into_iter()
        .map(|j| JobLine { id: j.id, command: j.command, started_at: j.started_at, exit_code: j.exit_code })
        .collect();
    Ok(Json(Page::new(listed)))
}

async fn job(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(which): Query<Which>,
) -> ApiResult<rook_tools::jobs::Job> {
    let found = running_in(&s, &which).await?.and_then(|jobs| jobs.get(&id));
    found.map(Json).ok_or_else(|| no_such_job(&id))
}

/// Answers with the job as it stands, not as it will be: the kill happens in
/// the task that owns the child, so the exit code arrives on a later read.
async fn stop_job(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(which): Query<Which>,
) -> ApiResult<rook_tools::jobs::Job> {
    let Some(jobs) = running_in(&s, &which).await? else { return Err(no_such_job(&id)) };
    if !jobs.stop(&id) {
        return Err(no_such_job(&id));
    }
    jobs.get(&id).map(Json).ok_or_else(|| no_such_job(&id))
}

async fn search(
    State(s): State<Shared>,
    Query(query): Query<SearchQuery>,
) -> ApiResult<rook_core::search::Found> {
    let rook = s.rook.read().await;
    let session = match query.session.as_deref() {
        Some(spec) => Some(rook_store::parse_session_id(spec).ok_or_else(|| {
            Fail(StatusCode::BAD_REQUEST, ApiError::new("bad_request", "not a session id"))
        })?),
        None => None,
    };
    let options = rook_core::search::Search {
        limit: query.limit.min(200),
        session,
        conversation_only: query.conversation,
        ..Default::default()
    };
    Ok(Json(rook.search(&query.q, &options)?))
}

#[derive(Deserialize)]
struct Naming {
    workspace: Option<std::path::PathBuf>,
    /// What has been typed after the `@`. Empty is a question — "what is here" —
    /// and is answered with the first few rather than with nothing.
    #[serde(default)]
    fragment: String,
    #[serde(default = "eight")]
    limit: usize,
}

fn eight() -> usize {
    8
}

/// Workspace files a fragment names, best first.
///
/// The browser cannot walk a filesystem, so the ranking that the TUI does for
/// itself has to come from here — the alternative was a front end where naming
/// a file means typing the path, which is the thing the gesture exists to
/// avoid.
///
/// The walk is capped by `[sandbox] max_files_searched`, the same setting that
/// caps the search tool's looking, and the limit on what comes back is capped
/// again here: a client asking for ten thousand suggestions is asking for a
/// response nobody can read.
async fn naming(State(s): State<Shared>, Query(query): Query<Naming>) -> ApiResult<Vec<String>> {
    let engine = s.engine_for(query.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read().await;
    let here = rook_core::mention::here(&rook.workspace, rook.config.sandbox.max_files_searched);
    Ok(Json(rook_core::mention::matching(&here, &query.fragment, query.limit.clamp(1, 50))))
}

#[derive(Deserialize)]
struct NewCheckpoint {
    name: String,
    #[serde(default)]
    path: Option<std::path::PathBuf>,
}

async fn create_checkpoint(
    State(s): State<Shared>,
    Json(body): Json<NewCheckpoint>,
) -> ApiResult<serde_json::Value> {
    let rook = s.rook.clone().read_owned().await;
    let (set, id) = blocking(move || rook.checkpoint(&body.name, body.path.as_deref())).await?;
    Ok(Json(serde_json::json!({ "set": set, "object": id.to_hex() })))
}

#[derive(Deserialize)]
struct Restore {
    object: String,
    to: std::path::PathBuf,
}

async fn restore_checkpoint(
    State(s): State<Shared>,
    Json(body): Json<Restore>,
) -> ApiResult<serde_json::Value> {
    let rook = s.rook.clone().read_owned().await;
    let written = blocking(move || {
        let id = rook.object_named(&body.object)?;
        rook.restore_checkpoint(&id, &body.to)
    })
    .await?;
    Ok(Json(serde_json::json!({ "restored": written })))
}

async fn checkpoints(State(s): State<Shared>) -> ApiResult<Page<serde_json::Value>> {
    let rook = s.rook.read().await;
    let items = rook
        .checkpoints()?
        .into_iter()
        .map(|(name, id)| serde_json::json!({ "ref": name, "object": id.to_hex() }))
        .collect();
    Ok(Json(Page::new(items)))
}

#[derive(Deserialize)]
struct MaintenanceBody {
    #[serde(default = "yes")]
    dry_run: bool,
}

fn yes() -> bool {
    true
}

/// Prune and collect. Defaults to a dry run: a destructive default behind a
/// single button click is how a UI eats someone's history.
#[derive(Deserialize)]
struct Stop {
    /// Stop even though a turn is running. Without it a busy daemon says what
    /// it is doing instead: a turn taken out from under someone keeps whatever
    /// it had already written and loses the rest, and that is a decision to be
    /// made with the number in front of you.
    #[serde(default)]
    force: bool,
}

/// Stop the daemon, which otherwise meant finding its process id.
async fn stop(State(s): State<Shared>, Json(body): Json<Stop>) -> ApiResult<serde_json::Value> {
    let running = s.turns_running();
    if running > 0 && !body.force {
        return Err(Fail(
            StatusCode::CONFLICT,
            ApiError::new("busy", format!("{running} turn(s) still running"))
                .with_hint("stop them, or ask again with force to end them where they are"),
        ));
    }
    s.stopping.notify_one();
    Ok(Json(serde_json::json!({ "stopping": true, "turns_interrupted": running })))
}

/// What is being written right now, and by whom.
///
/// A lock nobody can look at is one that cannot be debugged when it wedges,
/// which is the usual complaint about locks. Per project, because that is the
/// scope a claim has.
async fn writing(State(s): State<Shared>, Query(q): Query<WorkspaceQuery>) -> ApiResult<Vec<Writer>> {
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(rook_core::CoreError::Other)?;
    let held = engine.read().await.being_written();
    Ok(Json(
        held.into_iter()
            .map(|(path, by)| Writer {
                path: path.display().to_string(),
                session: rook_store::format_session_id(by.session),
                held_for_secs: rook_store::now_unix().saturating_sub(by.since).max(0) as u64,
            })
            .collect(),
    ))
}

#[derive(serde::Serialize)]
struct Writer {
    path: String,
    session: String,
    held_for_secs: u64,
}

/// On a thread of its own, because it is the one request here that is neither
/// quick nor waiting on IO: a prune walks every session, a collection walks
/// every object, and training a dictionary is zstd doing arithmetic for as long
/// as that takes. Run where it was awaited, it holds a runtime worker for all of
/// it, and on a small machine that is the thread the chat socket needed to say
/// anything at all.
async fn maintenance(
    State(s): State<Shared>,
    Json(body): Json<MaintenanceBody>,
) -> ApiResult<rook_core::MaintenanceReport> {
    let rook = s.rook.clone().read_owned().await;
    let report = tokio::task::spawn_blocking(move || rook.maintenance(body.dry_run))
        .await
        .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("panic", e.to_string())))??;
    Ok(Json(report))
}

#[derive(Deserialize)]
struct DryRun {
    #[serde(default)]
    dry_run: bool,
}

/// Each of these walks the whole store, so each goes on a blocking thread: on a
/// small machine the runtime worker it would hold is the one the chat socket
/// needs.
async fn gc(State(s): State<Shared>, Json(body): Json<DryRun>) -> ApiResult<rook_store::GcReport> {
    let rook = s.rook.clone().read_owned().await;
    Ok(Json(blocking(move || rook.collect_garbage(body.dry_run)).await?))
}

async fn prune(State(s): State<Shared>, Json(body): Json<DryRun>) -> ApiResult<rook_store::PruneReport> {
    let rook = s.rook.clone().read_owned().await;
    Ok(Json(blocking(move || rook.prune(body.dry_run)).await?))
}

/// Both of these take a body they do not read. That is the point: an
/// extractor that requires `application/json` is what makes the request
/// preflighted, and a preflight this daemon answers no CORS header to is what
/// stops a page the user has open from POSTing to a daemon on loopback. Every
/// other write here is protected by the body it genuinely needs; these two
/// needed nothing and so were reachable.
async fn verify(State(s): State<Shared>, Json(_): Json<serde_json::Value>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.clone().read_owned().await;
    let bad = blocking(move || rook.verify()).await?;
    let failed: Vec<_> =
        bad.into_iter().map(|(id, why)| serde_json::json!({ "object": id.to_hex(), "why": why })).collect();
    Ok(Json(serde_json::json!({ "failed": failed })))
}

async fn train(State(s): State<Shared>, Json(_): Json<serde_json::Value>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.clone().read_owned().await;
    let trained = blocking(move || rook.train_dictionaries()).await?;
    Ok(Json(serde_json::json!({ "trained": trained })))
}

#[derive(Deserialize)]
struct At {
    at: u64,
}

async fn fork(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(body): Json<At>,
) -> ApiResult<serde_json::Value> {
    let rook = s.rook.read().await;
    let forked = rook.fork_session(session_id(&id)?, body.at)?;
    Ok(Json(serde_json::json!({
        "id": rook_store::format_session_id(forked.id),
        "event_count": forked.event_count,
    })))
}

async fn delete_session(State(s): State<Shared>, Path(id): Path<String>) -> ApiResult<serde_json::Value> {
    let rook = s.rook.read().await;
    Ok(Json(serde_json::json!({ "events": rook.delete_session_notifying(session_id(&id)?).await? })))
}

/// A store pass on a blocking thread, with the panic reported as one.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> rook_core::Result<T> + Send + 'static,
) -> std::result::Result<T, Fail> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Fail(StatusCode::INTERNAL_SERVER_ERROR, ApiError::new("panic", e.to_string())))?
        .map_err(Fail::from)
}

async fn preset_request(
    State(s): State<Shared>,
    Json(request): Json<rook_core::presets::Request>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(s.rook.read().await.preset_request(request)?))
}

async fn skill_resources(
    State(s): State<Shared>,
    Path(name): Path<String>,
    Query(q): Query<WorkspaceQuery>,
) -> ApiResult<rook_core::skill_resources::Catalog> {
    let permit = SKILL_RESOURCE_OPS.clone().try_acquire_owned().map_err(|_| {
        Fail(
            StatusCode::TOO_MANY_REQUESTS,
            ApiError::new("busy", "Skill resource reads are busy; retry after a read finishes."),
        )
    })?;
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read_owned().await;
    let catalog = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        rook.skill_resources(&name)
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    Ok(Json(catalog))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillResource {
    path: String,
    #[serde(default)]
    offset: usize,
    identity: Option<String>,
}
async fn skill_resource(
    State(s): State<Shared>,
    Path(name): Path<String>,
    Query(q): Query<WorkspaceQuery>,
    Json(body): Json<SkillResource>,
) -> ApiResult<rook_core::skill_resources::Page> {
    let permit = SKILL_RESOURCE_OPS.clone().try_acquire_owned().map_err(|_| {
        Fail(
            StatusCode::TOO_MANY_REQUESTS,
            ApiError::new("busy", "Skill resource reads are busy; retry after a read finishes."),
        )
    })?;
    let engine = s.engine_for(q.workspace.as_deref()).await.map_err(CoreError::Other)?;
    let rook = engine.read_owned().await;
    let page = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let catalog = rook.skill_resources(&name)?;
        rook.read_skill_resource(
            &name,
            body.identity.as_deref().unwrap_or(&catalog.identity),
            &body.path,
            body.offset,
            8000,
        )
    })
    .await
    .map_err(|error| CoreError::Other(error.to_string()))??;
    Ok(Json(page))
}

async fn mcp_app_request(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Json(request): Json<rook_core::mcp_apps::Request>,
) -> ApiResult<serde_json::Value> {
    let owner = session_id(&id)?;
    let (manager, workspace) = mcp_session(&s, &McpQuery { session: Some(id), workspace: None }).await?;
    let engine = s.engine_for(Some(&workspace)).await.map_err(CoreError::Other)?;
    let rook = engine.read_owned().await;
    let policy = s
        .live
        .read()
        .await
        .get(&owner)
        .map(|live| live.app_policy())
        .unwrap_or_else(|| rook_core::agent::policy_for(&rook.config));
    let vault = rook_core::Vault::load().unwrap_or_else(|_| rook_core::Vault::empty());
    Ok(Json(rook.mcp_app_request(owner, &manager, &policy, &vault, request).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    struct Fixture {
        _home: tempfile::TempDir,
        _workspace: tempfile::TempDir,
        router: Router,
        state: Shared,
        session: u128,
    }

    fn fixture() -> Fixture {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mine = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        let store = rook_store::Store::open(crate::shared_home().join(format!("store-{mine}"))).unwrap();
        let env = rook_skills::Environment::bare("linux", "x86_64", "0.1.0");
        let (skills, _) = rook_skills::SkillIndex::discover(&[]);
        let rook = rook_core::Rook::from_parts(
            store,
            rook_core::Config::default(),
            env,
            skills,
            workspace.path().to_path_buf(),
        );
        let session = rook.start_session("api test").unwrap();
        rook.log(session, rook_store::EventKind::UserMessage, "prompt", "find the leak").unwrap();

        let about = crate::About {
            store_root: rook.store.root().display().to_string(),
            workspace: rook.workspace.display().to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
        };
        let state = Arc::new(AppState {
            #[cfg(any(windows, target_os = "linux"))]
            phone_approvals: false,
            drain: Default::default(),
            restart_cli: std::path::PathBuf::from("missing-rook-restart-controller"),
            work: Default::default(),
            oauth: Default::default(),
            rook: Arc::new(tokio::sync::RwLock::new(rook)),
            elsewhere: tokio::sync::RwLock::new(std::collections::HashMap::new()),
            equipment: tokio::sync::RwLock::new(std::collections::HashMap::new()),
            max_projects: 3,
            started: std::time::Instant::now(),
            about,
            config_read: std::sync::Mutex::new(None),
            config_path: home.path().join("config.toml"),
            started_at: std::time::SystemTime::now(),
            turns: std::sync::atomic::AtomicU32::new(0),
            oldest_turn: std::sync::Mutex::new(None),
            live: Default::default(),
            live_changes: tokio::sync::watch::channel(0).0,
            stopping: tokio::sync::Notify::new(),
        });
        Fixture { _home: home, _workspace: workspace, router: router(state.clone()), state, session }
    }

    #[tokio::test]
    async fn auto_sleep_uses_dedicated_model_only_when_due() {
        let f = fixture();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, mut requests) = tokio::sync::mpsc::channel(4);
        let upstream = tokio::spawn(async move {
            let app = Router::new().route("/v1/chat/completions", axum::routing::post(move |Json(request): Json<serde_json::Value>| {
                let sent = sent.clone();
                async move {
                    sent.send(request).await.unwrap();
                    let answer = serde_json::json!([{"index":0,"decision":"delete","reason":"old milestone"}]).to_string();
                    let msg = serde_json::json!({"role":"assistant","content":answer});
                    let frame = serde_json::json!({"model":"night","choices":[{"index":0,"delta":msg,"message":msg,"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":4}});
                    Json(frame)
                }
            }));
            axum::serve(listener, app).await.unwrap();
        });
        let save = |mode: &str| {
            std::fs::write(
                &f.state.config_path,
                format!(
                    r#"
[memory]
sleep_mode="{mode}"
sleep_model="reviewer"
[models.reviewer]
api="openai"
model="night"
url="http://{address}/v1"
context_window=128000
"#
                ),
            )
            .unwrap()
        };
        let mut fact = rook_core::Fact::new("past deadline", rook_core::Scope::Global);
        fact.created_at = 1;
        f.state.rook.read().await.remember(fact, None).unwrap();
        save("never");
        crate::auto_sleep::tick(&f.state).await.unwrap();
        let active = f.state.turn_started();
        save("idle");
        crate::auto_sleep::tick(&f.state).await.unwrap();
        assert!(requests.try_recv().is_err());
        save("always");
        crate::auto_sleep::tick(&f.state).await.unwrap();
        assert_eq!(requests.try_recv().unwrap()["model"], "night");
        drop(active);
        save("idle");
        crate::auto_sleep::tick(&f.state).await.unwrap();
        assert!(requests.try_recv().is_err());
        let view = f.state.rook.read().await.sleep_view(true, None).unwrap();
        assert_eq!(view["rows"][0]["proposal"]["decision"], "delete");
        let mut next = rook_core::Fact::new("second past deadline", rook_core::Scope::Global);
        next.created_at = 2;
        f.state.rook.read().await.remember(next, None).unwrap();
        crate::auto_sleep::tick(&f.state).await.unwrap();
        assert_eq!(requests.try_recv().unwrap()["model"], "night");
        upstream.abort();
    }

    #[derive(Clone, Copy)]
    enum SideCompletion {
        FinishReason,
        DoneMarker,
        Eof,
    }

    async fn side_question_upstream(
        f: &Fixture,
        hold: bool,
        terminal: SideCompletion,
    ) -> (tokio::task::JoinHandle<()>, tokio::sync::mpsc::Receiver<serde_json::Value>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, requests) = tokio::sync::mpsc::channel(4);
        let upstream = tokio::spawn(async move {
            let app = Router::new().route("/v1/chat/completions", axum::routing::post(move |Json(request): Json<serde_json::Value>| {
                let sent = sent.clone();
                async move {
                    sent.send(request).await.unwrap();
                    if hold { std::future::pending::<()>().await; }
                    let finish_reason = matches!(terminal, SideCompletion::FinishReason).then_some("stop");
                    let frame = serde_json::json!({"model":"owned-aside","choices":[{"index":0,"delta":{"role":"assistant","content":"SIDE_API_ANSWER"},"finish_reason":finish_reason}],"usage":{"prompt_tokens":5,"completion_tokens":4}});
                    // Either finish_reason or [DONE] confirms this dialect.
                    // EOF has neither marker and remains genuinely incomplete.
                    let ending = if matches!(terminal, SideCompletion::DoneMarker) { "data: [DONE]\n\n" } else { "" };
                    ([(axum::http::header::CONTENT_TYPE,"text/event-stream")],format!("data: {frame}\n\n{ending}"))
                }
            }));
            axum::serve(listener, app).await.unwrap();
        });
        let mut rook = f.state.rook.write().await;
        rook.config.agent.model = "owned-aside".into();
        rook.config.models.insert(
            "owned-aside".into(),
            rook_core::config::ModelSource {
                api: "openai".into(),
                model: "owned-aside".into(),
                key: "owned-side-api-key-73489162".into(),
                url: format!("http://{address}/v1"),
                context_window: Some(32768),
                parallel: Some(4),
                proxy: "direct".into(),
                ..Default::default()
            },
        );
        rook.store.update_session(f.session, |meta| meta.model = "owned-aside".into()).unwrap();
        (upstream, requests)
    }

    #[tokio::test]
    async fn side_question_api_answers_without_admitting_or_finishing_a_foreground_prompt() {
        for terminal in [SideCompletion::FinishReason, SideCompletion::DoneMarker] {
            let f = fixture();
            let (upstream, mut requests) = side_question_upstream(&f, false, terminal).await;
            let turn = f.state.turn_started();
            let path = format!("/api/sessions/{}/aside", rook_store::format_session_id(f.session));
            let (status, reply) = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                post(&f, &path, serde_json::json!({"question":"Which owned-side-api-key-73489162 port?"})),
            )
            .await
            .unwrap();
            assert_eq!(status, StatusCode::OK, "{reply}");
            assert_eq!(reply["status"], "complete", "{reply}");
            assert_eq!(reply["answer"], "SIDE_API_ANSWER");
            assert_eq!(reply["question"], "Which ${secret} port?");
            assert!(!reply.to_string().contains("owned-side-api-key-73489162"));
            let request = requests.recv().await.unwrap();
            assert!(!request.to_string().contains("owned-side-api-key-73489162"));
            assert!(request.get("tools").is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)));
            assert_eq!(f.state.turns.load(std::sync::atomic::Ordering::SeqCst), 1);
            let rook = f.state.rook.read().await;
            let history = rook.transcript(f.session, 0, 100, 65536).unwrap();
            assert_eq!(history.iter().filter(|e| e.kind == "user").count(), 1);
            assert_eq!(history.iter().find(|e| e.kind == "user").unwrap().body, "find the leak");
            assert!(!history.iter().any(|e| e.kind == "assistant"));
            assert_eq!(history.iter().filter(|e| e.label == "btw").count(), 1);
            drop(rook);
            drop(turn);
            upstream.abort();
            assert!(upstream.await.unwrap_err().is_cancelled());
        }
    }

    #[tokio::test]
    async fn side_question_response_body_cancellation_drops_the_owned_model_future() {
        let f = fixture();
        let (upstream, mut requests) = side_question_upstream(&f, true, SideCompletion::FinishReason).await;
        let turn = f.state.turn_started();
        let path = format!("/api/sessions/{}/aside", rook_store::format_session_id(f.session));
        let response = f
            .router
            .clone()
            .oneshot(
                Request::post(path)
                    .header("host", "localhost")
                    .header("Content-Type", "application/json")
                    .header("X-Rook-Api", rook_proto::API_VERSION.to_string())
                    .body(Body::from(r#"{"question":"hold this side request"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = tokio::spawn(async move { axum::body::to_bytes(response.into_body(), 256 * 1024).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv()).await.unwrap().unwrap();
        body.abort();
        assert!(body.await.unwrap_err().is_cancelled());
        // The auxiliary future holds this read lock during its model call.
        // A detached call would retain it after the response body was dropped.
        let rook =
            tokio::time::timeout(std::time::Duration::from_secs(1), f.state.rook.write()).await.unwrap();
        let history = rook.transcript(f.session, 0, 100, 65536).unwrap();
        assert!(!history.iter().any(|e| e.label == "btw"));
        assert_eq!(history.iter().filter(|e| e.kind == "user").count(), 1);
        assert_eq!(f.state.turns.load(std::sync::atomic::Ordering::SeqCst), 1);
        drop(rook);
        drop(turn);
        upstream.abort();
        assert!(upstream.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn side_question_api_rejects_an_unconfirmed_native_stream_and_retains_partial_usage() {
        let f = fixture();
        let (upstream, mut requests) = side_question_upstream(&f, false, SideCompletion::Eof).await;
        let turn = f.state.turn_started();
        let path = format!("/api/sessions/{}/aside", rook_store::format_session_id(f.session));
        let (status, reply) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            post(&f, &path, serde_json::json!({"question":"Which port?"})),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["status"], "failed", "{reply}");
        assert!(reply["error"].as_str().unwrap().contains("completion"));
        assert!(reply.get("answer").is_none());
        requests.recv().await.unwrap();
        let rook = f.state.rook.read().await;
        let history = rook.transcript(f.session, 0, 100, 65536).unwrap();
        assert!(!history.iter().any(|e| e.label == "btw" || e.kind == "assistant"));
        assert!(history.iter().any(|e| e.label == "btw incomplete" && e.body.contains("SIDE_API_ANSWER")));
        let receipt: serde_json::Value =
            serde_json::from_str(&history.iter().find(|e| e.label == "rook:model-aux:v1").unwrap().body)
                .unwrap();
        assert_eq!(receipt["receipt"]["complete"], false);
        let meta = rook.store.get_session(f.session).unwrap().unwrap();
        assert_eq!((meta.tokens_in, meta.tokens_out), (5, 4));
        assert_eq!(f.state.turns.load(std::sync::atomic::Ordering::SeqCst), 1);
        drop(rook);
        drop(turn);
        upstream.abort();
        assert!(upstream.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn background_overview_reads_saved_family_without_starting_equipment_or_replaying_payloads() {
        let f = fixture();
        let child = f.state.rook.read().await.fork_for_subtask(f.session, "child").unwrap();
        let tracker = rook_core::activity::Tracker::new(child, 30);
        rook_core::activity::begin(&f.state.rook.read().await.store, child, &tracker.snapshot(true)).unwrap();
        let id = rook_store::format_session_id(child);
        let (status, body) = get(&f, &format!("/api/sessions/{id}/background")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["tree"]["selected"]["id"], id);
        assert_eq!(body["tree"]["ancestors"][0]["id"], rook_store::format_session_id(f.session));
        let selected = body["entries"].as_array().unwrap().iter().find(|e| e["session"] == id).unwrap();
        assert_eq!(selected["owner_live"], false);
        assert_eq!(selected["activity"]["owner_live"], false);
        assert_eq!(body["jobs_observed"], false);
        assert!(f.state.equipment.read().await.is_empty(), "polling never creates an equipment slot");
        assert!(
            !body.to_string().contains("find the leak"),
            "conversation bodies stay out of the metadata view"
        );
    }

    #[tokio::test]
    async fn drain_fences_new_mutations_keeps_readers_and_exact_cancel_and_never_stops_busy_turns() {
        let f = fixture();
        let turn = f.state.turn_started();
        let request =
            serde_json::json!({"action":"start","id":"drain-first","timeout_secs":300,"restart":false});
        let (status, view) = post(&f, "/api/daemon/drain", request.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(view["phase"], "draining");
        assert_eq!(view["counts"]["turns"], 1);
        assert_eq!(post(&f, "/api/daemon/drain", request).await.0, StatusCode::OK);
        let path = format!("/api/sessions/{}/model-selection", rook_store::format_session_id(f.session));
        assert_eq!(
            post(&f, &path, serde_json::json!({"id":"pick","model":"anything","expected_revision":0}))
                .await
                .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(get(&f, "/api/health").await.0, StatusCode::OK);
        let private =
            format!("/api/sessions/{}/private-input/not-a-prompt", rook_store::format_session_id(f.session));
        assert_ne!(
            post(&f, &private, serde_json::json!({"action":"decline"})).await.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "private answers must reach their normal owner validation"
        );
        assert_eq!(
            post(&f, "/api/daemon/drain", serde_json::json!({"action":"cancel","id":"wrong"})).await.0,
            StatusCode::CONFLICT
        );
        drop(turn);
        assert_eq!(get(&f, "/api/daemon/drain").await.1["phase"], "ready");
        assert_eq!(
            post(&f, "/api/daemon/drain", serde_json::json!({"action":"cancel","id":"drain-first"})).await.1
                ["phase"],
            "cancelled"
        );
        assert!(!f.state.drain.active());
    }

    #[tokio::test]
    async fn last_answer_endpoint_never_selects_reasoning_or_the_internal_summary_implicitly() {
        let f = fixture();
        {
            let rook = f.state.rook.read().await;
            rook.log(f.session, rook_store::EventKind::AssistantMessage, "", "saved public answer").unwrap();
            rook.log(f.session, rook_store::EventKind::Reasoning, "", "private reasoning").unwrap();
            rook.log(
                f.session,
                rook_store::EventKind::Compaction,
                "",
                r#"{"summary":"internal working summary","through_seq":0}"#,
            )
            .unwrap();
        }
        let path = format!("/api/sessions/{}/last-answer", rook_store::format_session_id(f.session));
        assert_eq!(get(&f, &path).await.1["text"], "saved public answer");
        assert_eq!(get(&f, &format!("{path}?summary=true")).await.1["text"], "internal working summary");
    }

    #[tokio::test]
    async fn session_listing_can_group_nested_children_without_changing_the_legacy_listing() {
        let f = fixture();
        {
            let rook = f.state.rook.read().await;
            rook.store.update_session(f.session, |meta| meta.updated_at = 1).unwrap();
            for (id, parent, updated) in [(2, Some(f.session), 70), (3, Some(2), 100), (4, None, 90)] {
                let mut meta = rook_store::SessionMeta::new(id, "nested session", "workspace", updated);
                meta.parent = parent;
                rook.store.create_session(&meta).unwrap();
            }
        }
        let (status, flat) = get(&f, "/api/sessions").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(flat["items"][0]["id"], rook_store::format_session_id(3));
        assert!(flat["items"].as_array().unwrap().iter().all(|s| s.get("tree").is_none()));
        let (status, tree) = get(&f, "/api/sessions?tree=true").await;
        assert_eq!(status, StatusCode::OK);
        let rows = tree["items"].as_array().unwrap();
        assert_eq!(
            rows.iter().map(|s| s["id"].as_str().unwrap()).collect::<Vec<_>>(),
            [f.session, 2, 3, 4].map(rook_store::format_session_id)
        );
        assert_eq!(rows[0]["tree"]["depth"], 0);
        assert_eq!(rows[1]["tree"]["prefix"], "└─ ");
        assert_eq!(rows[2]["tree"]["prefix"], "   └─ ");
        assert_eq!(rows[2]["parent"], rook_store::format_session_id(2));
        assert!(rows[2]["tree"].get("index").is_none());
        for row in rows {
            let _: rook_core::SessionSummary = serde_json::from_value(row.clone()).unwrap();
        }
    }

    #[tokio::test]
    async fn image_admission_stays_bounded_when_an_http_reader_disconnects_during_a_blocking_read() {
        let f = fixture();
        let hold = f.state.rook.write().await;
        let path = format!("/api/sessions/{}/history/0/images/0", rook_store::format_session_id(f.session));
        let request = || {
            axum::http::Request::builder()
                .uri(&path)
                .header("host", "localhost")
                .body(axum::body::Body::empty())
                .unwrap()
        };
        let first = tokio::spawn(f.router.clone().oneshot(request()));
        let second = tokio::spawn(f.router.clone().oneshot(request()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while IMAGE_READS.available_permits() != 0 {
            assert!(std::time::Instant::now() < deadline, "both reads must reach the admission bound");
            tokio::task::yield_now().await;
        }
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert_eq!(IMAGE_READS.available_permits(), 0, "the abandoned blocking worker still owns its slot");
        let refused =
            tokio::time::timeout(std::time::Duration::from_secs(30), f.router.clone().oneshot(request()))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            refused.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "admission must not wait for the store lock"
        );
        drop(hold);
        assert_eq!(second.await.unwrap().unwrap().status(), StatusCode::NOT_FOUND);
        while IMAGE_READS.available_permits() != 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "slots must return when the workers actually finish"
            );
            tokio::task::yield_now().await;
        }
    }

    /// The daemon read its configuration once at start, so changing
    /// `[agent] model` — the setting people change most — took a restart, and
    /// the restart was something a person had to be told to do rather than
    /// something that happened.
    #[tokio::test]
    async fn task_edits_require_live_operator_opt_in_even_after_revocation() {
        let f = fixture();
        let path = format!("/api/sessions/{}/tasks", rook_store::format_session_id(f.session));
        let edit = serde_json::json!({"turn":"old","revision":1,"marks":[{"index":1,"done":true}]});
        for (setting, status) in [
            ("false", StatusCode::FORBIDDEN),
            ("true", StatusCode::CONFLICT),
            ("false", StatusCode::FORBIDDEN),
            ("bad", StatusCode::FORBIDDEN),
        ] {
            std::fs::write(
                &f.state.config_path,
                format!("[agent]\nturn_checklist=true\nallow_task_edits={setting}\n"),
            )
            .unwrap();
            assert_eq!(post(&f, &path, edit.clone()).await.0, status);
        }
    }

    #[tokio::test]
    async fn task_progress_is_empty_before_admission_and_excludes_prompt_text() {
        let f = fixture();
        let path = format!("/api/sessions/{}/tasks", rook_store::format_session_id(f.session));
        let (status, result) = get(&f, &path).await;
        assert_eq!(status, StatusCode::OK);
        assert!(result.is_null());
        let (status, _) = get(&f, "/api/sessions/invalid/tasks").await;
        assert!(status.is_client_error());
    }

    #[tokio::test]
    async fn offline_picker_returns_configured_prices_without_secrets_or_synthetic_models() {
        let f = fixture();
        let text = "[models.desk]\napi='openai'\nurl='http://127.0.0.1:8123/v1'\nkey='secret:missing'\nmodel='vendor/new'\ninput_usd_per_million=0.25\n";
        std::fs::write(&f.state.config_path, text).unwrap();
        let (status, result) = get(&f, "/api/models/offline").await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let desk = &result["items"][0];
        assert_eq!(desk["name"], "desk");
        assert_eq!(desk["offline"], true);
        assert_eq!(desk["input_usd_per_million"], 0.25);
        assert_eq!(desk["serving"], serde_json::json!([]));
        assert!(desk["refused"].is_null());
        assert!(!result.to_string().contains("missing"));
        assert!(!result.to_string().contains("8123"));
    }

    #[tokio::test]
    async fn picker_can_select_a_new_alias_before_the_next_turn_starts() {
        let f = fixture();
        let path = format!("/api/sessions/{}/model-selection", rook_store::format_session_id(f.session));
        let text = "[endpoints.lab]\napi='openai'\nurl='http://127.0.0.1:8080/v1'\n[models.added]\nendpoint='lab'\nmodel='vendor/new'\n";
        std::fs::write(&f.state.config_path, text).unwrap();
        let (status, result) =
            post(&f, &path, serde_json::json!({"id":"picker","model":"added","expected_revision":0})).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["revision"], 1);
        assert_eq!(get(&f, &path).await.1["selected"], "added");
        assert_eq!(f.state.rook.read().await.config.models["added"].model, "vendor/new");
    }

    #[tokio::test]
    async fn a_changed_configuration_is_read_before_the_next_turn() {
        let f = fixture();
        let was = f.state.rook.read().await.config.agent.model.clone();
        assert_ne!(was, "lmstudio/somebody-else", "the precondition: it is not that yet");

        // Written as a person writes it, which is also what the daemon reads:
        // a partial file, with the defaults behind it. Named from the state
        // rather than from `paths`, because every fixture in this file points
        // `ROOK_HOME` at its own directory and the next one to start would
        // otherwise decide which file this test wrote.
        std::fs::write(&f.state.config_path, "[agent]\nmodel = \"lmstudio/somebody-else\"\n").unwrap();

        let said = f.state.config_if_changed().await;

        assert!(said.is_some_and(|s| s.contains("somebody-else")), "it says what changed");
        assert_eq!(
            f.state.rook.read().await.config.agent.model,
            "lmstudio/somebody-else",
            "and the next turn is asked of the model that is configured now"
        );
        assert!(f.state.config_if_changed().await.is_none(), "and an unchanged file costs nothing");
    }

    /// Stopping the daemon meant finding a process id, and stopping one that
    /// was in the middle of a turn meant finding out afterwards.
    #[tokio::test]
    async fn a_stop_names_the_turns_it_would_interrupt_rather_than_dropping_them() {
        let f = fixture();
        let turn = f.state.turn_started();

        let (status, body) = post(&f, "/api/shutdown", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "a running turn is not dropped for the asking: {body}");
        assert_eq!(body["kind"], "busy");
        assert!(body["error"].as_str().is_some_and(|e| e.contains('1')), "it says how many: {body}");

        let (status, body) = post(&f, "/api/shutdown", serde_json::json!({ "force": true })).await;
        assert_eq!(status, StatusCode::OK, "asked again, it goes: {body}");
        assert_eq!(body["turns_interrupted"], 1, "and says what it ended: {body}");

        drop(turn);
        let (status, body) = post(&f, "/api/shutdown", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "with nothing running there is nothing to weigh: {body}");
        assert_eq!(body["turns_interrupted"], 0);
    }

    /// A turn outlives the window that asked for it, so the registry that holds
    /// them accumulates — and a daemon that runs for a week would hold the tail
    /// of every turn it ever ran. Finished ones go, oldest first; a running one
    /// never does, whatever the pressure.
    #[tokio::test]
    async fn the_registry_forgets_finished_turns_and_never_a_running_one() {
        let f = fixture();
        let (said, _) = tokio::sync::broadcast::channel(4);
        let (to_turn, _held) = tokio::sync::mpsc::unbounded_channel();
        let running = |finished: bool| {
            let (approver, relay) =
                crate::chat::approver(to_turn.clone(), std::time::Duration::from_secs(1), Default::default());
            let (asker, ask_relay) =
                crate::chat::asker(to_turn.clone(), std::time::Duration::from_secs(1), Default::default());
            std::sync::Arc::new(crate::chat::Live::for_test(
                match finished {
                    true => tokio::spawn(std::future::ready(())),
                    false => tokio::spawn(std::future::pending()),
                },
                vec![relay.abort_handle(), ask_relay.abort_handle()],
                said.clone(),
                approver,
                asker,
            ))
        };

        let kept_alive = 1u128;
        f.state.remember(kept_alive, running(false)).await;
        // Finished turns, more of them than the registry keeps.
        for id in 2..40u128 {
            f.state.remember(id, running(true)).await;
        }
        // A task spawned and not yet polled is not finished, and eviction is
        // about the ones that are — so the scheduler gets its turn first.
        for _ in 0..10_000 {
            if f.state.live.read().await.values().filter(|l| !l.running()).count() >= 30 {
                break;
            }
            tokio::task::yield_now().await;
        }
        // One more, to evict now that the finished ones have finished.
        f.state.remember(99, running(true)).await;

        let live = f.state.live.read().await;
        assert!(live.len() <= 16, "bounded, and the bound was reached: {}", live.len());
        assert!(live.contains_key(&kept_alive), "a running turn is never forgotten");
    }

    /// A count says something is happening and cannot say whether it still is.
    ///
    /// Both are read off the same line: on a local model a large context is
    /// minutes of prompt processing before a byte comes back, so a turn that
    /// has been going twenty minutes is ordinary — and is also exactly what a
    /// wedged one looks like. How long it has been going is the number that
    /// separates them, and health gave no answer at all.
    #[tokio::test]
    async fn health_says_how_long_it_has_been_busy_and_not_only_that_it_is() {
        let f = fixture();
        let (_, idle) = get(&f, "/api/health").await;
        assert_eq!(idle["turns_running"], 0);
        assert!(idle["busy_for_secs"].is_null(), "nothing running is not zero seconds: {idle}");

        let first = f.state.turn_started();
        let (_, busy) = get(&f, "/api/health").await;
        assert_eq!(busy["turns_running"], 1);
        assert!(busy["busy_for_secs"].as_u64().is_some(), "and now there is a number: {busy}");

        // A second turn beside the first does not make the first any younger,
        // and the one worth reporting is the one that has been waiting longest.
        let second = f.state.turn_started();
        drop(second);
        let (_, still) = get(&f, "/api/health").await;
        assert_eq!(still["turns_running"], 1, "the first is still going");
        assert!(still["busy_for_secs"].as_u64().is_some(), "and still timed from when it began");

        drop(first);
        let (_, quiet) = get(&f, "/api/health").await;
        assert_eq!(quiet["turns_running"], 0);
        assert!(quiet["busy_for_secs"].is_null(), "and the clock stops with the last of them: {quiet}");
    }

    /// An upgrade leaves the running daemon on the old code: the store, the
    /// API and the web UI all keep working, at the previous version, and the
    /// only symptom is a fix that did not take.
    #[test]
    fn a_daemon_whose_binary_has_been_replaced_says_so() {
        assert!(
            crate::replaced_since(std::time::SystemTime::UNIX_EPOCH),
            "this binary was written after 1970, so a process started then is running an old one"
        );
        assert!(
            !crate::replaced_since(std::time::SystemTime::now()),
            "and nothing has been written since this instant"
        );
    }

    /// The CLI and the TUI have had `/jobs` since they had jobs. A browser
    /// could start a dev server through the agent and then have no way to see
    /// it, let alone stop it.
    #[tokio::test]
    async fn a_browser_can_see_and_stop_what_the_agent_left_running() {
        let f = fixture();
        let (status, body) = get(&f, "/api/jobs").await;
        assert_eq!(
            status,
            StatusCode::OK,
            "a project that has run no turn has no jobs, which is not an error"
        );
        assert_eq!(body["items"].as_array().unwrap().len(), 0);

        let equipment = f.state.equipment_for(&f.state.rook).await;
        let workspace = {
            let rook = f.state.rook.read().await;
            equipment.get_or_init(|| crate::chat::Shared::for_project(&rook)).await;
            rook.workspace.clone()
        };
        let jobs = equipment.get().unwrap().jobs.clone();
        let id = jobs.start("echo dev-server-up; sleep 30", &workspace, None).unwrap();

        let (status, body) = get(&f, "/api/jobs").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"][0]["id"], id);
        assert_eq!(body["items"][0]["exit_code"], serde_json::Value::Null, "it is still running");
        assert!(body["items"][0].get("output").is_none(), "the list does not carry what four jobs printed");

        let (status, body) = post(&f, &format!("/api/jobs/{id}/stop"), serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let (status, body) = get(&f, "/api/jobs/nosuch").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body["error"].as_str().unwrap().contains("nosuch"), "{body}");
    }

    /// The language-server pool, the MCP session and the commands left running
    /// were built per websocket, so reloading the page re-indexed every server,
    /// respawned every MCP server, and killed every background command the
    /// agent had started.
    #[tokio::test]
    async fn reconnecting_to_a_project_does_not_rebuild_what_it_is_running() {
        let f = fixture();
        let first = f.state.equipment_for(&f.state.rook).await;
        let again = f.state.equipment_for(&f.state.rook).await;
        assert!(Arc::ptr_eq(&first, &again), "a second connection to one project must reuse them");

        let elsewhere = tempfile::tempdir().unwrap();
        let other = f.state.engine_for(Some(elsewhere.path())).await.unwrap();
        let theirs = f.state.equipment_for(&other).await;
        assert!(!Arc::ptr_eq(&first, &theirs), "another project has its own servers and its own jobs");
    }

    async fn post(f: &Fixture, path: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let response = f
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .header("host", "localhost")
                    .method("POST")
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[tokio::test]
    async fn conversation_recall_api_finds_saved_work_and_reads_its_event() {
        let f = fixture();
        let event = f
            .state
            .rook
            .read()
            .await
            .log(f.session, rook_store::EventKind::UserMessage, "", "LPIC translation task")
            .unwrap();
        let (status, response) = post(&f, "/api/history/recall", serde_json::json!({"query":"LPIC"})).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let session = rook_store::format_session_id(f.session);
        assert!(
            response["hits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hit| hit["session"] == session && hit["seq"] == event)
        );
        let (status, read) =
            post(&f, "/api/history/recall", serde_json::json!({"session":session,"around":event})).await;
        assert_eq!(status, StatusCode::OK, "{read}");
        assert!(
            read["page"]["items"].as_array().unwrap().iter().any(|entry| entry["body"]
                .as_str()
                .is_some_and(|body| body.contains("LPIC translation task")))
        );
        let (status, _) = post(&f, "/api/history/recall", serde_json::json!({"query":""})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn private_http_input_binds_delegated_owner_and_rejects_replay_without_echoing_values() {
        use rook_proto::{SecretPrompt, SecretStatus};
        use rook_tools::{ask::Asker, private_input::SecretSink};
        struct Sink(std::sync::atomic::AtomicUsize);
        impl SecretSink for Sink {
            fn save(&self, value: &str) -> SecretStatus {
                assert_eq!(value, "PRIVATE_HTTP_41");
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                SecretStatus::Saved
            }
            fn close(&self) {}
        }
        let f = fixture();
        let (outbound, mut events) = tokio::sync::mpsc::unbounded_channel();
        let (approver, approval_relay) =
            crate::chat::approver(outbound.clone(), std::time::Duration::from_secs(60), Default::default());
        let (asker, relay) =
            crate::chat::asker(outbound, std::time::Duration::from_secs(60), Default::default());
        let (said, _) = tokio::sync::broadcast::channel(16);
        let live = Arc::new(crate::chat::Live::for_test(
            tokio::spawn(std::future::pending()),
            vec![approval_relay.abort_handle(), relay.abort_handle()],
            said,
            approver,
            asker.clone(),
        ));
        f.state.remember(f.session, live).await;
        let child = rook_store::format_session_id(rook_store::new_session_id());
        let sink = Arc::new(Sink(Default::default()));
        let asking = tokio::spawn({
            let asker = asker.clone();
            let sink = sink.clone();
            let child = child.clone();
            async move {
                asker
                    .request_secret(
                        SecretPrompt {
                            id: String::new(),
                            session: child,
                            name: "deploy".into(),
                            reason: "Requested check".into(),
                        },
                        sink,
                    )
                    .await
            }
        });
        let Some(rook_proto::ChatEvent::SecretRequest { prompt }) = events.recv().await else {
            panic!("missing private request");
        };
        let path = format!("/api/sessions/{child}/private-input/{}", prompt.id);
        let wrong =
            format!("/api/sessions/{}/private-input/{}", rook_store::format_session_id(f.session), prompt.id);
        let payload = serde_json::json!({"status":"saved","value":"PRIVATE_HTTP_41"});
        assert_eq!(post(&f, &wrong, payload.clone()).await.0, StatusCode::CONFLICT);
        let (status, body) = post(&f, &path, serde_json::json!({"status":"PRIVATE_HTTP_41"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!body.to_string().contains("PRIVATE_HTTP_41"));
        let (status, body) = post(&f, &path, payload.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, serde_json::json!({"status":"saved"}));
        assert_eq!(asking.await.unwrap(), SecretStatus::Saved);
        assert_eq!(post(&f, &path, payload).await.0, StatusCode::CONFLICT);
        assert_eq!(sink.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(f.state.rook.read().await.store.get_session(f.session).unwrap().unwrap().next_seq, 1);
        assert_eq!(
            post(&f, &path, serde_json::json!({"status":"saved","value":"x".repeat(8193)})).await.0,
            StatusCode::BAD_REQUEST
        );
        f.state.live.write().await.remove(&f.session);
    }

    #[tokio::test]
    async fn startup_session_metadata_reads_exact_identity_without_mutating_history() {
        let f = fixture();
        let before = f.state.rook.read().await.store.get_session(f.session).unwrap().unwrap();
        let id = rook_store::format_session_id(f.session);
        let (status, body) = get(&f, &format!("/api/sessions/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let meta: rook_store::SessionMeta = serde_json::from_value(body).unwrap();
        assert_eq!(meta.id, f.session);
        assert_eq!(meta.workspace, before.workspace);
        assert_eq!(meta.title, before.title);
        assert_eq!(meta.next_seq, before.next_seq);
        let after = f.state.rook.read().await.store.get_session(f.session).unwrap().unwrap();
        assert_eq!(after.next_seq, before.next_seq);
        assert_eq!(after.updated_at, before.updated_at);
        let missing = rook_store::format_session_id(rook_store::new_session_id());
        assert_eq!(get(&f, &format!("/api/sessions/{missing}")).await.0, StatusCode::NOT_FOUND);
        assert_eq!(get(&f, "/api/sessions/not-an-id").await.0, StatusCode::BAD_REQUEST);
    }

    async fn get(f: &Fixture, path: &str) -> (StatusCode, serde_json::Value) {
        let response = f
            .router
            .clone()
            .oneshot(Request::builder().header("host", "localhost").uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4 << 20).await.unwrap();
        let json = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| serde_json::json!(String::from_utf8_lossy(&bytes)));
        (status, json)
    }

    #[tokio::test]
    async fn instruction_routes_edit_and_withdraw_with_revisions_in_both_queue_scopes() {
        let f = fixture();
        let session = rook_store::format_session_id(f.session);
        let (status, run) = post(&f, "/api/work", serde_json::json!({"goal":"inspect the project"})).await;
        assert_eq!(status, StatusCode::OK, "{run}");
        let work = format!("/api/work/{}", run["id"].as_str().unwrap());
        for (submit, instructions, read, is_work) in [
            (
                format!("/api/sessions/{session}/instructions"),
                format!("/api/sessions/{session}/instructions"),
                format!("/api/sessions/{session}/instructions"),
                false,
            ),
            (format!("{work}/steer"), format!("{work}/instructions"), work, true),
        ] {
            let observed_session = if is_work {
                rook_store::parse_session_id(run["id"].as_str().unwrap()).unwrap()
            } else {
                f.session
            };
            let (said, mut notices) = tokio::sync::broadcast::channel(16);
            let (to_turn, _held) = tokio::sync::mpsc::unbounded_channel();
            let (approver, approval_relay) =
                crate::chat::approver(to_turn.clone(), std::time::Duration::from_secs(1), Default::default());
            let (asker, ask_relay) =
                crate::chat::asker(to_turn, std::time::Duration::from_secs(1), Default::default());
            f.state
                .remember(
                    observed_session,
                    std::sync::Arc::new(crate::chat::Live::for_test(
                        tokio::spawn(std::future::pending()),
                        vec![approval_relay.abort_handle(), ask_relay.abort_handle()],
                        said,
                        approver,
                        asker,
                    )),
                )
                .await;
            let original = serde_json::json!({"id":"one", "text":"original guidance"});
            let (status, receipt) = post(&f, &submit, original.clone()).await;
            assert_eq!(status, StatusCode::OK, "{receipt}");
            assert_eq!(receipt["revision"], 0);
            assert!(notices.try_recv().is_ok(), "legacy submission must notify an attached view");
            for (method, body, expected) in [
                ("PUT", serde_json::json!({"revision":0,"text":"edited guidance"}), StatusCode::OK),
                ("PUT", serde_json::json!({"revision":0,"text":"stale guidance"}), StatusCode::BAD_REQUEST),
                ("DELETE", serde_json::json!({"revision":0}), StatusCode::BAD_REQUEST),
                ("DELETE", serde_json::json!({"revision":1}), StatusCode::OK),
                ("DELETE", serde_json::json!({"revision":1}), StatusCode::OK),
                ("PUT", serde_json::json!({"revision":2,"text":"revive"}), StatusCode::BAD_REQUEST),
            ] {
                let response = f
                    .router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .header("host", "localhost")
                            .method(method)
                            .uri(format!("{instructions}/one"))
                            .header("content-type", "application/json")
                            .body(Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 4 << 20).await.unwrap();
                assert_eq!(status, expected, "{method} {body}: {}", String::from_utf8_lossy(&bytes));
                assert_eq!(
                    notices.try_recv().is_ok(),
                    expected == StatusCode::OK,
                    "only a committed {method} mutation may publish a notice"
                );
            }
            let (status, receipt) = post(&f, &submit, original).await;
            assert_eq!(status, StatusCode::OK, "{receipt}");
            assert_eq!(receipt["revision"], 2);
            assert_eq!(receipt["text"], "edited guidance");
            assert!(receipt["withdrawn_at"].is_number());
            assert!(notices.try_recv().is_ok(), "idempotent legacy submission still has a current receipt");
            let (status, saved) = get(&f, &read).await;
            assert_eq!(status, StatusCode::OK);
            let messages = if is_work { &saved["instructions"] } else { &saved };
            assert_eq!(messages.as_array().unwrap().len(), 1);
            assert_eq!(messages[0], receipt);
        }
    }

    #[tokio::test]
    async fn health_names_the_api_version_a_client_must_match() {
        let f = fixture();
        let (status, body) = get(&f, "/api/health").await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(body["api_version"], rook_proto::API_VERSION);
        assert!(body["store_root"].is_string(), "a client needs to know which store it reached");
    }

    #[tokio::test]
    async fn mcp_status_reuses_turn_equipment_and_does_not_expose_connection_secrets() {
        let f = fixture();
        {
            let mut rook = f.state.rook.write().await;
            rook.config.mcp = serde_json::from_value::<rook_core::Config>(serde_json::json!({"mcp":[{
                "name":"private", "enabled":false, "command":"SECRET_COMMAND",
                "env":{"TOKEN":"SECRET_ENV"}, "headers":{"Authorization":"SECRET_HEADER"}
            }]}))
            .unwrap()
            .mcp;
        }
        let (status, report) = get(&f, "/api/mcp").await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["servers"][0]["state"], "disabled");
        assert!(!report.to_string().contains("SECRET"));
        let first = f.state.equipment_for(&f.state.rook).await;
        let manager = first.get().unwrap().mcp.clone();
        let id = rook_store::format_session_id(f.session);
        let held = f.state.rook.read().await;
        let (status, _) = get(&f, &format!("/api/mcp?session={id}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(Arc::ptr_eq(&manager, &first.get().unwrap().mcp));
        let (status, error) =
            post(&f, &format!("/api/mcp/not-configured/reconnect?session={id}"), serde_json::json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(manager.report().servers[0].state, "disabled");
        drop(held);
    }

    #[tokio::test]
    async fn mcp_session_scope_selects_its_workspace_and_never_falls_back_for_missing_sessions() {
        let f = fixture();
        let another = tempfile::tempdir().unwrap();
        let engine = f.state.engine_for(Some(another.path())).await.unwrap();
        let id = engine.read().await.start_session("other workspace").unwrap();
        let id = rook_store::format_session_id(id);
        let q = McpQuery { session: Some(id.clone()), workspace: None };
        let (manager, workspace) = mcp_session(&f.state, &q).await.unwrap_or_else(|_| panic!("scope failed"));
        assert_eq!(workspace.canonicalize().unwrap(), another.path().canonicalize().unwrap());
        let disabled = serde_json::from_value::<rook_core::Config>(
            serde_json::json!({"mcp":[{"name":"only-in-other","enabled":false}]}),
        )
        .unwrap()
        .mcp
        .remove(0);
        manager.reconnect(&disabled.name, [&disabled], &rook_llm::Proxy::default()).await.unwrap();
        let (status, body) = get(&f, &format!("/api/mcp?session={id}")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["servers"][0]["name"], "only-in-other");
        let (_, own) = get(&f, "/api/mcp").await;
        assert_eq!(own["servers"], serde_json::json!([]));
        let missing = rook_store::format_session_id(rook_store::new_session_id());
        let (status, _) = get(&f, &format!("/api/mcp?session={missing}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = get(&f, &format!("/api/mcp?session={id}&workspace=.")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn diagnostics_are_available_during_a_turn_and_do_not_export_the_conversation() {
        let f = fixture();
        let turn = f.state.turn_started();
        let guard = f.state.rook.read().await;
        let id = rook_store::format_session_id(f.session);
        let (status, body) = get(&f, &format!("/api/sessions/{id}/diagnostics")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["version"], 1);
        assert_eq!(body["session"]["id"], id);
        assert_eq!(body["logs"], serde_json::json!([]));
        assert!(!body.to_string().contains("find the leak"));
        assert!(!body.to_string().contains("api test"));
        assert!(!body.to_string().contains(f._workspace.path().to_str().unwrap()));
        drop(guard);
        drop(turn);
        // Support data should still be obtainable after the project directory moved.
        std::fs::remove_dir_all(f._workspace.path()).unwrap();
        let (status, body) = get(&f, &format!("/api/sessions/{id}/diagnostics")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["notices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap().contains("workspace configuration unavailable"))
        );
    }

    #[tokio::test]
    async fn diagnostics_metadata_limits_preserve_neighbors_and_refuse_oversized_session_routing() {
        let f = fixture();
        let id = rook_store::format_session_id(f.session);
        let label = "private-oversized-label".repeat(1024);
        let (oversized, after, parent) = {
            let rook = f.state.rook.read().await;
            let oversized = rook.log(f.session, rook_store::EventKind::Note, &label, "private body").unwrap();
            let after =
                rook.log(f.session, rook_store::EventKind::AssistantMessage, "", "private after").unwrap();
            let parent = rook.start_session("owned parent").unwrap();
            (oversized, after, parent)
        };
        let path = format!("/api/sessions/{id}/diagnostics?logs=false");
        let (status, body) = get(&f, &path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let events = body["events"].as_array().unwrap();
        assert!(events.iter().any(|e| e["seq"].as_u64() == Some(after)));
        assert!(!events.iter().any(|e| e["seq"].as_u64() == Some(oversized)));
        assert!(
            body["notices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s.as_str().unwrap().contains("event metadata"))
        );
        {
            let rook = f.state.rook.read().await;
            rook.store.update_session(f.session, |meta| meta.title = "private-title".repeat(8192)).unwrap();
        }
        let (status, refusal) = get(&f, &path).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{refusal}");
        assert!(refusal.to_string().contains("metadata"));
        assert!(!refusal.to_string().contains("private-title"));
        {
            let rook = f.state.rook.read().await;
            rook.store
                .update_session(f.session, |meta| {
                    meta.title = "api test".into();
                    meta.parent = Some(parent);
                })
                .unwrap();
            rook.store.update_session(parent, |meta| meta.title = "private-ancestor".repeat(8192)).unwrap();
            assert_eq!(rook.store.events(f.session, oversized, 1).unwrap()[0].record.label, label);
        }
        let (status, body) = get(&f, &path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["session"]["trace"].is_null());
        assert!(
            body["notices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s.as_str().unwrap().contains("correlation is unavailable"))
        );
        assert!(!body.to_string().contains("private"));
    }

    #[tokio::test]
    async fn ordinary_retry_releases_capacity_and_guidance_waits_for_its_readmission() {
        use axum::response::IntoResponse;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;
        let f = fixture();
        f.state.rook.write().await.config.work.max_parallel_runs = 1;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Notify::new());
        let (sent, mut requests) = tokio::sync::mpsc::channel(8);
        let upstream = tokio::spawn({
            let (calls, release) = (calls.clone(), release.clone());
            async move {
                let app = Router::new().route("/v1/chat/completions", axum::routing::post(move |Json(request): Json<serde_json::Value>| {
                    let (calls, release, sent) = (calls.clone(), release.clone(), sent.clone());
                    async move {
                        let text = request.to_string();
                        let retry = text.contains("CAPACITY_RETRY");
                        sent.send(if retry { "retry" } else { "other" }).await.unwrap();
                        if retry && calls.fetch_add(1, Ordering::SeqCst) == 0 {
                            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error":{"message":"owned fixture","type":"invalid_request_error"}}))).into_response();
                        }
                        if retry {
                            assert!(text.contains("GUIDANCE_WHILE_BUSY"), "guidance reaches the same resumed session");
                        } else {
                            assert!(text.contains("CAPACITY_OTHER"), "{text}");
                            release.notified().await;
                        }
                        let call=serde_json::json!({"index":0,"id":"park","type":"function","function":{"name":"block_work","arguments":"{\"reason\":\"owned capacity fixture complete\"}"}});
                        let first=serde_json::json!({"id":"capacity","model":"held-test","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[call]},"finish_reason":null}]});
                        let last=serde_json::json!({"id":"capacity","model":"held-test","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}});
                        ([(axum::http::header::CONTENT_TYPE,"text/event-stream")],format!("data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n")).into_response()
                    }
                }));
                axum::serve(listener, app).await.unwrap();
            }
        });
        let source = format!("capacity-owned-{}", address.port());
        {
            let mut rook = f.state.rook.write().await;
            rook.config.agent.model = source.clone();
            rook.config.agent.plan_first = false;
            rook.config.agent.one_script = false;
            rook.config.agent.install_servers = false;
            rook.config.work.retry_initial_secs = 1800;
            rook.config.work.retry_max_secs = 1800;
            rook.config.models.insert(
                source.clone(),
                rook_core::config::ModelSource {
                    api: "openai".into(),
                    model: "held-test".into(),
                    url: format!("http://{address}/v1"),
                    context_window: Some(32768),
                    parallel: Some(4),
                    proxy: "direct".into(),
                    ..Default::default()
                },
            );
        }
        let supervisor = tokio::spawn(crate::work::supervise(f.state.clone()));
        let (status, retry) = post(&f, "/api/work", serde_json::json!({
            "goal":"CAPACITY_RETRY", "workspace":f._workspace.path(), "autonomous":true,
            "conversation":{"session":rook_store::format_session_id(f.session),"model":source,"effort":"medium","stance":"autonomous","options":{}}
        })).await;
        assert_eq!(status, StatusCode::OK, "{retry}");
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(90), requests.recv()).await.unwrap(),
            Some("retry")
        );
        let id = retry["id"].as_str().unwrap();
        let deadline = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let (_, run) = get(&f, &format!("/api/work/{id}")).await;
                if run["status"] == "retry_wait" {
                    break run["next_attempt_at"].as_u64().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(deadline > rook_core::work::managed::now() + 1700);
        let other_workspace = tempfile::tempdir().unwrap();
        let (status, scheduled) = post(
            &f,
            "/api/tasks",
            serde_json::json!({"id":rook_store::format_session_id(rook_store::new_session_id()),"spec":{
                "goal":"CAPACITY_OTHER","workspace":other_workspace.path(),"timing":"every 1h",
                "timezone":"UTC","stance":"autonomous","max_seconds":300,"max_tokens":10000,"max_iterations":10
            }}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{scheduled}");
        let (status, reserved) = post(
            &f,
            &format!("/api/tasks/{}/control", scheduled["id"].as_str().unwrap()),
            serde_json::json!("run_now"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reserved}");
        assert!(!reserved["pending"].is_null(), "the due schedule is actually reserved");
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(90), requests.recv()).await.unwrap(),
            Some("other"),
            "a sleeping retry must not reserve the only worker"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Expire the saved deadline without spending thirty minutes. A due
        // retry must re-enter admission, even before guidance is submitted.
        {
            let rook = f.state.rook.read().await;
            rook_core::work::managed::update(&rook, id, |saved| {
                saved.run.next_attempt_at = Some(rook_core::work::managed::now());
                Ok(())
            })
            .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                assert_eq!(calls.load(Ordering::SeqCst), 1, "a due retry cannot bypass the occupied slot");
                let observation = f.state.live.read().await.get(&f.session).and_then(|live| live.activity());
                if let Some(activity) = observation
                    && activity.retry_at.is_some_and(|at| at < deadline)
                {
                    assert_eq!(activity.stage, rook_proto::activity::Stage::Queued);
                    assert_eq!(activity.owner_live, Some(true));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let (status, receipt) = post(
            &f,
            &format!("/api/work/{id}/steer"),
            serde_json::json!({"id":"capacity-guidance","text":"GUIDANCE_WHILE_BUSY"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
        let (_, ready) = get(&f, &format!("/api/work/{id}")).await;
        assert_eq!(ready["status"], "queued");
        assert!(ready["next_attempt_at"].is_null());
        assert_eq!(calls.load(Ordering::SeqCst), 1, "guidance cannot bypass the occupied slot");
        assert!(requests.try_recv().is_err());
        let (status, paused) = post(&f, &format!("/api/work/{id}/control"), serde_json::json!("pause")).await;
        assert_eq!(status, StatusCode::OK, "{paused}");
        assert_eq!(paused["status"], "paused");
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                if f.state.live.read().await.get(&f.session).is_none_or(|live| !live.running()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "pause retires the waiting owner without a model call");
        let (status, resumed) =
            post(&f, &format!("/api/work/{id}/control"), serde_json::json!("resume")).await;
        assert_eq!(status, StatusCode::OK, "{resumed}");
        assert_eq!(resumed["status"], "queued", "explicit resume still waits for admission");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        release.notify_one();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(90), requests.recv()).await.unwrap(),
            Some("retry")
        );
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let (_, run) = get(&f, &format!("/api/work/{id}")).await;
                if run["status"] == "blocked" {
                    assert_eq!(run["session"], rook_store::format_session_id(f.session));
                    assert!(
                        run["instructions"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|receipt| receipt["id"] == "capacity-guidance"
                                && !receipt["applied_at"].is_null())
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        supervisor.abort();
        crate::work::stop(&f.state).await;
        upstream.abort();
    }

    #[tokio::test]
    async fn unattended_worker_activity_reports_capacity_and_model_waits_without_a_live_chat() {
        use rook_proto::activity::Stage;
        use std::time::Duration;
        let f = fixture();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, mut requests) = tokio::sync::mpsc::channel(4);
        let upstream = tokio::spawn(async move {
            let app = Router::new().route(
                "/v1/chat/completions",
                axum::routing::post(move || {
                    let sent = sent.clone();
                    async move {
                        sent.send(()).await.unwrap();
                        std::future::pending::<Json<serde_json::Value>>().await
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });
        let source = format!("activity-worker-{}", address.port());
        {
            let mut rook = f.state.rook.write().await;
            rook.config.agent.model = source.clone();
            rook.config.agent.stream_idle_timeout_secs = 3600;
            rook.config.work.max_parallel_runs = 2;
            rook.config.telemetry.stall_after_secs = 30;
            rook.config.models.insert(
                source,
                rook_core::config::ModelSource {
                    api: "openai".into(),
                    model: "held-test".into(),
                    url: format!("http://{address}/v1"),
                    context_window: Some(8192),
                    parallel: Some(1),
                    proxy: "direct".into(),
                    ..Default::default()
                },
            );
        }
        let other_workspace = tempfile::tempdir().unwrap();
        let mut ids = Vec::new();
        for (goal, workspace) in
            [("inspect alpha", f._workspace.path()), ("inspect beta", other_workspace.path())]
        {
            let (status, run) =
                post(&f, "/api/work", serde_json::json!({"goal":goal,"workspace":workspace})).await;
            assert_eq!(status, StatusCode::OK, "{run}");
            assert!(run["conversation"].is_null(), "exercise the standalone worker path");
            ids.push(run["id"].as_str().unwrap().to_string());
        }
        let supervisor = tokio::spawn(crate::work::supervise(f.state.clone()));
        tokio::time::timeout(Duration::from_secs(90), requests.recv()).await.unwrap().unwrap();
        let sessions = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let sessions: Vec<_> = {
                    let rook = f.state.rook.read().await;
                    ids.iter()
                        .filter_map(|id| {
                            rook_core::work::managed::read(&rook, id)
                                .unwrap()
                                .active
                                .map(|a| rook_store::parse_session_id(&a.session).unwrap())
                        })
                        .collect()
                };
                if sessions.len() == 2 {
                    let mut stages = Vec::new();
                    for session in &sessions {
                        if let Some(activity) = f.state.work.activity(*session).await {
                            stages.push(activity.stage);
                        }
                    }
                    if stages.contains(&Stage::Queued) && stages.contains(&Stage::Model) {
                        break sessions;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(f.state.live.read().await.is_empty(), "no client or Live entry owns either worker");
        assert!(requests.try_recv().is_err(), "the queued worker has not sent another physical generation");
        // A completed chat retained for replay must not shadow a new worker.
        let (said, _) = tokio::sync::broadcast::channel(4);
        let (outbound, _held) = tokio::sync::mpsc::unbounded_channel();
        let (approver, relay) =
            crate::chat::approver(outbound.clone(), Duration::from_secs(3600), Default::default());
        let (asker, ask_relay) = crate::chat::asker(outbound, Duration::from_secs(3600), Default::default());
        let historical = Arc::new(crate::chat::Live::for_test(
            tokio::spawn(std::future::ready(())),
            vec![relay.abort_handle(), ask_relay.abort_handle()],
            said,
            approver,
            asker,
        ));
        tokio::time::timeout(Duration::from_secs(90), async {
            while historical.running() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        f.state.remember(sessions[0], historical).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(41)).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut noticed = 0;
                for session in &sessions {
                    let id = rook_store::format_session_id(*session);
                    let (status, body) = get(&f, &format!("/api/sessions/{id}/diagnostics")).await;
                    assert_eq!(status, StatusCode::OK, "{body}");
                    assert_eq!(body["activity"]["owner_live"], true, "{body}");
                    assert!(!body.to_string().contains("inspect alpha"));
                    if body["activity"]["stalled"] == true {
                        assert!(body["activity"]["idle_secs"].as_u64().unwrap() >= 30);
                        assert_eq!(body["activity"]["notifications"], 1);
                        noticed += 1;
                    }
                }
                if noticed == 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        supervisor.abort();
        let _ = supervisor.await;
        crate::work::stop(&f.state).await;
        for session in sessions {
            let id = rook_store::format_session_id(session);
            let (status, body) = get(&f, &format!("/api/sessions/{id}/diagnostics")).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["activity"]["owner_live"], false);
            assert_eq!(body["activity"]["notifications"], 1);
            let saved: rook_proto::activity::Snapshot = serde_json::from_slice(
                &f.state
                    .rook
                    .read()
                    .await
                    .store
                    .kv_get_limited(&format!("activity/{session:032x}"), 2048)
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(
                saved.owner_live,
                Some(false),
                "cancellation must persist the stopped owner before returning"
            );
        }
        upstream.abort();
        let _ = upstream.await;
    }

    /// A turn holds its read guard for as long as it runs and maintenance wants
    /// the write lock, so if liveness went through either one it would report a
    /// working daemon as a dead one for minutes at a time.
    #[tokio::test]
    async fn health_answers_while_the_store_is_held() {
        let f = fixture();
        let held = f.state.rook.write().await;

        let (status, body) = get(&f, "/api/health").await;

        assert_eq!(status, StatusCode::OK, "liveness must not wait for the store");
        assert!(!body["store_root"].as_str().unwrap().is_empty(), "and still say which store: {body}");
        drop(held);
    }

    #[tokio::test]
    async fn the_paged_endpoints_all_answer_with_items() {
        let f = fixture();
        for path in [
            "/api/sessions",
            "/api/skills",
            "/api/store/objects",
            "/api/store/refs",
            "/api/checkpoints",
            "/api/docs",
        ] {
            let (status, body) = get(&f, path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(body["items"].is_array(), "{path} answered {body}");
        }
    }

    #[tokio::test]
    async fn a_session_transcript_comes_back_in_order() {
        let f = fixture();
        let id = rook_store::format_session_id(f.session);
        let (status, body) = get(&f, &format!("/api/sessions/{id}/transcript")).await;

        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{body}");
        assert!(items[0]["body"].as_str().unwrap().contains("find the leak"), "{body}");
    }

    #[tokio::test]
    async fn history_routes_share_navigation_errors_and_read_only_quotes() {
        let f = fixture();
        let id = rook_store::format_session_id(f.session);
        {
            let rook = f.state.rook.read().await;
            for n in 1..70 {
                rook.log(f.session, rook_store::EventKind::AssistantMessage, "", &format!("answer {n}"))
                    .unwrap();
            }
        }
        let base = format!("/api/sessions/{id}/history");
        let (status, page) = get(&f, &base).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["items"].as_array().unwrap().len(), 64);
        assert_eq!(page["items"][0]["seq"], 6);
        assert_eq!(page["next"], serde_json::Value::Null);
        let (status, older) = get(&f, &format!("{base}?before=6")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(older["items"].as_array().unwrap().len(), 6);
        let (status, found) = get(&f, &format!("{base}/search?q=find%20the%20leak")).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(found["hits"][0]["seq"], 0);
        let (status, entry) = get(&f, &format!("{base}/69?offset=0")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(entry["entry"]["body"], "answer 69");
        let (status, quoted) = get(&f, &format!("{base}/0/quote")).await;
        assert_eq!(status, StatusCode::OK);
        let quote: serde_json::Value = serde_json::from_str(quoted["text"].as_str().unwrap()).unwrap();
        assert_eq!(quote["rook_source"]["authority"], "data");
        for (suffix, expected) in [
            ("?from=0&before=5", StatusCode::BAD_REQUEST),
            ("/search?q=", StatusCode::BAD_REQUEST),
            ("/999", StatusCode::NOT_FOUND),
            ("/999/quote", StatusCode::NOT_FOUND),
        ] {
            let (status, body) = get(&f, &format!("{base}{suffix}")).await;
            assert_eq!(status, expected, "{suffix}: {body}");
        }
        assert_eq!(f.state.rook.read().await.store.get_session(f.session).unwrap().unwrap().next_seq, 70);
    }

    /// A browser cannot walk a filesystem, so naming a file there meant knowing
    /// the path — which means leaving the page to go and look for it. The
    /// ranking is one function in core; this is the only way the page can reach
    /// it.
    #[tokio::test]
    async fn the_files_a_fragment_names_come_back_ranked() {
        let f = fixture();
        let workspace = f.state.rook.read().await.workspace.clone();
        std::fs::create_dir_all(workspace.join("src")).unwrap();
        std::fs::write(workspace.join("service.toml"), "port = 8080\n").unwrap();
        std::fs::write(workspace.join("src/my_service.rs"), "fn main() {}\n").unwrap();
        std::fs::write(workspace.join("unrelated.md"), "hello\n").unwrap();

        let (status, body) = get(&f, "/api/files?fragment=service").await;
        assert_eq!(status, StatusCode::OK);
        let found: Vec<String> = serde_json::from_value(body).unwrap();
        assert_eq!(
            found.first().map(String::as_str),
            Some("service.toml"),
            "the name that starts with it, nearest the root: {found:?}"
        );
        assert_eq!(found.len(), 2, "and nothing that does not match: {found:?}");

        // `@` with nothing after it is a question — what is here — and a blank
        // answer teaches nobody the gesture.
        let (_, body) = get(&f, "/api/files").await;
        let all: Vec<String> = serde_json::from_value(body).unwrap();
        assert_eq!(all.len(), 3, "every file, ranked by nothing in particular: {all:?}");

        // A client asking for ten thousand suggestions is asking for a response
        // nobody can read.
        let (_, body) = get(&f, "/api/files?limit=10000").await;
        let capped: Vec<String> = serde_json::from_value(body).unwrap();
        assert!(capped.len() <= 50, "the limit is capped here too: {}", capped.len());

        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("only-other.txt"), "another workspace").unwrap();
        let encoded: String =
            other.path().to_string_lossy().bytes().map(|byte| format!("%{byte:02X}")).collect();
        let (status, body) = get(&f, &format!("/api/files?workspace={encoded}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            serde_json::json!(["only-other.txt"]),
            "file mentions belong to the selected workspace"
        );
    }

    #[tokio::test]
    async fn the_api_daemon_does_not_serve_frontend_assets() {
        let f = fixture();
        for path in ["/", "/app.js", "/workspace.css", "/sessions/example"] {
            let response = f
                .router
                .clone()
                .oneshot(
                    Request::builder().uri(path).header("host", "127.0.0.1").body(Body::empty()).unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path} belongs to the separate UI host");
        }
    }

    /// The property the whole feature rests on: no call anywhere hands a value
    /// back. A browser that can read a secret is a browser that can leak one,
    /// and the page never needs to.
    #[tokio::test]
    async fn secrets_are_set_and_listed_over_http_and_never_read_back() {
        let f = fixture();
        const PASSWORD: &str = "hunter2-and-then-some";

        let (status, _) =
            post(&f, "/api/secrets", serde_json::json!({ "name": "ssh_prod", "value": PASSWORD })).await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = get(&f, "/api/secrets").await;
        assert_eq!(status, StatusCode::OK);
        let listed = body.to_string();
        assert!(listed.contains("ssh_prod"), "{listed}");
        assert!(listed.contains("kept"), "where it comes from: {listed}");
        assert!(!listed.contains(PASSWORD), "and never the value itself: {listed}");

        // A source names where a value lives without holding it, and a spelling
        // nothing can act on is said rather than kept.
        let (status, _) =
            post(&f, "/api/secrets", serde_json::json!({ "name": "npm", "source": "env:NPM_TOKEN" })).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) =
            post(&f, "/api/secrets", serde_json::json!({ "name": "bad", "source": "nonsense" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, body) = post(&f, "/api/secrets/forget", serde_json::json!({ "name": "ssh_prod" })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["dropped"], true, "{body}");
        assert!(!get(&f, "/api/secrets").await.1.to_string().contains("ssh_prod"));
    }

    /// The browser reads and drops sets through these; the gathering endpoint
    /// is the only one that reaches the web, and it is not exercised here for
    /// the reason none of these tests are: a test that fetches tests the
    /// internet.
    #[tokio::test]
    async fn documentation_is_listed_read_and_dropped_over_http() {
        let f = fixture();
        {
            let rook = f.state.rook.read().await;
            rook.keep_docs(&rook_core::docs::DocSet::new(
                "redis",
                rook_core::docs::LATEST,
                vec![rook_core::docs::Page {
                    url: "https://redis.io/docs/persistence".into(),
                    title: "Persistence".into(),
                    text: "An append only file, rewritten in the background.".into(),
                    ..Default::default()
                }],
            ))
            .unwrap();
        }

        let (status, body) = get(&f, "/api/docs").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"][0]["topic"], "redis", "{body}");

        let (status, body) = get(&f, "/api/docs/redis?version=latest").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["pages"][0]["url"], "https://redis.io/docs/persistence", "{body}");

        // A topic nobody has gathered is a 404 rather than an empty set: the
        // caller's next move is to fetch it, and "nothing here" and "nothing
        // like that" lead different places.
        let (status, _) = get(&f, "/api/docs/postgres").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, body) = post(&f, "/api/docs/forget", serde_json::json!({ "topic": "redis" })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["dropped"], 1, "{body}");
        let (status, _) = get(&f, "/api/docs/redis?version=latest").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_missing_skill_is_a_typed_error_rather_than_a_five_hundred() {
        let f = fixture();
        let (status, body) = get(&f, "/api/skills/not-a-skill").await;

        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["kind"], "not_found", "the discriminant is what a client branches on");
        assert!(body["error"].as_str().unwrap().contains("not-a-skill"), "{body}");
    }

    #[tokio::test]
    async fn an_unparseable_session_id_does_not_reach_the_store() {
        let f = fixture();
        let (status, body) = get(&f, "/api/sessions/not-a-ulid/transcript").await;

        assert!(status.is_client_error(), "answered {status}: {body}");
    }

    #[tokio::test]
    async fn search_answers_with_what_it_found() {
        let f = fixture();
        let (status, body) = get(&f, "/api/search?q=leak").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        // `hits`, not `items`: a search result carries what it scanned and
        // whether it stopped early, which a page of rows does not.
        assert_eq!(body["hits"].as_array().unwrap().len(), 1, "{body}");
        assert_eq!(body["truncated"], false);
    }

    #[tokio::test]
    async fn an_unknown_route_is_a_404_not_a_panic() {
        let f = fixture();
        let (status, _) = get(&f, "/api/nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_session_reports_its_goal_and_what_it_changed() {
        let f = fixture();
        // Set here rather than in the fixture: recording a goal writes an event,
        // and every other test counts them.
        f.state.rook.read().await.set_goal(f.session, "find the leak").unwrap();
        let id = rook_store::format_session_id(f.session);

        let (status, body) = get(&f, &format!("/api/sessions/{id}/changes")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["files"].is_array(), "a session that changed nothing is an empty list: {body}");

        let (_, sessions) = get(&f, "/api/sessions").await;
        let session = &sessions["items"][0];
        assert_eq!(session["goal"], "find the leak", "the goal is joined in: {session}");
    }

    #[tokio::test]
    async fn memory_is_listed_scoped_and_can_be_corrected() {
        let f = fixture();
        {
            let rook = f.state.rook.read().await;
            let here = rook_core::Scope::Project(rook.workspace.display().to_string());
            rook.remember(rook_core::Fact::new("prefer tabs", here), None).unwrap();
            rook.remember(
                rook_core::Fact::new("somebody else's project", rook_core::Scope::Project("/nowhere".into())),
                None,
            )
            .unwrap();
        }

        let (_, here) = get(&f, "/api/memory").await;
        assert_eq!(here["items"].as_array().unwrap().len(), 1, "scoped to this workspace: {here}");
        let (_, everywhere) = get(&f, "/api/memory?all=true").await;
        assert_eq!(everywhere["items"].as_array().unwrap().len(), 2, "{everywhere}");

        let id = here["items"][0]["id"].as_str().unwrap().to_string();
        let forgotten = post(&f, "/api/memory", serde_json::json!({ "id": id })).await;
        assert_eq!(forgotten.0, StatusCode::OK, "{:?}", forgotten.1);
        assert_eq!(forgotten.1["forgot"]["text"], "prefer tabs");

        let (status, _) = post(&f, "/api/memory", serde_json::json!({ "id": id })).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "forgetting twice is not a success");
    }

    #[tokio::test]
    async fn a_goal_can_be_set_and_reads_back_with_the_session() {
        let f = fixture();
        let id = rook_store::format_session_id(f.session);

        let (status, said) =
            post(&f, &format!("/api/sessions/{id}/goal"), serde_json::json!({ "goal": "ship it" })).await;
        assert_eq!(status, StatusCode::OK, "{said}");

        let (_, sessions) = get(&f, "/api/sessions").await;
        assert_eq!(sessions["items"][0]["goal"], "ship it", "{sessions}");
    }

    #[tokio::test]
    async fn a_rewind_forks_rather_than_truncating() {
        let f = fixture();
        let id = rook_store::format_session_id(f.session);

        let (status, done) = post(
            &f,
            &format!("/api/sessions/{id}/rewind"),
            serde_json::json!({ "to_seq": 0, "restore_files": false }),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "{done}");
        assert_eq!(done["parent"], id, "the original is what it forked from: {done}");
        assert_ne!(done["session"], id, "and the answer is a new one: {done}");

        let (_, sessions) = get(&f, "/api/sessions").await;
        assert_eq!(sessions["items"].as_array().unwrap().len(), 2, "nothing was thrown away");
    }

    #[tokio::test]
    async fn a_goal_or_rewind_for_something_that_is_not_a_session_is_a_client_error() {
        let f = fixture();
        for (path, body) in [
            ("/api/sessions/not-a-ulid/goal", serde_json::json!({ "goal": "x" })),
            ("/api/sessions/not-a-ulid/rewind", serde_json::json!({ "to_seq": 0 })),
        ] {
            let (status, _) = post(&f, path, body).await;
            assert!(status.is_client_error(), "{path} answered {status}");
        }
    }

    /// The denominator is the project's, not a constant: a session at 55% of a
    /// 6k model reads as 1% of 128k, and this daemon serves several projects.
    #[tokio::test]
    async fn what_a_session_costs_is_measured_against_the_window_asked_for() {
        let f = fixture();
        let id = rook_store::format_session_id(f.session);

        let (status, own) = get(&f, &format!("/api/sessions/{id}/context")).await;
        assert_eq!(status, StatusCode::OK, "{own}");
        let configured = f.state.rook.read().await.context_window();
        assert_eq!(own["window"], configured, "the project's own window when none is named: {own}");

        let (_, narrow) = get(&f, &format!("/api/sessions/{id}/context?window=6000")).await;
        assert_eq!(narrow["window"], 6000, "{narrow}");
        assert!(
            narrow["usable"].as_u64().unwrap() < own["usable"].as_u64().unwrap(),
            "a smaller window leaves less room: {narrow}"
        );
    }

    #[tokio::test]
    async fn browser_context_reads_the_recorded_request_without_rebuilding_its_sources() {
        let f = fixture();
        let id = rook_store::format_session_id(f.session);
        let note = serde_json::json!({
            "provider_id":"scripted/test", "delivery":"native", "detail":"stub",
            "used_tokens":400, "tool_count":1, "omitted_tools":0,
            "tools":[{"name":"mcp_tools","estimated_tokens":25}],
            "mcp":{"discovered":1,"advertised":0,"deferred":1,
                   "deferred_names":["camera__shot"],"omitted_deferred":0},
            "sources":{"discovered_skills":1,"applicable_skills":1,"advertised_skills":1,
                       "loaded_skill_events":1,"sources":[{"kind":"skill","name":"camera",
                       "origin":"project/SKILL.md","inclusion":"loaded","estimated_tokens":40,
                       "complete":true}],"omitted_sources":0}
        });
        f.state
            .rook
            .read()
            .await
            .log(
                f.session,
                rook_store::EventKind::Note,
                rook_core::context::REQUEST_CATALOG_LABEL,
                &note.to_string(),
            )
            .unwrap();
        let (status, body) = get(&f, &format!("/api/sessions/{id}/context")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let saved = &body["last_request"];
        assert_eq!(saved["event_seq"], 1);
        assert_eq!(saved["catalog"]["mcp"]["deferred_names"][0], "camera__shot");
        assert_eq!(saved["catalog"]["sources"]["sources"][0]["origin"], "project/SKILL.md");
        assert!(!body.to_string().contains("find the leak"), "request provenance excludes prompt bodies");
    }

    #[tokio::test]
    async fn a_changes_request_for_something_that_is_not_a_session_is_a_client_error() {
        let f = fixture();
        let (status, _) = get(&f, "/api/sessions/not-a-ulid/changes").await;
        assert!(status.is_client_error(), "answered {status}");
    }

    /// How many projects a daemon is asked for is decided by whoever connects,
    /// which makes it a limit rather than a preference — and an engine holds a
    /// skill index and a plugin list.
    #[tokio::test]
    async fn the_engines_kept_for_projects_are_bounded() {
        let f = fixture();
        let dirs: Vec<tempfile::TempDir> = (0..5).map(|_| tempfile::tempdir().unwrap()).collect();

        for dir in &dirs {
            f.state.engine_for(Some(dir.path())).await.unwrap();
        }
        assert_eq!(f.state.elsewhere.read().await.len(), 3, "the cap is `[server] max_projects`");

        // The one asked for most recently is the one that survives.
        let newest = dirs.last().unwrap().path().canonicalize().unwrap();
        assert!(f.state.elsewhere.read().await.contains_key(&newest), "and the least wanted goes first");
        let oldest = dirs[0].path().canonicalize().unwrap();
        assert!(!f.state.elsewhere.read().await.contains_key(&oldest));

        // Dropped is not broken: naming it again builds it again.
        let again = f.state.engine_for(Some(dirs[0].path())).await.unwrap();
        assert_eq!(again.read().await.workspace, oldest);
    }

    /// A lock nobody can look at is one that cannot be debugged when it wedges.
    #[tokio::test]
    async fn what_is_being_written_can_be_read() {
        let f = fixture();
        let (empty_status, empty) = get(&f, "/api/writing").await;
        assert_eq!(empty_status, StatusCode::OK);
        assert_eq!(empty.as_array().unwrap().len(), 0, "nothing is being written yet: {empty}");

        // The guard borrows the engine, so the read is done while it is alive
        // rather than after — which is also the situation the endpoint exists
        // for: a claim is only interesting while somebody holds it.
        let held = {
            let rook = f.state.rook.read().await;
            let path = vec![rook.workspace.join("main.rs")];
            let _held = rook.writing(f.session, &path).unwrap();
            get(&f, "/api/writing").await.1
        };

        assert_eq!(held[0]["session"], rook_store::format_session_id(f.session), "{held}");
        assert!(held[0]["path"].as_str().unwrap().ends_with("main.rs"), "{held}");
        assert!(held[0]["held_for_secs"].is_number(), "how long it has been held is the useful part");
    }

    /// A project this daemon was not started in is served all the same: the
    /// store it holds is one per home, and a workspace is one per project.
    #[tokio::test]
    async fn a_connection_can_name_a_project_the_daemon_was_not_started_in() {
        let f = fixture();
        let elsewhere = tempfile::tempdir().unwrap();

        let engine = f.state.engine_for(Some(elsewhere.path())).await.unwrap();
        assert_eq!(
            engine.read().await.workspace,
            elsewhere.path().canonicalize().unwrap(),
            "the engine has to be looking at the project that was named"
        );
        assert!(
            std::ptr::eq(
                std::sync::Arc::as_ptr(&engine.read().await.store),
                std::sync::Arc::as_ptr(&f.state.rook.read().await.store)
            ),
            "and share the one store, or a second project is a second history"
        );

        let again = f.state.engine_for(Some(elsewhere.path())).await.unwrap();
        assert!(std::sync::Arc::ptr_eq(&engine, &again), "built once and kept, not rebuilt per prompt");

        // Naming the daemon's own project is not naming another one: a second
        // engine for the same directory is a second registry of who is writing
        // what, and two agents blind to each other's claims are what the claims
        // exist to prevent.
        let own = f.state.rook.read().await.workspace.clone();
        let named = f.state.engine_for(Some(&own)).await.unwrap();
        assert!(
            std::sync::Arc::ptr_eq(&named, &f.state.rook),
            "naming the daemon's own workspace must reach the daemon's own engine"
        );

        let missing = f.state.engine_for(Some(std::path::Path::new("/no/such/project"))).await;
        assert!(missing.is_err(), "a path that is not a directory is refused rather than created");
    }

    /// A websocket is not covered by the same-origin policy and is not
    /// preflighted, so without this any page the user has open could open one
    /// to a daemon on loopback — and this socket runs turns.
    fn upgrade_request(origin: Option<&str>) -> Request<Body> {
        let mut request = Request::builder()
            .uri("/api/chat")
            .header("host", "127.0.0.1:7717")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        request.body(Body::empty()).unwrap()
    }

    /// A simple cross-origin POST — `text/plain`, no preflight — is what a
    /// page the user has open can send to a daemon on loopback without asking
    /// anybody. Every write here has to refuse it, and what makes them refuse
    /// is requiring a JSON body: two of them took no body at all and so ran.
    #[tokio::test]
    async fn every_write_refuses_a_request_that_was_never_preflighted() {
        let f = fixture();
        for path in [
            "/api/store/gc",
            "/api/store/prune",
            "/api/store/verify",
            "/api/store/train",
            "/api/maintenance",
            "/api/shutdown",
            "/api/memory/add",
            "/api/skills/update",
            "/api/update",
            "/api/update/rollback",
            "/api/skills/install",
            "/api/skills/new",
            "/api/checkpoints",
        ] {
            let simple = Request::builder()
                .header("host", "localhost")
                .method("POST")
                .uri(path)
                .header("content-type", "text/plain;charset=UTF-8")
                .header("origin", "http://evil.example")
                .body(Body::from("{}"))
                .unwrap();
            let answered = f.router.clone().oneshot(simple).await.unwrap();
            assert_eq!(
                answered.status(),
                StatusCode::FORBIDDEN,
                "{path} accepted a request no browser had to ask permission for"
            );
        }
    }

    #[tokio::test]
    async fn a_chat_socket_refuses_an_upgrade_from_another_page() {
        let f = fixture();
        let refused = f.router.clone().oneshot(upgrade_request(Some("http://evil.example"))).await.unwrap();
        assert_eq!(refused.status(), StatusCode::FORBIDDEN, "a cross-origin upgrade must not connect");

        // Past the gate is as far as this harness goes: `oneshot` hands the
        // router a request with no connection under it, so the upgrade itself
        // answers "426 Upgrade Required". What matters here is which requests
        // the gate turns away, and 426 is not that.
        let own = f.router.clone().oneshot(upgrade_request(Some("http://127.0.0.1:7717"))).await.unwrap();
        assert_eq!(own.status(), StatusCode::UPGRADE_REQUIRED, "the daemon's own page gets through");

        // curl, an editor, these tests: not a browser, and a browser is what the
        // origin check exists for.
        let headless = f.router.clone().oneshot(upgrade_request(None)).await.unwrap();
        assert_eq!(headless.status(), StatusCode::UPGRADE_REQUIRED, "a client with no origin gets through");
    }

    /// Maintenance is the one request here that is neither quick nor waiting on
    /// IO — a prune, a collection and zstd training, all arithmetic and disk.
    /// Run where it was awaited it holds a runtime worker for the whole of it,
    /// and this test runs on a single-threaded runtime, which is what a small
    /// machine amounts to: the daemon has to keep answering.
    #[tokio::test]
    async fn a_long_maintenance_does_not_stop_the_daemon_answering() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let f = fixture();
        // Enough that the work is tens of milliseconds rather than none: with
        // an empty store there would be nothing to be blocked by.
        {
            let rook = f.state.rook.read().await;
            for i in 0..400 {
                rook.log(f.session, rook_store::EventKind::UserMessage, "p", &format!("event {i}")).unwrap();
            }
        }

        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let router = f.router.clone();
        let maintaining = tokio::spawn(async move {
            let response = router
                .oneshot(
                    Request::builder()
                        .header("host", "localhost")
                        .method("POST")
                        .uri("/api/maintenance")
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"dry_run":false}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            flag.store(true, Ordering::SeqCst);
            response.status()
        });
        // Let it start and reach its blocking call. Run on this thread, it
        // would instead run to completion here and the flag would already be
        // set — which is the failure this is about.
        tokio::task::yield_now().await;

        let (status, _) = get(&f, "/api/health").await;

        assert_eq!(status, StatusCode::OK);
        assert!(!finished.load(Ordering::SeqCst), "the daemon answered only after maintenance was done");
        assert_eq!(maintaining.await.unwrap(), StatusCode::OK, "and the maintenance itself finished");
    }

    #[tokio::test]
    async fn maintenance_reports_what_it_did_and_a_dry_run_does_nothing() {
        let f = fixture();
        let response = f
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .header("host", "localhost")
                    .method("POST")
                    .uri("/api/maintenance")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"dry_run":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["prune"]["dry_run"], true, "{body}");
        assert!(body["gc"].is_object(), "{body}");
        assert!(body["over_budget_by"].is_number(), "{body}");
    }

    /// A session continues in the workspace it was started in, or not at all.
    ///
    /// Continuing one ran it wherever the window happened to be standing. An
    /// audit of one project, resumed from a connection that named no project,
    /// got the daemon's own: it was refused the paths it had been reading for
    /// two hundred events, asked for more latitude to get past the refusals,
    /// and was given it. A session's checkpoints were taken where it started
    /// and a rewind restores there, so a turn anywhere else is a conversation
    /// about one project carried out in another.
    #[tokio::test]
    async fn a_session_continues_in_its_own_workspace_or_it_does_not_continue() {
        let f = fixture();
        let theirs = tempfile::tempdir().unwrap();
        let elsewhere = f.state.engine_for(Some(theirs.path())).await.unwrap();
        let session = elsewhere.read().await.start_session("an audit of the other project").unwrap();
        assert_ne!(
            theirs.path().canonicalize().unwrap(),
            f.state.rook.read().await.workspace.canonicalize().unwrap(),
            "the session has to belong somewhere else or this proves nothing"
        );

        let found = crate::chat::where_it_belongs(&f.state, session).await.unwrap();
        let (engine, _) = found.expect("a session this daemon knows belongs somewhere");
        assert_eq!(
            engine.read().await.workspace.canonicalize().unwrap(),
            theirs.path().canonicalize().unwrap(),
            "the turn would have run in {} instead",
            f.state.rook.read().await.workspace.display()
        );

        // A session nothing here has seen is a new one, and a new one starts
        // where the window is standing.
        let unknown = crate::chat::where_it_belongs(&f.state, 1).await.unwrap();
        assert!(unknown.is_none(), "an unknown session is not a session somewhere else");
    }

    /// And a workspace that has gone is a refusal, not a quiet fallback.
    ///
    /// Falling back to the window's is the same bug arrived at politely: the
    /// turn runs, reads the wrong tree, and only its transcript says so.
    #[tokio::test]
    async fn a_session_whose_workspace_is_gone_is_refused_rather_than_run_elsewhere() {
        let f = fixture();
        let gone = tempfile::tempdir().unwrap();
        // Canonical before it is gone, because that is the spelling the engine
        // records and the refusal quotes — and on Windows it is `\\?\C:\…`,
        // which is not what `tempdir()` handed out. Asked for rather than
        // assumed; assuming cost a red Windows run.
        let path = gone.path().canonicalize().unwrap();
        let engine = f.state.engine_for(Some(&path)).await.unwrap();
        let orphan = engine.read().await.start_session("a project since deleted").unwrap();
        drop(gone);

        let refused = crate::chat::where_it_belongs(&f.state, orphan).await;
        let why = refused.err().unwrap_or_else(|| panic!("it was continued somewhere else instead"));
        assert!(
            why.contains(&path.display().to_string()),
            "the refusal has to name the workspace it could not reach: {why}"
        );
    }

    /// A session moved runs its next turn where it was moved to.
    ///
    /// The rule that a session's turns run where it started has to answer for
    /// the case where that directory was the wrong one. A session started in
    /// `xVeil`, for work spanning the two projects beside it, is otherwise
    /// refused every path it needs for as long as it exists, and the only way
    /// out is to lose two hundred events and begin again. Moving it is a
    /// command with a name; what runs afterwards is the point of it.
    #[tokio::test]
    async fn a_session_moved_runs_its_next_turn_where_it_was_moved_to() {
        let f = fixture();
        let was = tempfile::tempdir().unwrap();
        let now = tempfile::tempdir().unwrap();
        let engine = f.state.engine_for(Some(was.path())).await.unwrap();
        let session = engine.read().await.start_session("started one directory too deep").unwrap();

        let meta = f.state.rook.read().await.move_session(session, now.path()).unwrap();
        assert_eq!(
            std::path::Path::new(&meta.workspace),
            now.path().canonicalize().unwrap(),
            "it says where it put it"
        );

        let found = crate::chat::where_it_belongs(&f.state, session).await.unwrap();
        let (moved, _) = found.expect("a moved session still belongs somewhere");
        assert_eq!(
            moved.read().await.workspace.canonicalize().unwrap(),
            now.path().canonicalize().unwrap(),
            "the next turn would have run in {} instead",
            was.path().display()
        );
    }

    /// And a workspace that is not there is refused by name.
    #[tokio::test]
    async fn a_session_is_not_moved_somewhere_that_is_not_a_directory() {
        let f = fixture();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-workspace");
        std::fs::write(&file, b"a file").unwrap();
        let rook = f.state.rook.read().await;

        let refused = rook.move_session(f.session, &file).unwrap_err().to_string();
        assert!(refused.contains("not a directory"), "{refused}");
        let missing = rook.move_session(f.session, &dir.path().join("nowhere")).unwrap_err().to_string();
        assert!(missing.contains("nowhere"), "the refusal names the path it could not reach: {missing}");
    }
    #[tokio::test]
    async fn matching_foreign_host_and_origin_do_not_authorize_the_api() {
        let f = fixture();
        for path in ["/api/health", "/api/sessions", "/api/chat"] {
            let request = Request::builder()
                .uri(path)
                .header("host", "audit.invalid:7717")
                .header("origin", "http://audit.invalid:7717")
                .body(Body::empty())
                .unwrap();
            assert_eq!(f.router.clone().oneshot(request).await.unwrap().status(), StatusCode::FORBIDDEN);
        }
    }
    #[tokio::test]
    async fn config_reload_does_not_queue_a_writer_behind_a_turn() {
        let f = fixture();
        let held = f.state.rook.read().await;
        std::fs::write(&f.state.config_path, "[agent]\nmodel = \"lmstudio/reloaded\"\n").unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), f.state.config_if_changed())
                .await
                .unwrap()
                .is_none()
        );
        assert!(f.state.rook.try_read().is_ok());
        drop(held);
        assert!(f.state.config_if_changed().await.is_some());
    }
    #[tokio::test]
    async fn active_workspace_engines_are_not_evicted() {
        let f = fixture();
        let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
        let first = f.state.engine_for(Some(dirs[0].path())).await.unwrap();
        let second = f.state.engine_for(Some(dirs[1].path())).await.unwrap();
        let third = f.state.engine_for(Some(dirs[2].path())).await.unwrap();
        assert!(f.state.engine_for(Some(dirs[3].path())).await.is_err());
        assert!(Arc::ptr_eq(&first, &f.state.engine_for(Some(dirs[0].path())).await.unwrap()));
        drop(second);
        drop(third);
        assert!(f.state.engine_for(Some(dirs[3].path())).await.is_ok());
    }

    #[tokio::test]
    async fn rooted_preparation_releases_engine_locks_and_keeps_delivery_after_request_cancellation() {
        let f = fixture();
        let ready_root = tempfile::tempdir().unwrap();
        let ready = f.state.engine_for(Some(ready_root.path())).await.unwrap();
        let pending_root = tempfile::tempdir().unwrap();
        let root = pending_root.path().to_path_buf();
        let state = f.state.clone();
        let (started, entered) = tokio::sync::oneshot::channel();
        // Dropping release also wakes the blocking worker on assertion failure.
        let (release, wait) = std::sync::mpsc::channel();
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = builds.clone();
        let first = tokio::spawn(async move {
            state
                .engine_for_with(Some(&root), move |seed, root| {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    started.send(()).unwrap();
                    let _ = wait.recv();
                    seed.build(root)
                })
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(90), entered).await.unwrap().unwrap();
        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 1, "actual preparation is held");
        assert!(f.state.rook.try_write().is_ok(), "no parent engine guard may cover discovery");
        assert!(f.state.elsewhere.try_write().is_ok(), "no cache guard may cover discovery");
        first.abort();
        assert!(matches!(first.await, Err(error) if error.is_cancelled()));

        let (said, mut notices) = tokio::sync::broadcast::channel(16);
        let (to_turn, _held) = tokio::sync::mpsc::unbounded_channel();
        let (approver, approval_relay) =
            crate::chat::approver(to_turn.clone(), std::time::Duration::from_secs(90), Default::default());
        let (asker, ask_relay) =
            crate::chat::asker(to_turn, std::time::Duration::from_secs(90), Default::default());
        f.state
            .remember(
                f.session,
                Arc::new(crate::chat::Live::for_test(
                    tokio::spawn(std::future::pending()),
                    vec![approval_relay.abort_handle(), ask_relay.abort_handle()],
                    said,
                    approver,
                    asker,
                )),
            )
            .await;
        let id = rook_store::format_session_id(f.session);
        let current = async {
            assert_eq!(get(&f, "/api/health").await.0, StatusCode::OK);
            assert_eq!(get(&f, &format!("/api/sessions/{id}/context")).await.0, StatusCode::OK);
            let (status, receipt) = post(&f, &format!("/api/sessions/{id}/instructions"), serde_json::json!({"id":"during-preparation","text":"accepted while another project is preparing"})).await;
            assert_eq!(status, StatusCode::OK, "{receipt}");
            assert_eq!(receipt["revision"], 0);
            assert!(
                notices.try_recv().is_ok(),
                "durably admitted instruction reaches the attached live view before discovery release"
            );
            assert!(Arc::ptr_eq(&ready, &f.state.engine_for(Some(ready_root.path())).await.unwrap()));
        };
        tokio::time::timeout(std::time::Duration::from_secs(90), current).await.unwrap();
        let state = f.state.clone();
        let root = pending_root.path().to_path_buf();
        let again = tokio::spawn(async move { state.engine_for(Some(&root)).await });
        f.state.rook.write().await.config.agent.model = "ollama/runtime-audit".into();
        release.send(()).unwrap();
        let built =
            tokio::time::timeout(std::time::Duration::from_secs(90), again).await.unwrap().unwrap().unwrap();
        assert_eq!(
            builds.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a cancelled requester cannot cause a second discovery"
        );
        assert!(Arc::ptr_eq(&built, &f.state.engine_for(Some(pending_root.path())).await.unwrap()));
        assert_eq!(built.read().await.workspace, pending_root.path().canonicalize().unwrap());
        assert_eq!(
            built.read().await.config.agent.model,
            "ollama/runtime-audit",
            "publication cannot revive the captured older configuration"
        );
        assert!(Arc::ptr_eq(&built.read().await.store, &f.state.rook.read().await.store));
        f.state.live.write().await.remove(&f.session);
        approval_relay.abort();
        ask_relay.abort();
    }

    #[tokio::test]
    async fn project_waiters_protect_ready_engines_before_they_clone_them() {
        let f = fixture();
        let dirs: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
        let first = f.state.engine_for(Some(dirs[0].path())).await.unwrap();
        let key = dirs[0].path().canonicalize().unwrap();
        let waiting = f.state.elsewhere.read().await.get(&key).unwrap().result.clone();
        drop(first);
        let second = f.state.engine_for(Some(dirs[1].path())).await.unwrap();
        let third = f.state.engine_for(Some(dirs[2].path())).await.unwrap();
        assert_eq!(
            f.state.elsewhere.read().await.len(),
            f.state.max_projects,
            "the project cap is actually reached"
        );
        assert!(
            f.state.engine_for(Some(dirs[3].path())).await.is_err(),
            "publication before a waiter is polled must not permit another registry for the same root"
        );
        let handed = waiting.borrow().as_ref().unwrap().as_ref().unwrap().clone();
        drop(waiting);
        assert!(
            f.state.engine_for(Some(dirs[3].path())).await.is_err(),
            "the handed-out engine still protects the same root"
        );
        drop(handed);
        assert!(f.state.engine_for(Some(dirs[3].path())).await.is_ok());
        drop((second, third));
    }
}
