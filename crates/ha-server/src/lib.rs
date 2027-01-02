// Hope Agent HTTP/WebSocket Server
// Depends on ha-core for business logic, uses axum 0.8 for HTTP.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use axum::extract::DefaultBodyLimit;
use axum::http::{header, HeaderMap, Uri};
use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use tower_http::cors::CorsLayer;

use ha_core::event_bus::EventBus;
use ha_core::project::ProjectDB;
use ha_core::session::SessionDB;

pub mod auto_approve;
pub mod banner;
pub mod config;
pub mod error;
pub mod middleware;
pub mod routes;
pub mod web_assets;
pub mod ws;

pub use config::ServerConfig;

/// 特征 crate 装配序列——**所有二进制入口共用的单一来源**：
/// `hope-agent` server binary、`server_smoke` 集成测试、`src-tauri` 的
/// `main.rs`/`lib.rs` 与 `crates/ha-eval/src/adapters.rs` 都调这里。
///
/// **必须先于任何 `init_runtime` 路径**（server / acp / mcp 各分支）：init
/// 尾部冻结工具注册表，之后再挂 handler 会 panic 或静默丢失。每个 `wire()`
/// 自带 `Once`，重复调用安全。
///
/// 新增需要全局装配的特征 crate，只在这里加 `wire()` 并给 `ha-server`
/// 增加 path dependency；其它壳通过本函数复用装配，只有直接调用该 feature
/// API 时才加自己的 dependency。不要在 shell 里内联 `wire()` 序列（历史上
/// 4 处各抄一份，新增功能时漏改任一处就是 registry_freeze warn 加静默丢
/// handler）。
pub fn wire_features() {
    // Updater registration is the established first slot in the shared
    // composition root; append new features after it.
    ha_updater::wire();
    ha_agent_runtime::wire();
    ha_memory::wire();
    ha_goal::wire();
    ha_assistant::wire();
    ha_workflow::wire();
    ha_weather::wire();
    ha_acp::wire();
    ha_mac::wire();
    ha_design::wire();
    ha_browser::wire();
    ha_vcs::wire();
    ha_mcp::wire();
    ha_pet::wire();
    ha_media::wire();
    ha_local_llm::wire();
    ha_dash::wire();
    ha_channel::wire();
    ha_knowledge::wire();
    ha_skills::wire();
    ha_improve::wire();
    ha_cron::wire();
}

// ── AppContext ───────────────────────────────────────────────────

pub type PetActivateFuture =
    Pin<Box<dyn Future<Output = anyhow::Result<ha_pet::PetConfig>> + Send + 'static>>;
pub type PetActivateHandler =
    Arc<dyn Fn(ha_pet::PetRef) -> PetActivateFuture + Send + Sync + 'static>;

/// Shared application state passed to all handlers via `State<Arc<AppContext>>`.
pub struct AppContext {
    pub session_db: Arc<SessionDB>,
    pub project_db: Arc<ProjectDB>,
    pub event_bus: Arc<dyn EventBus>,
    pub terminal_manager: Arc<ha_core::terminal::TerminalManager>,
    /// Per-session cancel flags. Key = session_id.
    pub chat_cancels: Arc<RwLock<HashMap<String, Arc<AtomicBool>>>>,
    /// Desktop-only bridge to the Tauri-owned native PetWindow lifecycle.
    /// Headless servers leave this unset and the activation route fails closed.
    pub pet_activate: Option<PetActivateHandler>,
}

/// Browser provenance required by the product-UI chat endpoint. Product
/// surfaces run through Fetch, whose `Sec-Fetch-*` headers cannot be supplied
/// by page JavaScript; ordinary API/automation callers use `/api/chat` and
/// therefore cannot opt themselves into Pet activity with request JSON alone.
#[derive(Clone)]
pub struct UiRequestPolicy {
    allowed_origins: Arc<HashSet<String>>,
}

impl UiRequestPolicy {
    fn new(origins: &[String]) -> Self {
        Self {
            allowed_origins: Arc::new(
                origins
                    .iter()
                    .map(|origin| origin.trim_end_matches('/').to_string())
                    .collect(),
            ),
        }
    }

    pub(crate) fn accepts(&self, headers: &HeaderMap) -> bool {
        let header_is = |name: &'static str, expected: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.eq_ignore_ascii_case(expected))
        };
        if !header_is("sec-fetch-mode", "cors") || !header_is("sec-fetch-dest", "empty") {
            return false;
        }
        let Some(origin) = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.trim_end_matches('/'))
        else {
            return false;
        };
        if self.allowed_origins.contains(origin) {
            return true;
        }
        let Some(host) = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
        else {
            return false;
        };
        origin
            .parse::<Uri>()
            .ok()
            .and_then(|uri| {
                uri.authority()
                    .map(|authority| authority.as_str().to_string())
            })
            .is_some_and(|authority| authority.eq_ignore_ascii_case(host))
    }
}

// ── Router Builder ──────────────────────────────────────────────

/// Build the full axum `Router` with all API routes and WebSocket endpoints.
/// Uses same-origin browser defaults and no Owner Token auth.
pub fn build_router(ctx: Arc<AppContext>) -> Router {
    build_router_with_cors(ctx, &[], None, None, false)
}

/// Start the HTTP/WebSocket server, binding to the configured address.
///
/// Prints the structured `[ha-server] listening on ...` log line for log
/// aggregators as well as the human-readable launch banner (Web GUI URL,
/// API endpoint, and non-secret auth fingerprint). Both go to stderr so they don't contaminate
/// the ACP NDJSON stdout when the embedded server runs under
/// `hope-agent acp`.
pub async fn start_server(config: ServerConfig, ctx: Arc<AppContext>) -> anyhow::Result<()> {
    let router = build_router_with_cors(
        ctx,
        &config.cors_origins,
        config.api_key.clone(),
        config.knowledge_agent_read_token.clone(),
        config.auth_externally_managed,
    );

    let listener = match tokio::net::TcpListener::bind(&config.bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            ha_core::server_status::mark_failed(format!("bind {}: {}", config.bind_addr, e));
            return Err(e.into());
        }
    };
    let actual_addr = listener.local_addr().unwrap_or_else(|_| {
        // Fallback to a parsed form of the configured string if the kernel
        // refuses local_addr() — we still want to mark "started" so the GUI
        // stops showing "Not started".
        config
            .bind_addr
            .parse()
            .unwrap_or_else(|_| "0.0.0.0:0".parse().expect("literal parses"))
    });
    ha_core::server_status::mark_started(actual_addr);

    eprintln!("[ha-server] listening on {}", actual_addr);
    banner::print_launch_banner(&actual_addr.to_string(), config.api_key.as_deref());

    // SessionEnd(shutdown) is fired from `crash_flush::run_clean_shutdown` — the
    // single signal-path chokepoint that actually runs on SIGTERM/SIGINT (it
    // `process::exit`s, so a graceful-shutdown future here would never win the
    // race). Plain serve; the signal handler terminates this future.
    if let Err(e) = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    {
        ha_core::server_status::mark_failed(format!("serve: {}", e));
        return Err(e.into());
    }
    Ok(())
}

// ── Internal Helpers ────────────────────────────────────────────

/// Build the router with specific CORS origins and optional API key auth.
fn build_router_with_cors(
    ctx: Arc<AppContext>,
    cors_origins: &[String],
    api_key: Option<String>,
    knowledge_agent_read_token: Option<String>,
    auth_externally_managed: bool,
) -> Router {
    let cors_origins = config::effective_cors_origins(cors_origins);
    let auth_state =
        middleware::AuthState::new(api_key, knowledge_agent_read_token, auth_externally_managed);
    middleware::register_active_auth_state(auth_state.clone());

    let scoped_resources = Router::new()
        .route("/avatars/{filename}", get(routes::avatars::download))
        .route(
            "/attachments/{session_id}/{filename}",
            get(routes::attachments::download),
        )
        .route(
            "/generated-images/{filename}",
            get(routes::generated_images::download),
        )
        .route("/pets/sprite", get(routes::pet::sprite))
        .route(
            "/pets/codex-candidates/{candidate_id}/thumbnail",
            get(routes::pet::candidate_thumbnail),
        )
        .route(
            "/pets/import/previews/{preview_token}/thumbnail",
            get(routes::pet::preview_thumbnail),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/assets/{asset_kind}",
            get(routes::knowledge::kb_source_asset_file),
        )
        .route(
            "/canvas/projects/{project_id}/{*rest}",
            get(routes::canvas::serve_canvas_project_file),
        )
        .route(
            "/design/projects/{project_id}/artifacts/{artifact_id}/{*rest}",
            get(routes::design::serve_artifact_file),
        )
        .route(
            "/artifact-exports/{export_id}/download",
            get(routes::artifacts::download_export),
        )
        .with_state(ctx.clone());

    // Health and the minimal browser-login bootstrap stay public. Operational
    // server status belongs to the owner plane and is routed below.
    let health = Router::new()
        .route("/api/health", get(routes::health::health_check))
        .route("/api/auth/status", get(routes::auth::server_auth_status))
        .route(
            "/api/auth/session",
            post(routes::auth::create_browser_session).layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route(
            "/api/auth/logout",
            post(routes::auth::clear_browser_session),
        )
        .route(
            "/api/resource/{ticket}/fs/raw",
            get(routes::project_fs::fs_raw_with_ticket),
        )
        .route(
            "/api/resource/{ticket}/{*path}",
            get(routes::auth::serve_scoped_resource),
        )
        // B7-1 只读分享：**公开无鉴权**——token 是唯一不可猜凭证，服务干净快照（sandbox
        // opaque-origin）。放公开路由（与 /api/health 同层），不进 require_api_key 保护面。
        .route(
            "/api/design/share/{token}",
            get(routes::design::serve_share),
        )
        .route(
            "/api/design/review-space",
            get(routes::design::external_review_snapshot),
        )
        .route(
            "/api/design/review-space/comments",
            post(routes::design::external_review_comment).layer(DefaultBodyLimit::max(16 * 1024)),
        );

    // Protected API routes
    let api = Router::new()
        .route("/server/status", get(routes::server_status::server_status))
        .route("/app-update/status", get(routes::app_update::status))
        .route("/app-update/check", post(routes::app_update::check))
        .route("/app-update/prepare", post(routes::app_update::prepare))
        .route("/app-update/confirm", post(routes::app_update::confirm))
        .route("/app-update/jobs/{job_id}", get(routes::app_update::job))
        .route(
            "/auth/token/rotate",
            post(routes::auth::rotate_server_owner_token),
        )
        .route(
            "/auth/transport-tickets",
            post(routes::auth::create_transport_access_tickets),
        )
        .route(
            "/auth/preview-resource-ticket",
            post(routes::auth::create_preview_resource_ticket)
                .layer(DefaultBodyLimit::max(4 * 1024)),
        )
        // Sessions
        .route(
            "/sessions/import-codex-local",
            post(routes::sessions::import_local_codex_sessions),
        )
        .route("/sessions", post(routes::sessions::create_session))
        .route("/sessions", get(routes::sessions::list_sessions))
        .route(
            "/sessions/archived",
            get(routes::sessions::list_archived_sessions),
        )
        .route("/sessions/{id}/fork", post(routes::sessions::fork_session))
        .route(
            "/sessions/{id}/side-chats",
            get(routes::sessions::list_side_chats).post(routes::sessions::create_side_chat),
        )
        .route("/sessions/{id}", get(routes::sessions::get_session))
        .route("/sessions/{id}", delete(routes::sessions::delete_session))
        .route("/sessions/{id}", patch(routes::sessions::rename_session))
        .route(
            "/sessions/{id}/archived",
            patch(routes::sessions::set_session_archived),
        )
        .route(
            "/sessions/{id}/pinned",
            patch(routes::sessions::set_session_pinned),
        )
        .route(
            "/sessions/{id}/incognito",
            patch(routes::sessions::set_session_incognito),
        )
        .route(
            "/sessions/{id}/memory-policy",
            get(routes::sessions::get_session_memory_policy)
                .put(routes::sessions::set_session_memory_policy),
        )
        .route(
            "/sessions/{id}/working-dir",
            patch(routes::sessions::set_session_working_dir),
        )
        .route(
            "/sessions/{id}/agent",
            patch(routes::sessions::update_session_agent),
        )
        .route(
            "/sessions/{id}/model",
            patch(routes::sessions::set_session_model),
        )
        .route(
            "/sessions/{id}/temperature",
            patch(routes::sessions::set_session_temperature),
        )
        .route(
            "/sessions/{id}/reasoning-effort",
            patch(routes::sessions::set_session_reasoning_effort),
        )
        .route(
            "/chat/runtime-defaults",
            get(routes::sessions::get_chat_runtime_defaults),
        )
        .route(
            "/sessions/{id}/purge-if-incognito",
            post(routes::sessions::purge_session_if_incognito),
        )
        .route(
            "/sessions/{id}/messages",
            get(routes::sessions::get_session_messages),
        )
        .route(
            "/sessions/{id}/read",
            post(routes::sessions::mark_session_read),
        )
        .route(
            "/sessions/unread",
            get(routes::sessions::regular_unread_total),
        )
        .route(
            "/sessions/unread/next",
            get(routes::sessions::next_unread_session),
        )
        .route(
            "/sessions/read-batch",
            post(routes::sessions::mark_session_read_batch),
        )
        .route(
            "/sessions/read-all",
            post(routes::sessions::mark_all_sessions_read),
        )
        .route(
            "/sessions/{id}/compact",
            post(routes::sessions::compact_context_now),
        )
        .route(
            "/sessions/{id}/project",
            patch(routes::projects::move_session_to_project),
        )
        .route(
            "/sessions/{id}/awareness-config",
            get(routes::sessions::get_session_awareness_config),
        )
        .route(
            "/sessions/{id}/awareness-config",
            patch(routes::sessions::set_session_awareness_config),
        )
        .route(
            "/sessions/{id}/export",
            get(routes::sessions::export_session_http),
        )
        .route(
            "/sessions/{id}/files/by-path",
            get(routes::sessions::download_session_file_by_path),
        )
        .route(
            "/sessions/{id}/files/by-path-ticket",
            post(routes::sessions::create_session_file_ticket)
                .layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route(
            "/sessions/{id}/files/read",
            get(routes::sessions::read_session_file_by_path),
        )
        .route(
            "/sessions/{id}/files/extract",
            get(routes::sessions::extract_session_file_by_path),
        )
        .route(
            "/sessions/{id}/git-diff",
            get(routes::sessions::get_session_git_diff),
        )
        .route("/sessions/{id}/git", get(routes::git_control::snapshot))
        .route("/sessions/{id}/git/diff", get(routes::git_control::diff))
        .route(
            "/sessions/{id}/git/index",
            post(routes::git_control::mutate_index),
        )
        .route(
            "/sessions/{id}/git/branch/switch",
            post(routes::git_control::switch_branch),
        )
        .route(
            "/sessions/{id}/git/branch/create",
            post(routes::git_control::create_branch),
        )
        .route(
            "/sessions/{id}/git/commit",
            post(routes::git_control::commit),
        )
        .route("/sessions/{id}/git/push", post(routes::git_control::push))
        .route(
            "/sessions/{id}/git/pull-request",
            get(routes::git_control::pull_request_preflight)
                .post(routes::git_control::create_pull_request),
        )
        .route(
            "/sessions/{id}/git/pull-request/feedback",
            get(routes::git_control::pull_request_feedback),
        )
        .route(
            "/sessions/{id}/git/pull-request/auto-merge",
            post(routes::git_control::enable_pull_request_auto_merge),
        )
        .route(
            "/sessions/{id}/git/handoff",
            post(routes::git_control::handoff),
        )
        .route("/git-runs/{id}", get(routes::git_control::operation_run))
        .route(
            "/sessions/mention-candidates",
            get(routes::sessions::list_session_mention_candidates),
        )
        .route("/sessions/search", get(routes::sessions::search_sessions))
        // Projects
        .route("/projects", get(routes::projects::list_projects))
        .route("/projects", post(routes::projects::create_project))
        .route(
            "/projects/reorder",
            post(routes::projects::reorder_projects),
        )
        .route(
            "/projects/instructions/inspect",
            post(routes::projects::inspect_project_instructions_file),
        )
        .route("/projects/{id}", get(routes::projects::get_project))
        .route(
            "/projects/{id}/overview",
            get(routes::projects::get_project_overview),
        )
        .route("/projects/{id}", patch(routes::projects::update_project))
        .route("/projects/{id}", delete(routes::projects::delete_project))
        .route(
            "/projects/{id}/instructions",
            get(routes::projects::get_project_instructions)
                .put(routes::projects::save_project_instructions_file),
        )
        .route(
            "/projects/{id}/archive",
            post(routes::projects::archive_project),
        )
        .route(
            "/projects/{id}/sessions",
            get(routes::projects::list_project_sessions),
        )
        .route(
            "/projects/{id}/read",
            post(routes::projects::mark_project_sessions_read),
        )
        .route(
            "/projects/{id}/memories",
            get(routes::projects::list_project_memories),
        )
        .route(
            "/projects/{id}/memory-files",
            get(routes::projects::list_project_memory_files)
                .put(routes::projects::write_project_memory_file),
        )
        .route(
            "/projects/{id}/memory-files/rebuild-index",
            post(routes::projects::rebuild_project_memory_index),
        )
        .route(
            "/projects/{id}/memory-files/{file_name}",
            get(routes::projects::read_project_memory_file)
                .delete(routes::projects::delete_project_memory_file),
        )
        // ── Knowledge Base ──
        .route(
            "/knowledge",
            get(routes::knowledge::list_kbs).post(routes::knowledge::create_kb),
        )
        .route("/knowledge/search", get(routes::knowledge::kb_search))
        .route("/knowledge/attach", post(routes::knowledge::attach_kb))
        .route("/knowledge/detach", post(routes::knowledge::detach_kb))
        .route(
            "/knowledge/attachments",
            get(routes::knowledge::list_session_kbs),
        )
        .route(
            "/knowledge/project-attachments",
            get(routes::knowledge::list_project_kbs),
        )
        .route(
            "/knowledge/{kb_id}",
            get(routes::knowledge::get_kb)
                .patch(routes::knowledge::update_kb)
                .delete(routes::knowledge::delete_kb),
        )
        .route(
            "/knowledge/{kb_id}/reindex",
            post(routes::knowledge::reindex_kb),
        )
        .route(
            "/knowledge/{kb_id}/notes",
            get(routes::knowledge::list_kb_notes),
        )
        .route(
            "/knowledge/{kb_id}/note",
            get(routes::knowledge::kb_note_read)
                .put(routes::knowledge::kb_note_save)
                .delete(routes::knowledge::kb_note_delete),
        )
        .route(
            "/knowledge/{kb_id}/note/rename",
            post(routes::knowledge::kb_note_rename),
        )
        .route(
            "/knowledge/{kb_id}/note/reindex",
            post(routes::knowledge::reindex_note),
        )
        .route(
            "/knowledge/{kb_id}/dir/reindex",
            post(routes::knowledge::reindex_dir),
        )
        .route(
            "/knowledge/{kb_id}/sources",
            get(routes::knowledge::kb_source_list)
                .post(routes::knowledge::kb_source_import)
                .layer(DefaultBodyLimit::max(
                    (ha_knowledge::knowledge::MAX_MAX_BINARY_SOURCE_MB as usize * 1024 * 1024 * 4
                        / 3)
                        + 2 * 1024 * 1024,
                )),
        )
        .route(
            "/knowledge/{kb_id}/sources/browser",
            post(routes::knowledge::kb_source_import_browser),
        )
        .route(
            "/knowledge/{kb_id}/sources/session-attachment",
            post(routes::knowledge::kb_source_import_session_attachment),
        )
        .route(
            "/knowledge/{kb_id}/sources/batch",
            post(routes::knowledge::kb_source_import_batch).layer(DefaultBodyLimit::max(
                (ha_knowledge::knowledge::MAX_MAX_BINARY_SOURCE_MB as usize * 1024 * 1024 * 4 / 3
                    * 3)
                    + 4 * 1024 * 1024,
            )),
        )
        .route(
            "/knowledge/{kb_id}/sources/import-runs",
            get(routes::knowledge::kb_source_import_runs_list),
        )
        .route(
            "/knowledge/{kb_id}/sources/import-runs/{run_id}",
            get(routes::knowledge::kb_source_import_run_detail),
        )
        .route(
            "/knowledge/{kb_id}/sources/import-runs/{run_id}/retry-failed",
            post(routes::knowledge::kb_source_import_retry_failed),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/ocr-pages",
            get(routes::knowledge::kb_source_ocr_pages),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/ocr-retry",
            post(routes::knowledge::kb_source_ocr_retry),
        )
        .route(
            "/knowledge/{kb_id}/sources/similar",
            get(routes::knowledge::kb_source_similarity_groups),
        )
        .route(
            "/knowledge/{kb_id}/sources/similar/dismiss",
            post(routes::knowledge::kb_source_similarity_dismiss),
        )
        .route(
            "/knowledge/{kb_id}/sources/similar/resolve",
            post(routes::knowledge::kb_source_similarity_resolve),
        )
        .route(
            "/knowledge/{kb_id}/sources/sync-external-raw",
            post(routes::knowledge::kb_source_sync_external_raw),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/assets/{asset_kind}/link",
            get(routes::knowledge::kb_source_asset_link),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/assets/{asset_kind}",
            get(routes::knowledge::kb_source_asset_file),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}",
            get(routes::knowledge::kb_source_read).delete(routes::knowledge::kb_source_delete),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/refresh",
            post(routes::knowledge::kb_source_refresh),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/versions",
            get(routes::knowledge::kb_source_versions),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/diff",
            get(routes::knowledge::kb_source_diff),
        )
        .route(
            "/knowledge/{kb_id}/sources/{source_id}/reextract",
            post(routes::knowledge::kb_source_reextract),
        )
        .route(
            "/knowledge/{kb_id}/compile-runs",
            get(routes::knowledge::kb_compile_runs_list).post(routes::knowledge::kb_compile_start),
        )
        .route(
            "/knowledge/{kb_id}/compile-runs/{run_id}",
            get(routes::knowledge::kb_compile_status),
        )
        .route(
            "/knowledge/{kb_id}/compile-runs/{run_id}/cancel",
            post(routes::knowledge::kb_compile_run_cancel),
        )
        .route(
            "/knowledge/{kb_id}/compile-proposals",
            get(routes::knowledge::kb_compile_proposals_list),
        )
        .route(
            "/knowledge/{kb_id}/compile-proposals/{id}/approve",
            post(routes::knowledge::kb_compile_proposal_approve),
        )
        .route(
            "/knowledge/{kb_id}/compile-proposals/{id}/reject",
            post(routes::knowledge::kb_compile_proposal_reject),
        )
        .route(
            "/knowledge/{kb_id}/query-file",
            post(routes::knowledge::kb_query_file),
        )
        .route(
            "/knowledge/{kb_id}/schema-profile",
            get(routes::knowledge::kb_schema_profile),
        )
        .route(
            "/knowledge/{kb_id}/schema-issues",
            get(routes::knowledge::kb_schema_issues),
        )
        .route(
            "/knowledge/{kb_id}/note/source-refs",
            get(routes::knowledge::kb_note_source_refs),
        )
        .route(
            "/knowledge/{kb_id}/evidence/coverage",
            get(routes::knowledge::kb_evidence_coverage),
        )
        .route(
            "/knowledge/{kb_id}/evidence/sources/{source_id}/claims",
            get(routes::knowledge::kb_evidence_source_claims),
        )
        .route(
            "/knowledge/{kb_id}/evidence/rebuild",
            post(routes::knowledge::kb_evidence_rebuild),
        )
        .route(
            "/knowledge/agent/search",
            post(routes::knowledge::knowledge_agent_search),
        )
        .route(
            "/knowledge/agent/read",
            post(routes::knowledge::knowledge_agent_read),
        )
        .route(
            "/knowledge/agent/expand",
            post(routes::knowledge::knowledge_agent_expand),
        )
        .route(
            "/knowledge/agent/sources",
            post(routes::knowledge::knowledge_agent_sources),
        )
        .route(
            "/knowledge/agent/compile/propose",
            post(routes::knowledge::knowledge_agent_compile_propose),
        )
        .route(
            "/knowledge/{kb_id}/dirs",
            get(routes::knowledge::kb_list_dirs),
        )
        .route(
            "/knowledge/{kb_id}/tags",
            get(routes::knowledge::kb_list_tags),
        )
        .route(
            "/knowledge/referenceable-notes",
            post(routes::knowledge::list_referenceable_notes),
        )
        .route(
            "/knowledge/embedding",
            get(routes::knowledge::knowledge_embedding_get),
        )
        .route(
            "/knowledge/embedding/set-default",
            post(routes::knowledge::knowledge_embedding_set_default),
        )
        .route(
            "/knowledge/embedding/disable",
            post(routes::knowledge::knowledge_embedding_disable),
        )
        .route(
            "/knowledge/embedding/rebuild",
            post(routes::knowledge::knowledge_embedding_rebuild),
        )
        .route(
            "/knowledge/chunk",
            get(routes::knowledge::knowledge_chunk_get)
                .post(routes::knowledge::knowledge_chunk_set),
        )
        .route(
            "/knowledge/search-config",
            get(routes::knowledge::knowledge_search_config_get)
                .post(routes::knowledge::knowledge_search_config_set),
        )
        .route(
            "/knowledge/compile/config",
            get(routes::knowledge::knowledge_compile_config_get)
                .post(routes::knowledge::knowledge_compile_config_set),
        )
        .route(
            "/knowledge/vision/config",
            get(routes::knowledge::knowledge_vision_config_get)
                .post(routes::knowledge::knowledge_vision_config_set),
        )
        .route(
            "/knowledge/note-tools/config",
            get(routes::knowledge::note_tools_config_get)
                .post(routes::knowledge::note_tools_config_set),
        )
        .route(
            "/knowledge/ai/rewrite",
            post(routes::knowledge::kb_ai_rewrite),
        )
        .route(
            "/knowledge/rewrite/log",
            post(routes::knowledge::kb_rewrite_log),
        )
        .route(
            "/knowledge/maintenance/run",
            post(routes::knowledge::kb_maintenance_run),
        )
        .route(
            "/knowledge/maintenance/status",
            get(routes::knowledge::kb_maintenance_status),
        )
        .route(
            "/knowledge/maintenance/proposals/{id}/approve",
            post(routes::knowledge::kb_maintenance_approve),
        )
        .route(
            "/knowledge/maintenance/proposals/{id}/reject",
            post(routes::knowledge::kb_maintenance_reject),
        )
        .route(
            "/knowledge/{kb_id}/maintenance/proposals",
            get(routes::knowledge::kb_maintenance_list),
        )
        .route(
            "/knowledge/{kb_id}/maintenance/pending-count",
            get(routes::knowledge::kb_maintenance_pending_count),
        )
        .route(
            "/knowledge/{kb_id}/maintenance/reject-all",
            post(routes::knowledge::kb_maintenance_reject_all),
        )
        .route(
            "/knowledge/maintenance/config",
            get(routes::knowledge::kb_maintenance_config_get)
                .post(routes::knowledge::kb_maintenance_config_set),
        )
        .route(
            "/knowledge/passive-recall/config",
            get(routes::knowledge::kb_passive_recall_config_get)
                .post(routes::knowledge::kb_passive_recall_config_set),
        )
        .route(
            "/knowledge/media-retention/config",
            get(routes::knowledge::knowledge_media_retention_config_get)
                .post(routes::knowledge::knowledge_media_retention_config_set),
        )
        .route(
            "/knowledge/source-limits/config",
            get(routes::knowledge::knowledge_source_limits_config_get)
                .post(routes::knowledge::knowledge_source_limits_config_set),
        )
        .route(
            "/knowledge/sprite/observe",
            post(routes::knowledge::kb_sprite_observe),
        )
        .route(
            "/knowledge/sprite/config",
            get(routes::knowledge::sprite_config_get).post(routes::knowledge::sprite_config_set),
        )
        .route(
            "/knowledge/{kb_id}/dir",
            post(routes::knowledge::kb_mkdir).delete(routes::knowledge::kb_delete_dir),
        )
        .route(
            "/knowledge/{kb_id}/dir/rename",
            post(routes::knowledge::kb_rename_dir),
        )
        .route(
            "/knowledge/{kb_id}/backlinks",
            get(routes::knowledge::kb_backlinks),
        )
        .route(
            "/knowledge/{kb_id}/broken-links",
            get(routes::knowledge::kb_broken_links),
        )
        .route(
            "/knowledge/{kb_id}/orphans",
            get(routes::knowledge::kb_orphans),
        )
        .route("/knowledge/{kb_id}/graph", get(routes::knowledge::kb_graph))
        .route(
            "/knowledge/{kb_id}/graph/layout",
            get(routes::knowledge::kb_graph_layout_get)
                .post(routes::knowledge::kb_graph_layout_save),
        )
        .route(
            "/knowledge/{kb_id}/chat/thread",
            get(routes::knowledge::kb_chat_thread_get),
        )
        .route(
            "/knowledge/{kb_id}/chat/threads",
            get(routes::knowledge::kb_chat_threads_list),
        )
        .route(
            "/knowledge/{kb_id}/note/resolve",
            get(routes::knowledge::kb_note_read_ref),
        )
        .route(
            "/knowledge/{kb_id}/files/read",
            get(routes::knowledge::kb_file_read),
        )
        .route(
            "/knowledge/{kb_id}/files/extract",
            get(routes::knowledge::kb_file_extract),
        )
        .route(
            "/knowledge/{kb_id}/files/raw",
            get(routes::knowledge::kb_file_raw),
        )
        .route(
            "/sessions/{id}/messages/around",
            get(routes::sessions::get_session_messages_around),
        )
        .route(
            "/sessions/{id}/messages/before",
            get(routes::sessions::get_session_messages_before),
        )
        .route(
            "/sessions/{id}/messages/after",
            get(routes::sessions::get_session_messages_after),
        )
        .route(
            "/sessions/{id}/messages/search",
            get(routes::sessions::search_session_messages),
        )
        .route(
            "/sessions/{id}/artifacts",
            get(routes::sessions::get_session_artifacts),
        )
        .route(
            "/sessions/{id}/background-jobs",
            get(routes::sessions::list_session_background_jobs),
        )
        .route(
            "/background-jobs/{job_id}",
            get(routes::sessions::get_background_job),
        )
        .route(
            "/sessions/{id}/environment",
            get(routes::sessions::get_session_environment),
        )
        .route(
            "/sessions/{id}/stream-state",
            get(routes::sessions::get_session_stream_state),
        )
        .route(
            "/sessions/{id}/stream-snapshot",
            get(routes::sessions::get_session_stream_snapshot),
        )
        // Chat
        .route("/chat", post(routes::chat::chat))
        .route("/chat/ui", post(routes::chat::ui_chat))
        .route("/chat/turns/{turn_id}", get(routes::chat::get_chat_turn))
        .route(
            "/eval/model/trials/{trial_id}",
            get(routes::chat::model_eval_trial_telemetry),
        )
        .route(
            "/eval/model/trials/{trial_id}/cleanup",
            post(routes::chat::cleanup_model_eval_trial),
        )
        .route(
            "/eval/model/trials/{trial_id}/finish",
            post(routes::chat::finish_model_eval_trial),
        )
        .route(
            "/chat/turn-message",
            post(routes::chat::queue_turn_user_message)
                .patch(routes::chat::update_queued_turn_user_message),
        )
        .route(
            "/chat/turn-message/{session_id}",
            get(routes::chat::list_queued_turn_user_messages),
        )
        .route(
            "/chat/turn-message/{session_id}/{request_id}",
            delete(routes::chat::delete_queued_turn_user_message),
        )
        .route(
            "/chat/turn-message/insert",
            post(routes::chat::insert_queued_turn_user_message),
        )
        .route(
            "/chat/turn-message/cancel",
            post(routes::chat::cancel_queued_turn_user_message),
        )
        .route("/chat/stop", post(routes::chat::stop_chat))
        .route("/chat/continue", post(routes::chat::continue_chat))
        .route(
            "/chat/recovery/control",
            post(routes::chat::control_model_recovery),
        )
        .route(
            "/chat/approvals/pending",
            get(routes::chat::list_pending_approvals),
        )
        .route(
            "/sessions/{sessionId}/tasks",
            get(routes::tasks::list_session_tasks).post(routes::tasks::create_session_task),
        )
        .route(
            "/tasks/{id}/status",
            patch(routes::tasks::update_task_status),
        )
        .route("/tasks/{id}", delete(routes::tasks::delete_task))
        .route(
            "/runtime-tasks/cancel",
            post(routes::runtime_tasks::cancel_runtime_task),
        )
        .route(
            "/chat/permission-mode",
            post(routes::chat::set_permission_mode),
        )
        .route("/chat/sandbox-mode", post(routes::chat::set_sandbox_mode))
        .route(
            "/chat/approval/{request_id}",
            post(routes::chat::respond_to_approval),
        )
        .route(
            "/chat/approval",
            post(routes::chat::respond_to_approval_body),
        )
        .route(
            "/chat/attachment",
            post(routes::chat::save_attachment).layer(DefaultBodyLimit::max(
                ha_core::attachments::LEGACY_MAX_CHAT_ATTACHMENT_BYTES + 1024 * 1024,
            )),
        )
        .route(
            "/chat/attachment-stage",
            post(routes::chat::stage_chat_attachment).layer(DefaultBodyLimit::max(
                ha_core::attachments::LEGACY_MAX_CHAT_ATTACHMENT_BYTES + 1024 * 1024,
            )),
        )
        .route(
            "/chat/attachment-stage/{upload_id}",
            delete(routes::chat::discard_chat_attachment_upload),
        )
        .route("/file-uploads", post(routes::file_upload::start))
        .route(
            "/file-uploads/{upload_id}",
            get(routes::file_upload::status).delete(routes::file_upload::discard),
        )
        .route(
            "/file-uploads/{upload_id}/chunk",
            axum::routing::put(routes::file_upload::chunk).layer(DefaultBodyLimit::max(
                ha_core::file_upload::FILE_UPLOAD_CHUNK_BYTES,
            )),
        )
        .route(
            "/file-uploads/{upload_id}/complete",
            post(routes::file_upload::complete),
        )
        // Desktop pet control plane.  The library/import/activity APIs remain
        // useful in server mode; native overlay operations fail explicitly.
        .route("/pets", get(routes::pet::list))
        .route(
            "/pets/config",
            get(routes::pet::get_config).put(routes::pet::save_config),
        )
        .route("/pets/enabled", post(routes::pet::set_enabled))
        .route("/pets/activate", post(routes::pet::activate))
        .route("/pets/asset", get(routes::pet::asset_descriptor))
        .route("/pets/sprite", get(routes::pet::sprite))
        .route("/pets/codex-candidates", get(routes::pet::codex_candidates))
        .route(
            "/pets/codex-candidates/{candidate_id}/thumbnail",
            get(routes::pet::candidate_thumbnail),
        )
        .route("/pets/import/preview", post(routes::pet::import_preview))
        .route(
            "/pets/import/preview/cancel",
            post(routes::pet::cancel_import_preview),
        )
        .route(
            "/pets/import/previews/{preview_token}/thumbnail",
            get(routes::pet::preview_thumbnail),
        )
        .route("/pets/create/preview", post(routes::pet::create_preview))
        .route("/pets/upgrade-v2", post(routes::pet::upgrade_v2))
        .route("/pets/import/commit", post(routes::pet::import_commit))
        .route("/pets/delete", post(routes::pet::delete))
        .route("/pets/restore", post(routes::pet::restore))
        .route("/pets/export", post(routes::pet::export))
        .route("/pets/activity", get(routes::pet::activity))
        .route(
            "/pets/install-link/pending",
            get(routes::pet::pending_install_link),
        )
        .route(
            "/pets/window/bounds",
            post(routes::pet::overlay_unsupported),
        )
        .route("/pets/window/sync", post(routes::pet::overlay_unsupported))
        .route("/pets/focus-target", post(routes::pet::overlay_unsupported))
        // Attachment download (serves session-scoped files under
        // ~/.hope-agent/attachments/{session_id}/) — the logical URL
        // form emitted in `__MEDIA_ITEMS__` events.
        .route(
            "/attachments/{session_id}/{filename}",
            get(routes::attachments::download),
        )
        .route(
            "/attachments/{session_id}/{filename}/extract",
            get(routes::attachments::extract),
        )
        // Avatar download + upload — serves and persists files under
        // `~/.hope-agent/avatars/{filename}`. Used by agent / user-profile
        // avatar UI in HTTP mode where Tauri's `convertFileSrc` /
        // `@tauri-apps/plugin-dialog` aren't available.
        .route("/avatars/{filename}", get(routes::avatars::download))
        .route(
            "/avatars",
            post(routes::avatars::upload).layer(DefaultBodyLimit::max(11 * 1024 * 1024)),
        )
        // Generated-image download — serves historic `~/.hope-agent/image_generate/*.png`
        // referenced by legacy `mediaUrls` absolute-path rows. Used by
        // `ToolMediaPreview` in HTTP mode.
        .route(
            "/generated-images/{filename}",
            get(routes::generated_images::download),
        )
        .route("/chat/system-prompt", get(routes::chat::get_system_prompt))
        .route("/system-prompt", post(routes::chat::get_system_prompt_post))
        .route("/chat/tools", get(routes::chat::list_tools))
        .route(
            "/chat/capability-mentions",
            get(routes::chat::list_capability_mentions),
        )
        // Providers
        .route("/providers", get(routes::providers::list_providers))
        .route("/providers", post(routes::providers::add_provider))
        .route("/providers/{id}", put(routes::providers::update_provider))
        .route(
            "/providers/{id}",
            delete(routes::providers::delete_provider),
        )
        .route("/providers/test", post(routes::providers::test_provider))
        .route(
            "/providers/discover-models",
            post(routes::providers::discover_provider_models),
        )
        .route("/providers/test-model", post(routes::providers::test_model))
        .route("/providers/has-any", get(routes::providers::has_providers))
        .route(
            "/providers/active-model",
            get(routes::providers::get_active_model),
        )
        .route(
            "/providers/active-model",
            put(routes::providers::set_active_model),
        )
        // MCP (Model Context Protocol) servers
        .route("/mcp/servers", get(routes::mcp::list_servers))
        .route("/mcp/servers", post(routes::mcp::add_server))
        .route("/mcp/servers/reorder", post(routes::mcp::reorder_servers))
        .route("/mcp/servers/{id}", put(routes::mcp::update_server))
        .route("/mcp/servers/{id}", delete(routes::mcp::remove_server))
        .route(
            "/mcp/servers/{id}/status",
            get(routes::mcp::get_server_status),
        )
        .route("/mcp/servers/{id}/test", post(routes::mcp::test_connection))
        .route(
            "/mcp/servers/{id}/reconnect",
            post(routes::mcp::reconnect_server),
        )
        .route(
            "/mcp/servers/{id}/oauth/start",
            post(routes::mcp::start_oauth),
        )
        .route(
            "/mcp/servers/{id}/oauth/sign-out",
            post(routes::mcp::sign_out),
        )
        .route("/mcp/servers/{id}/tools", get(routes::mcp::list_tools))
        .route("/mcp/servers/{id}/logs", get(routes::mcp::get_recent_logs))
        .route(
            "/mcp/import/claude-desktop",
            post(routes::mcp::import_claude_desktop_config),
        )
        .route("/mcp/global", get(routes::mcp::get_global_settings))
        .route("/mcp/global", put(routes::mcp::update_global_settings))
        // Models (aliases under /api/models/*)
        .route("/models", get(routes::models::list_available_models))
        .route("/models/active", get(routes::models::get_active_model))
        .route("/models/active", post(routes::models::set_active_model))
        .route("/models/fallback", get(routes::models::get_fallback_models))
        .route(
            "/models/fallback",
            post(routes::models::set_fallback_models),
        )
        .route(
            "/models/vision",
            get(routes::models::get_vision_model).put(routes::models::set_vision_model),
        )
        .route(
            "/models/automation",
            get(routes::models::get_automation_model_chain)
                .put(routes::models::set_automation_model_chain),
        )
        .route(
            "/models/reasoning-effort",
            post(routes::models::set_reasoning_effort),
        )
        .route(
            "/models/global-reasoning-effort",
            get(routes::models::get_global_reasoning_effort)
                .post(routes::models::set_global_reasoning_effort),
        )
        .route(
            "/models/settings",
            get(routes::models::get_current_settings),
        )
        .route(
            "/models/temperature",
            get(routes::models::get_global_temperature),
        )
        .route(
            "/models/temperature",
            post(routes::models::set_global_temperature),
        )
        // Memory
        .route("/memory", post(routes::memory::add_memory))
        .route("/memory", get(routes::memory::list_memories))
        .route("/claims/schema", get(routes::memory::claim_schema_metadata))
        .route("/claims", get(routes::memory::list_claims))
        .route("/claims/page", get(routes::memory::list_claims_page))
        .route(
            "/claims/conflict-summaries",
            post(routes::memory::claim_conflict_summaries),
        )
        .route(
            "/claims/evidence-summaries",
            post(routes::memory::claim_evidence_summaries),
        )
        .route(
            "/claims/review-summaries",
            post(routes::memory::claim_review_summaries),
        )
        .route("/claims/{id}/graph", get(routes::memory::claim_graph))
        .route(
            "/claims/{id}/conflicts",
            get(routes::memory::claim_conflicts),
        )
        .route(
            "/claims/{id}/conflict-details",
            get(routes::memory::claim_conflict_details),
        )
        .route("/claims/{id}", get(routes::memory::get_claim))
        .route("/claims/{id}", patch(routes::memory::update_claim))
        .route("/claims/{id}/forget", post(routes::memory::forget_claim))
        .route("/memory/history", get(routes::memory::memory_history))
        .route(
            "/memory/history/page",
            get(routes::memory::memory_history_page),
        )
        .route("/memory/audit/page", get(routes::memory::memory_audit_page))
        .route("/memory/{id}", get(routes::memory::get_memory))
        .route("/memory/{id}", put(routes::memory::update_memory))
        .route("/memory/{id}", delete(routes::memory::delete_memory))
        .route("/memory/search", post(routes::memory::search_memories))
        .route(
            "/memory/backfill/plan",
            get(routes::memory::memory_backfill_plan),
        )
        .route(
            "/memory/backfill/apply",
            post(routes::memory::memory_backfill_apply),
        )
        .route("/memory/count", get(routes::memory::memory_count))
        .route("/memory/stats", get(routes::memory::memory_stats))
        .route("/memory/health", get(routes::memory::memory_health))
        .route("/memory/repair", post(routes::memory::memory_repair))
        .route(
            "/memory/db-snapshot/restore-preview",
            post(routes::memory::memory_db_snapshot_restore_preview),
        )
        .route(
            "/memory/db-snapshot/restore",
            post(routes::memory::memory_db_snapshot_restore),
        )
        .route("/memory/episodes", post(routes::memory::add_episode))
        .route(
            "/memory/episodes/page",
            post(routes::memory::list_episodes_page),
        )
        .route("/memory/episodes/{id}", get(routes::memory::get_episode))
        .route(
            "/memory/episodes/{id}",
            patch(routes::memory::update_episode),
        )
        .route(
            "/memory/episodes/{id}/archive",
            post(routes::memory::archive_episode),
        )
        .route(
            "/memory/episodes/{id}/restore",
            post(routes::memory::restore_episode),
        )
        .route(
            "/memory/episodes/{id}/promote-procedure",
            post(routes::memory::promote_episode_to_procedure),
        )
        .route("/memory/procedures", post(routes::memory::add_procedure))
        .route(
            "/memory/procedures/page",
            post(routes::memory::list_procedures_page),
        )
        .route(
            "/memory/procedures/{id}",
            get(routes::memory::get_procedure),
        )
        .route(
            "/memory/procedures/{id}",
            patch(routes::memory::update_procedure),
        )
        .route(
            "/memory/procedures/{id}/archive",
            post(routes::memory::archive_procedure),
        )
        .route(
            "/memory/procedures/{id}/restore",
            post(routes::memory::restore_procedure),
        )
        .route(
            "/memory/experience/history/page",
            post(routes::memory::experience_history_page),
        )
        .route(
            "/memory/import-from-ai-prompt",
            get(routes::memory::import_from_ai_prompt),
        )
        .route("/memory/{id}/pin", post(routes::memory::toggle_pin))
        .route("/memory/delete-batch", post(routes::memory::delete_batch))
        .route("/memory/reembed", post(routes::memory::reembed))
        .route("/memory/reembed-start", post(routes::memory::reembed_start))
        .route("/memory/export", post(routes::memory::export_memory))
        .route(
            "/memory/backup/export",
            post(routes::memory::export_memory_backup),
        )
        .route(
            "/memory/backup/export-archive",
            post(routes::memory::export_memory_backup_archive),
        )
        .route(
            "/memory/backup/export-encrypted",
            post(routes::memory::export_encrypted_memory_backup),
        )
        .route(
            "/memory/backup/preview",
            post(routes::memory::preview_memory_backup)
                .layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/memory/backup/preview-archive",
            post(routes::memory::preview_memory_backup_archive)
                .layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route(
            "/memory/backup/restore-legacy",
            post(routes::memory::restore_legacy_memory_backup)
                .layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/memory/backup/restore-legacy-archive",
            post(routes::memory::restore_legacy_memory_backup_archive)
                .layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route(
            "/memory/backup/restore-structured",
            post(routes::memory::restore_structured_memory_backup)
                .layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/memory/backup/restore-structured-archive",
            post(routes::memory::restore_structured_memory_backup_archive)
                .layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route(
            "/memory/import",
            post(routes::memory::import_memory).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/memory/import/preview",
            post(routes::memory::preview_import_memory)
                .layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route("/memory/find-similar", post(routes::memory::find_similar))
        .route(
            "/memory/global-md",
            get(routes::memory::get_global_memory_md),
        )
        .route(
            "/memory/global-md",
            put(routes::memory::save_global_memory_md),
        )
        .route(
            "/memory/core",
            get(routes::memory::core_memory_get).put(routes::memory::core_memory_save),
        )
        .route("/memory/core/stats", get(routes::memory::core_memory_stats))
        .route(
            "/memory/core/conflict",
            get(routes::memory::core_memory_conflict_get)
                .post(routes::memory::core_memory_conflict_resolve),
        )
        .route(
            "/memory/core/topics",
            get(routes::memory::core_memory_topic_list),
        )
        .route(
            "/memory/core/topic",
            get(routes::memory::core_memory_topic_read)
                .put(routes::memory::core_memory_topic_write)
                .delete(routes::memory::core_memory_topic_delete),
        )
        .route(
            "/memory/core/topics/search",
            post(routes::memory::core_memory_topic_search),
        )
        .route(
            "/memory/core/topics/rebuild",
            post(routes::memory::core_memory_rebuild_index),
        )
        .route(
            "/memory/core/reload-session",
            post(routes::memory::core_memory_reload_session),
        )
        .route(
            "/memory/core/promote",
            post(routes::memory::core_memory_promote),
        )
        .route("/memory/pending", get(routes::memory::pending_memory_list))
        .route(
            "/memory/pending/approve",
            post(routes::memory::pending_memory_approve),
        )
        .route(
            "/memory/pending/reject",
            post(routes::memory::pending_memory_reject),
        )
        // Local Ollama embedding assistant
        .route(
            "/local-embedding/models",
            get(routes::local_embedding::list_models),
        )
        // Local model background jobs
        .route(
            "/local-model-jobs",
            get(routes::local_model_jobs::list_jobs),
        )
        .route(
            "/local-model-jobs/chat-model",
            post(routes::local_model_jobs::start_chat_model),
        )
        .route(
            "/local-model-jobs/embedding",
            post(routes::local_model_jobs::start_embedding),
        )
        .route(
            "/local-model-jobs/ollama-install",
            post(routes::local_model_jobs::start_ollama_install),
        )
        .route(
            "/local-model-jobs/ollama-pull",
            post(routes::local_model_jobs::start_ollama_pull),
        )
        .route(
            "/local-model-jobs/ollama-preload",
            post(routes::local_model_jobs::start_ollama_preload),
        )
        .route(
            "/local-model-jobs/{id}",
            get(routes::local_model_jobs::get_job).delete(routes::local_model_jobs::clear_job),
        )
        .route(
            "/local-model-jobs/{id}/logs",
            get(routes::local_model_jobs::get_logs),
        )
        .route(
            "/local-model-jobs/{id}/cancel",
            post(routes::local_model_jobs::cancel_job),
        )
        .route(
            "/local-model-jobs/{id}/pause",
            post(routes::local_model_jobs::pause_job),
        )
        .route(
            "/local-model-jobs/{id}/retry",
            post(routes::local_model_jobs::retry_job),
        )
        .route(
            "/local-model/alert/dismiss-temporary",
            post(routes::local_model_alerts::dismiss_temporary),
        )
        .route(
            "/local-model/alert/silence-session",
            post(routes::local_model_alerts::silence_session),
        )
        .route(
            "/local-model/auto-maintenance",
            get(routes::local_model_alerts::get_auto_maintenance)
                .put(routes::local_model_alerts::set_auto_maintenance),
        )
        .route(
            "/local-model/auto-maintenance/disable",
            post(routes::local_model_alerts::disable),
        )
        .route(
            "/local-model/auto-maintenance/trigger",
            post(routes::local_model_alerts::trigger),
        )
        // Config
        .route("/config/user", get(routes::config::get_user_config))
        .route("/config/user", put(routes::config::save_user_config))
        .route(
            "/config/reset-section",
            post(routes::config::reset_settings_section),
        )
        .route(
            "/config/default-agent",
            get(routes::config::get_default_agent_id),
        )
        .route(
            "/config/default-agent",
            put(routes::config::set_default_agent_id),
        )
        .route(
            "/config/web-search",
            get(routes::config::get_web_search_config),
        )
        .route(
            "/config/web-search",
            put(routes::config::save_web_search_config),
        )
        .route(
            "/config/issue-reporting",
            get(routes::config::get_issue_reporting_config),
        )
        .route(
            "/config/issue-reporting",
            put(routes::config::save_issue_reporting_config),
        )
        .route(
            "/config/issue-reporting/token",
            put(routes::config::save_issue_reporting_token),
        )
        .route(
            "/config/issue-reporting/test",
            post(routes::config::test_issue_reporting_connection),
        )
        .route("/config/proxy", get(routes::config::get_proxy_config))
        .route("/config/proxy", put(routes::config::save_proxy_config))
        .route(
            "/config/proxy/test",
            post(routes::config::test_proxy_config),
        )
        .route("/config/compact", get(routes::config::get_compact_config))
        .route("/config/compact", put(routes::config::save_compact_config))
        .route("/config/hooks", get(routes::config::get_hooks_config))
        .route("/config/hooks", put(routes::config::save_hooks_config))
        .route(
            "/config/session-title",
            get(routes::config::get_session_title_config),
        )
        .route(
            "/config/session-title",
            put(routes::config::save_session_title_config),
        )
        .route(
            "/config/awareness",
            get(routes::config::get_awareness_config),
        )
        .route(
            "/config/awareness",
            put(routes::config::save_awareness_config),
        )
        .route("/config/recap", get(routes::config::get_recap_config))
        .route("/config/recap", put(routes::config::save_recap_config))
        .route(
            "/config/recall-summary",
            get(routes::config::get_recall_summary_config)
                .put(routes::config::save_recall_summary_config),
        )
        .route("/config/dreaming", get(routes::config::get_dreaming_config))
        .route(
            "/config/dreaming",
            put(routes::config::save_dreaming_config),
        )
        .route(
            "/config/async-tools",
            get(routes::config::get_async_tools_config),
        )
        .route(
            "/config/async-tools",
            put(routes::config::save_async_tools_config),
        )
        .route("/config/cron", get(routes::config::get_cron_config))
        .route("/config/cron", put(routes::config::save_cron_config))
        .route(
            "/config/deferred-tools",
            get(routes::config::get_deferred_tools_config),
        )
        .route(
            "/config/deferred-tools",
            put(routes::config::save_deferred_tools_config),
        )
        .route(
            "/config/memory-runtime",
            get(routes::config::get_memory_runtime_config)
                .put(routes::config::save_memory_runtime_config),
        )
        .route(
            "/config/memory-core-budget-status",
            get(routes::config::get_memory_core_budget_status),
        )
        .route(
            "/config/memory-selection",
            get(routes::config::get_memory_selection_config),
        )
        .route(
            "/config/memory-selection",
            put(routes::config::save_memory_selection_config),
        )
        .route(
            "/config/memory-budget",
            get(routes::config::get_memory_budget_config),
        )
        .route(
            "/config/memory-budget",
            put(routes::config::save_memory_budget_config),
        )
        .route(
            "/config/external-memory-providers",
            get(routes::config::get_external_memory_providers_config),
        )
        .route(
            "/config/external-memory-providers/preflight",
            get(routes::config::get_external_memory_providers_preflight),
        )
        .route(
            "/config/external-memory-providers/sync",
            post(routes::config::run_external_memory_provider_sync),
        )
        .route(
            "/config/external-memory-providers/{provider_id}/test",
            post(routes::config::test_external_memory_provider_connection),
        )
        .route(
            "/config/external-memory-providers/{provider_id}/credentials",
            get(routes::config::get_external_memory_provider_credential_status)
                .put(routes::config::save_external_memory_provider_credentials)
                .delete(routes::config::clear_external_memory_provider_credentials),
        )
        .route(
            "/config/external-memory-providers",
            put(routes::config::save_external_memory_providers_config),
        )
        .route(
            "/config/notification",
            get(routes::config::get_notification_config),
        )
        .route(
            "/config/notification",
            put(routes::config::save_notification_config),
        )
        .route(
            "/config/auto-update",
            get(routes::config::get_auto_update_config),
        )
        .route(
            "/config/auto-update",
            put(routes::config::set_auto_update_config),
        )
        .route(
            "/config/startup-notification",
            get(routes::config::get_startup_notification_config),
        )
        .route(
            "/config/startup-notification",
            put(routes::config::save_startup_notification_config),
        )
        .route(
            "/config/tool-timeout",
            get(routes::config::get_tool_timeout),
        )
        .route(
            "/config/tool-timeout",
            post(routes::config::set_tool_timeout),
        )
        .route(
            "/config/timeout-policy",
            get(routes::config::get_timeout_policy_config),
        )
        .route(
            "/config/timeout-policy",
            put(routes::config::save_timeout_policy_config),
        )
        .route(
            "/config/approval-timeout",
            get(routes::config::get_approval_timeout),
        )
        .route(
            "/config/approval-timeout-enabled",
            get(routes::config::get_approval_timeout_enabled),
        )
        .route(
            "/config/approval-timeout",
            post(routes::config::set_approval_timeout),
        )
        .route(
            "/config/approval-timeout-enabled",
            post(routes::config::set_approval_timeout_enabled),
        )
        .route(
            "/config/approval-timeout-action",
            get(routes::config::get_approval_timeout_action),
        )
        .route(
            "/config/approval-timeout-action",
            post(routes::config::set_approval_timeout_action),
        )
        .route(
            "/config/unattended-approval-action",
            get(routes::config::get_unattended_approval_action),
        )
        .route(
            "/config/unattended-approval-action",
            post(routes::config::set_unattended_approval_action),
        )
        .route(
            "/config/tool-result-threshold",
            get(routes::config::get_tool_result_disk_threshold),
        )
        .route(
            "/config/tool-result-threshold",
            post(routes::config::set_tool_result_disk_threshold),
        )
        .route("/config/tool-limits", get(routes::config::get_tool_limits))
        .route("/config/tool-limits", post(routes::config::set_tool_limits))
        .route(
            "/config/plan-subagent",
            get(routes::config::get_plan_subagent),
        )
        .route(
            "/config/plan-subagent",
            post(routes::config::set_plan_subagent),
        )
        .route(
            "/config/ask-user-question-timeout",
            get(routes::config::get_ask_user_question_timeout),
        )
        .route(
            "/config/ask-user-question-timeout-enabled",
            get(routes::config::get_ask_user_question_timeout_enabled),
        )
        .route(
            "/config/ask-user-question-timeout",
            post(routes::config::set_ask_user_question_timeout),
        )
        .route(
            "/config/ask-user-question-timeout-enabled",
            post(routes::config::set_ask_user_question_timeout_enabled),
        )
        .route("/config/server", get(routes::config::get_server_config))
        .route("/config/server", put(routes::config::save_server_config))
        // Config — memory
        .route(
            "/config/embedding",
            get(routes::config::get_embedding_config),
        )
        .route(
            "/config/embedding",
            put(routes::config::save_embedding_config),
        )
        .route(
            "/config/embedding/presets",
            get(routes::config::get_embedding_presets),
        )
        .route(
            "/config/embedding-models",
            get(routes::config::embedding_model_config_list)
                .put(routes::config::embedding_model_config_save),
        )
        .route(
            "/config/embedding-models/templates",
            get(routes::config::embedding_model_config_templates),
        )
        .route(
            "/config/embedding-models/delete",
            post(routes::config::embedding_model_config_delete),
        )
        .route(
            "/config/embedding-models/test",
            post(routes::config::embedding_model_config_test),
        )
        .route(
            "/config/memory-embedding",
            get(routes::config::memory_embedding_get),
        )
        .route(
            "/config/memory-embedding/default",
            post(routes::config::memory_embedding_set_default),
        )
        .route(
            "/config/memory-embedding/disable",
            post(routes::config::memory_embedding_disable),
        )
        .route(
            "/config/embedding-cache",
            get(routes::config::get_embedding_cache_config),
        )
        .route(
            "/config/embedding-cache",
            put(routes::config::save_embedding_cache_config),
        )
        .route("/config/dedup", get(routes::config::get_dedup_config))
        .route("/config/dedup", put(routes::config::save_dedup_config))
        .route(
            "/config/hybrid-search",
            get(routes::config::get_hybrid_search_config),
        )
        .route(
            "/config/hybrid-search",
            put(routes::config::save_hybrid_search_config),
        )
        .route("/config/mmr", get(routes::config::get_mmr_config))
        .route("/config/mmr", put(routes::config::save_mmr_config))
        .route(
            "/config/multimodal",
            get(routes::config::get_multimodal_config),
        )
        .route(
            "/config/multimodal",
            put(routes::config::save_multimodal_config),
        )
        .route(
            "/config/temporal-decay",
            get(routes::config::get_temporal_decay_config),
        )
        .route(
            "/config/temporal-decay",
            put(routes::config::save_temporal_decay_config),
        )
        .route("/config/extract", get(routes::config::get_extract_config))
        .route("/config/extract", put(routes::config::save_extract_config))
        // Config — tools
        .route(
            "/config/web-fetch",
            get(routes::config::get_web_fetch_config),
        )
        .route(
            "/config/web-fetch",
            put(routes::config::save_web_fetch_config),
        )
        .route("/config/ssrf", get(routes::config::get_ssrf_config))
        .route("/config/ssrf", put(routes::config::save_ssrf_config))
        .route(
            "/config/filesystem",
            get(routes::config::get_filesystem_config)
                .put(routes::config::save_filesystem_config)
                .patch(routes::config::patch_filesystem_config),
        )
        .route(
            "/config/media-gen",
            get(routes::config::get_media_gen_config),
        )
        .route(
            "/config/media-gen/providers",
            post(routes::config::add_media_provider),
        )
        .route(
            "/config/media-gen/providers/reorder",
            put(routes::config::reorder_media_providers),
        )
        .route(
            "/config/media-gen/providers/{id}",
            put(routes::config::update_media_provider)
                .delete(routes::config::delete_media_provider),
        )
        .route(
            "/config/media-gen/chains/{function}",
            put(routes::config::set_media_default_chain),
        )
        .route(
            "/config/media-gen/defaults",
            put(routes::config::update_media_gen_defaults),
        )
        .route(
            "/config/media-gen/templates",
            get(routes::config::get_media_provider_templates),
        )
        .route(
            "/config/media-gen/voices",
            get(routes::config::list_media_voices),
        )
        .route(
            "/config/media-gen/test",
            post(routes::config::test_media_provider),
        )
        .route(
            "/config/media-gen/overview",
            get(routes::config::get_media_gen_overview),
        )
        .route("/config/canvas", get(routes::config::get_canvas_config))
        .route("/config/canvas", put(routes::config::save_canvas_config))
        .route("/config/design", get(routes::config::get_design_config))
        .route("/config/design", put(routes::config::save_design_config))
        .route("/config/sandbox", get(routes::config::get_sandbox_config))
        .route("/config/sandbox", put(routes::config::set_sandbox_config))
        .route(
            "/config/sandbox/status",
            get(routes::config::get_sandbox_status),
        )
        // Config — shortcuts
        .route(
            "/config/shortcuts",
            get(routes::config::get_shortcut_config),
        )
        .route(
            "/config/shortcuts",
            put(routes::config::save_shortcut_config),
        )
        .route(
            "/config/shortcuts/pause",
            post(routes::config::set_shortcuts_paused),
        )
        // Config — quick prompts
        .route(
            "/config/quick-prompts",
            get(routes::config::get_quick_prompt_config).post(routes::config::add_quick_prompt),
        )
        // Config — theme / language / UI
        .route("/config/theme", get(routes::config::get_theme))
        .route("/config/theme", post(routes::config::set_theme))
        .route(
            "/config/enhanced-focus-indicators",
            get(routes::config::get_enhanced_focus_indicators),
        )
        .route(
            "/config/enhanced-focus-indicators",
            post(routes::config::set_enhanced_focus_indicators),
        )
        .route(
            "/config/window-theme",
            post(routes::config::set_window_theme),
        )
        .route("/config/language", get(routes::config::get_language))
        .route("/config/language", post(routes::config::set_language))
        .route(
            "/config/ui-effects",
            get(routes::config::get_ui_effects_enabled),
        )
        .route(
            "/config/ui-effects",
            post(routes::config::set_ui_effects_enabled),
        )
        .route(
            "/config/prevent-sleep",
            get(routes::config::get_prevent_sleep_enabled),
        )
        .route(
            "/config/prevent-sleep",
            post(routes::config::set_prevent_sleep_enabled),
        )
        .route(
            "/config/sidebar-display-mode",
            get(routes::config::get_sidebar_display_mode),
        )
        .route(
            "/config/sidebar-display-mode",
            post(routes::config::set_sidebar_display_mode),
        )
        .route(
            "/config/tool-call-narration",
            get(routes::config::get_tool_call_narration_enabled),
        )
        .route(
            "/config/tool-call-narration",
            post(routes::config::set_tool_call_narration_enabled),
        )
        .route(
            "/config/autostart",
            get(routes::config::get_autostart_enabled),
        )
        .route(
            "/config/autostart",
            post(routes::config::set_autostart_enabled),
        )
        // Agents
        .route("/agents", get(routes::agents::list_agents))
        .route("/agents/all", get(routes::agents::list_all_agents))
        .route("/agents/reorder", post(routes::agents::reorder_agents))
        .route("/agents/template", get(routes::agents::get_agent_template))
        .route("/agents/initialize", post(routes::agents::initialize_agent))
        .route(
            "/agents/openclaw/scan",
            get(routes::agents::scan_openclaw_agents),
        )
        .route(
            "/agents/openclaw/import",
            post(routes::agents::import_openclaw_agents),
        )
        .route(
            "/agents/openclaw/scan-full",
            get(routes::agents::scan_openclaw_full),
        )
        .route(
            "/agents/openclaw/import-full",
            post(routes::agents::import_openclaw_full),
        )
        .route("/agents/{id}", get(routes::agents::get_agent))
        .route("/agents/{id}", put(routes::agents::save_agent))
        .route(
            "/agents/{id}/model-defaults",
            patch(routes::agents::patch_agent_model_defaults),
        )
        .route(
            "/agents/{id}/delete-preview",
            get(routes::agents::preview_agent_delete),
        )
        .route(
            "/agents/{id}/enabled",
            patch(routes::agents::set_agent_enabled),
        )
        .route("/agents/{id}", delete(routes::agents::delete_agent))
        .route(
            "/agents/{id}/markdown",
            get(routes::agents::get_agent_markdown),
        )
        .route(
            "/agents/{id}/markdown",
            put(routes::agents::save_agent_markdown),
        )
        .route(
            "/agents/{id}/persona/render-soul-md",
            axum::routing::post(routes::agents::render_persona_to_soul_md),
        )
        .route(
            "/agents/{id}/memory-md",
            get(routes::agents::get_agent_memory_md),
        )
        .route(
            "/agents/{id}/memory-md",
            put(routes::agents::save_agent_memory_md),
        )
        // Cron
        .route("/cron/jobs", get(routes::cron::list_jobs))
        .route("/cron/jobs", post(routes::cron::create_job))
        .route("/cron/preflight", post(routes::cron::preflight))
        .route("/cron/jobs/{id}", get(routes::cron::get_job))
        .route(
            "/cron/jobs/{id}/snapshot",
            get(routes::cron::get_job_snapshot),
        )
        .route("/cron/jobs/{id}", put(routes::cron::update_job))
        .route("/cron/jobs/{id}", delete(routes::cron::delete_job))
        .route("/cron/jobs/{id}/toggle", post(routes::cron::toggle_job))
        .route("/cron/jobs/{id}/run", post(routes::cron::run_now))
        .route(
            "/cron/runs/{run_log_id}/cancel",
            post(routes::cron::cancel_run),
        )
        .route("/cron/jobs/{id}/logs", get(routes::cron::get_run_logs))
        .route(
            "/cron/jobs-referencing-account/{account_id}",
            get(routes::cron::jobs_referencing_account),
        )
        .route("/cron/calendar", get(routes::cron::get_calendar_events))
        .route("/cron/timeline", get(routes::cron::run_timeline))
        .route("/cron/unread", get(routes::cron::unread_total))
        .route("/cron/read-all", post(routes::cron::mark_all_read))
        .route("/cron/workspaces", get(routes::cron::workspace_resources))
        .route(
            "/cron/runs/{run_log_id}/workspace",
            get(routes::cron::workspace_resource_for_run),
        )
        .route(
            "/cron/jobs/{id}/workspace/takeover",
            post(routes::cron::workspace_takeover),
        )
        .route(
            "/cron/jobs/{id}/workspace/return",
            post(routes::cron::workspace_return),
        )
        .route(
            "/cron/runs/{run_log_id}/workspace/discard",
            post(routes::cron::workspace_discard_run),
        )
        .route(
            "/cron/jobs/{id}/workspace/discard",
            post(routes::cron::workspace_discard_task),
        )
        // Dreaming (offline memory consolidation, Phase B3)
        .route("/dreaming/run", post(routes::dreaming::run_now))
        .route("/dreaming/resolver", post(routes::dreaming::run_resolver))
        .route(
            "/dreaming/resolver/preflight",
            get(routes::dreaming::resolver_preflight),
        )
        .route("/dreaming/profile/run", post(routes::dreaming::run_profile))
        .route(
            "/dreaming/profile",
            get(routes::dreaming::list_profile_snapshots),
        )
        .route("/dreaming/diaries", get(routes::dreaming::list_diaries))
        .route(
            "/dreaming/diaries/{filename}",
            get(routes::dreaming::read_diary),
        )
        .route("/dreaming/status", get(routes::dreaming::status))
        .route("/dreaming/last-report", get(routes::dreaming::last_report))
        .route("/dreaming/idle-status", get(routes::dreaming::idle_status))
        .route("/dreaming/decisions", get(routes::dreaming::list_decisions))
        .route(
            "/dreaming/decisions/page",
            get(routes::dreaming::list_decisions_page),
        )
        .route("/dreaming/runs", get(routes::dreaming::list_runs))
        .route("/dreaming/runs/{id}", get(routes::dreaming::get_run))
        .route(
            "/dreaming/evidence/quote",
            get(routes::dreaming::evidence_quote),
        )
        .route(
            "/cron/validate",
            post(routes::config::validate_cron_expression),
        )
        // Onboarding wizard
        .route("/onboarding/state", get(routes::onboarding::get_state))
        .route("/onboarding/draft", post(routes::onboarding::save_draft))
        .route(
            "/onboarding/complete",
            post(routes::onboarding::mark_completed),
        )
        .route("/onboarding/skip", post(routes::onboarding::mark_skipped))
        .route("/onboarding/reset", post(routes::onboarding::reset))
        .route(
            "/onboarding/language",
            post(routes::onboarding::apply_language),
        )
        .route(
            "/onboarding/profile",
            post(routes::onboarding::apply_profile),
        )
        .route(
            "/onboarding/personality-preset",
            post(routes::onboarding::apply_personality_preset),
        )
        .route("/onboarding/safety", post(routes::onboarding::apply_safety))
        .route("/onboarding/skills", post(routes::onboarding::apply_skills))
        .route("/onboarding/server", post(routes::onboarding::apply_server))
        .route(
            "/server/generate-api-key",
            post(routes::onboarding::generate_api_key),
        )
        .route("/server/local-ips", get(routes::onboarding::list_local_ips))
        // Dashboard
        .route("/dashboard/overview", post(routes::dashboard::overview))
        .route(
            "/dashboard/token-usage",
            post(routes::dashboard::token_usage),
        )
        .route("/dashboard/tool-usage", post(routes::dashboard::tool_usage))
        .route("/dashboard/sessions", post(routes::dashboard::sessions))
        .route("/dashboard/errors", post(routes::dashboard::errors))
        .route("/dashboard/tasks", post(routes::dashboard::tasks))
        .route(
            "/dashboard/control-plane",
            post(routes::dashboard::control_plane),
        )
        .route(
            "/dashboard/system-metrics",
            get(routes::dashboard::system_metrics),
        )
        .route(
            "/dashboard/session-list",
            post(routes::dashboard::session_list),
        )
        .route(
            "/dashboard/message-list",
            post(routes::dashboard::message_list),
        )
        .route(
            "/dashboard/tool-call-list",
            post(routes::dashboard::tool_call_list),
        )
        .route("/dashboard/error-list", post(routes::dashboard::error_list))
        .route("/dashboard/agent-list", post(routes::dashboard::agent_list))
        .route(
            "/dashboard/overview-delta",
            post(routes::dashboard::overview_delta),
        )
        .route("/dashboard/insights", post(routes::dashboard::insights))
        .route(
            "/dashboard/learning/overview",
            post(routes::dashboard::learning_overview),
        )
        .route(
            "/dashboard/learning/timeline",
            post(routes::dashboard::learning_timeline),
        )
        .route(
            "/dashboard/learning/top-skills",
            post(routes::dashboard::top_skills),
        )
        .route(
            "/dashboard/learning/recall-stats",
            post(routes::dashboard::recall_stats),
        )
        .route(
            "/dashboard/learning/coding-improvement",
            post(routes::dashboard::coding_improvement),
        )
        .route("/dashboard/plan-stats", post(routes::dashboard::plan_stats))
        .route(
            "/dashboard/local-model-usage",
            post(routes::dashboard::local_model_usage),
        )
        // Evaluation Center. History is available in server mode; real-model
        // execution stays disabled unless a future owner runtime is explicitly
        // configured, so HTTP can never silently reuse the desktop profile.
        .route("/evaluation/readiness", get(routes::evaluation::readiness))
        .route("/evaluation/catalog", get(routes::evaluation::catalog))
        .route(
            "/evaluation/model-options",
            get(routes::evaluation::model_options),
        )
        .route("/evaluation/history", post(routes::evaluation::history))
        .route(
            "/evaluation/experiments/{experiment_id}",
            get(routes::evaluation::experiment),
        )
        .route(
            "/evaluation/preview",
            post(routes::evaluation::remote_run_disabled),
        )
        .route(
            "/evaluation/start",
            post(routes::evaluation::remote_run_disabled),
        )
        .route(
            "/evaluation/cancel",
            post(routes::evaluation::remote_run_disabled),
        )
        .route(
            "/evaluation/retry",
            post(routes::evaluation::remote_run_disabled),
        )
        .route("/evaluation/compare", post(routes::evaluation::compare))
        .route("/evaluation/trends", post(routes::evaluation::trends))
        .route(
            "/evaluation/experiments/{experiment_id}/campaigns/{campaign_id}/trials/{trial_id}",
            get(routes::evaluation::trial),
        )
        .route(
            "/evaluation/pin",
            post(routes::evaluation::remote_run_disabled),
        )
        .route(
            "/evaluation/baselines",
            post(routes::evaluation::remote_run_disabled).put(routes::evaluation::list_baselines),
        )
        .route(
            "/evaluation/baselines/{baseline_id}",
            delete(routes::evaluation::remote_run_disabled),
        )
        .route(
            "/evaluation/annotations",
            post(routes::evaluation::remote_run_disabled),
        )
        .route(
            "/evaluation/experiments/{experiment_id}/annotations",
            get(routes::evaluation::list_annotations),
        )
        .route(
            "/evaluation/import",
            post(routes::evaluation::remote_run_disabled),
        )
        .route(
            "/evaluation/import-unverified",
            post(routes::evaluation::remote_run_disabled),
        )
        .route(
            "/evaluation/export",
            post(routes::evaluation::remote_run_disabled),
        )
        // Recap
        .route("/recap/generate", post(routes::recap::generate))
        .route("/recap/reports", post(routes::recap::list_reports))
        .route("/recap/reports/{id}", get(routes::recap::get_report))
        .route("/recap/reports/{id}", delete(routes::recap::delete_report))
        .route(
            "/recap/reports/{id}/export",
            post(routes::recap::export_html),
        )
        // Plan Mode
        .route("/plan/{sid}/mode", get(routes::plan::get_plan_mode))
        .route("/plan/{sid}/mode", post(routes::plan::set_plan_mode))
        .route(
            "/sessions/{sid}/execution-mode",
            get(routes::execution_mode::get_execution_mode),
        )
        .route(
            "/sessions/{sid}/execution-mode",
            post(routes::execution_mode::set_execution_mode),
        )
        .route(
            "/sessions/{sid}/workflow-mode",
            get(routes::execution_mode::get_workflow_mode),
        )
        .route(
            "/sessions/{sid}/workflow-mode",
            post(routes::execution_mode::set_workflow_mode),
        )
        .route(
            "/personal-assistant/unread",
            get(routes::personal_assistant::get_personal_assistant_unread),
        )
        .route(
            "/personal-assistant/profile",
            get(routes::personal_assistant::get_personal_assistant_profile)
                .put(routes::personal_assistant::update_personal_assistant_profile),
        )
        .route(
            "/personal-assistant/report-style",
            get(routes::personal_assistant::get_personal_assistant_report_style)
                .put(routes::personal_assistant::update_personal_assistant_report_style),
        )
        .route(
            "/personal-assistant/home",
            post(routes::personal_assistant::ensure_personal_assistant_home),
        )
        .route(
            "/personal-assistant/im/status",
            get(routes::personal_assistant_im::personal_assistant_im_status),
        )
        .route(
            "/personal-assistant/im/connection",
            post(routes::personal_assistant_im::personal_assistant_im_configure)
                .delete(routes::personal_assistant_im::personal_assistant_im_remove_connection),
        )
        .route(
            "/personal-assistant/im/wechat/login",
            post(routes::personal_assistant_im::personal_assistant_im_wechat_login),
        )
        .route(
            "/personal-assistant/im/pairing/code",
            post(routes::personal_assistant_im::personal_assistant_im_begin_pairing),
        )
        .route(
            "/personal-assistant/im/pairing/confirm",
            post(routes::personal_assistant_im::personal_assistant_im_confirm_pairing),
        )
        .route(
            "/personal-assistant/im/pairing",
            axum::routing::delete(
                routes::personal_assistant_im::personal_assistant_im_revoke_pairing,
            ),
        )
        .route(
            "/personal-assistant/im/grants",
            post(routes::personal_assistant_im::personal_assistant_im_set_grant),
        )
        .route(
            "/personal-assistant/im/grants/{sessionId}",
            axum::routing::delete(
                routes::personal_assistant_im::personal_assistant_im_revoke_grant,
            ),
        )
        .route(
            "/personal-assistant/im/notifications",
            post(routes::personal_assistant_im::personal_assistant_im_set_notifications_paused),
        )
        .route(
            "/chat/notification-ownership",
            post(routes::assistant_research::get_execution_notification_ownership),
        )
        .route(
            "/personal-assistant/attention",
            get(routes::assistant_research::get_personal_assistant_attention),
        )
        .route(
            "/personal-assistant/presence",
            post(routes::assistant_research::set_personal_assistant_presence),
        )
        .route(
            "/personal-assistant/attention/desktop/claim",
            post(routes::assistant_research::claim_personal_assistant_desktop_notice),
        )
        .route(
            "/personal-assistant/attention/desktop/{id}/finish",
            post(routes::assistant_research::finish_personal_assistant_desktop_notice),
        )
        .route(
            "/personal-assistant/sources/{id}/im-disclosure",
            put(routes::assistant_research::set_personal_assistant_source_im_disclosure),
        )
        .route(
            "/personal-assistant/policy",
            get(routes::assistant_research::get_personal_assistant_policy)
                .put(routes::assistant_research::set_personal_assistant_policy),
        )
        .route(
            "/personal-assistant/sources",
            get(routes::assistant_research::list_personal_assistant_sources)
                .post(routes::assistant_research::add_personal_assistant_source),
        )
        .route(
            "/personal-assistant/sources/{id}",
            delete(routes::assistant_research::revoke_personal_assistant_source),
        )
        .route(
            "/personal-assistant/sources/{id}/check",
            post(routes::assistant_research::check_personal_assistant_source),
        )
        .route(
            "/personal-assistant/findings",
            get(routes::assistant_research::list_personal_assistant_findings),
        )
        .route(
            "/personal-assistant/findings/{id}/view",
            post(routes::assistant_research::view_personal_assistant_finding),
        )
        .route(
            "/personal-assistant/findings/{id}/ask",
            post(routes::assistant_research::ask_personal_assistant_finding),
        )
        .route(
            "/personal-assistant/research-activity",
            get(routes::assistant_research::personal_assistant_research_activity),
        )
        .route(
            "/personal-assistant/items",
            get(routes::personal_assistant::list_personal_assistant_items),
        )
        .route(
            "/personal-assistant/updates",
            get(routes::personal_assistant::list_personal_assistant_updates),
        )
        .route(
            "/personal-assistant/updates/{id}/view",
            post(routes::personal_assistant::view_personal_assistant_update),
        )
        .route(
            "/personal-assistant/items/{id}/stop",
            post(routes::personal_assistant::stop_personal_assistant_item),
        )
        .route(
            "/personal-assistant/items/{id}/report-style",
            axum::routing::put(
                routes::personal_assistant::update_personal_assistant_item_report_style,
            ),
        )
        .route(
            "/personal-assistant/items/{id}/reschedule",
            post(routes::personal_assistant::reschedule_personal_assistant_check),
        )
        .route(
            "/personal-assistant/items/{id}/continue",
            post(routes::personal_assistant::continue_personal_assistant_item),
        )
        .route(
            "/personal-assistant/requests",
            get(routes::personal_assistant::list_personal_assistant_requests),
        )
        .route(
            "/personal-assistant/requests/{id}/cancel",
            post(routes::personal_assistant::cancel_personal_assistant_request),
        )
        .route(
            "/personal-assistant/watches",
            get(routes::personal_assistant::personal_assistant_inbox),
        )
        .route(
            "/personal-assistant/watches/{sid}/{gid}",
            post(routes::personal_assistant::watch_personal_goal)
                .delete(routes::personal_assistant::unwatch_personal_goal),
        )
        .route(
            "/sessions/{sid}/goal",
            get(routes::goal::get_active_goal).post(routes::goal::create_goal),
        )
        .route(
            "/sessions/{sid}/goal/latest",
            get(routes::goal::get_latest_goal),
        )
        .route(
            "/sessions/{sid}/activity",
            get(routes::goal::get_autonomy_activity),
        )
        .route(
            "/sessions/{sid}/goal/watchdog",
            get(routes::goal::list_goal_watchdog_findings),
        )
        .route(
            "/goals/{id}",
            get(routes::goal::get_goal).patch(routes::goal::update_goal),
        )
        .route("/goals/{id}/pause", post(routes::goal::pause_goal))
        .route("/goals/{id}/resume", post(routes::goal::resume_goal))
        .route("/goals/{id}/clear", post(routes::goal::clear_goal))
        .route("/goals/{id}/evaluate", post(routes::goal::evaluate_goal))
        .route("/goals/{id}/close", post(routes::goal::close_goal))
        .route(
            "/goals/{id}/follow-ups",
            post(routes::goal::append_goal_follow_up),
        )
        .route(
            "/sessions/{sid}/loops",
            get(routes::loop_control::list_loop_schedules)
                .post(routes::loop_control::create_loop_schedule),
        )
        .route(
            "/sessions/{sid}/loops/watchdog",
            get(routes::loop_control::list_loop_watchdog_findings),
        )
        .route("/loops/{id}", get(routes::loop_control::get_loop_schedule))
        .route(
            "/loops/{id}/pause",
            post(routes::loop_control::pause_loop_schedule),
        )
        .route(
            "/loops/{id}/resume",
            post(routes::loop_control::resume_loop_schedule),
        )
        .route(
            "/loops/{id}/stop",
            post(routes::loop_control::stop_loop_schedule),
        )
        .route(
            "/loops/{id}/run-now",
            post(routes::loop_control::run_loop_schedule_now),
        )
        .route(
            "/loops/{id}/policy",
            patch(routes::loop_control::update_loop_schedule_policy),
        )
        .route("/plan/{sid}/content", get(routes::plan::get_plan_content))
        .route("/plan/{sid}/content", put(routes::plan::save_plan_content))
        .route(
            "/ask_user/respond",
            post(routes::plan::respond_ask_user_question),
        )
        .route(
            "/ask_user/owner-question",
            post(routes::plan::create_owner_ask_user_question),
        )
        .route(
            "/plan/{sid}/pending-ask-user",
            get(routes::plan::get_pending_ask_user_group),
        )
        .route("/plan/{sid}/versions", get(routes::plan::get_plan_versions))
        .route(
            "/plan/version/load",
            post(routes::plan::load_plan_version_content),
        )
        .route(
            "/plan/{sid}/version/restore",
            post(routes::plan::restore_plan_version),
        )
        .route("/plan/{sid}/rollback", post(routes::plan::plan_rollback))
        .route(
            "/plan/{sid}/checkpoint",
            get(routes::plan::get_plan_checkpoint),
        )
        .route(
            "/plan/{sid}/file-path",
            get(routes::plan::get_plan_file_path),
        )
        .route(
            "/plan/{sid}/cancel",
            post(routes::plan::cancel_plan_subagent),
        )
        .route("/plan/list", post(routes::plan::list_plans))
        .route(
            "/plan/resolve-mention",
            post(routes::plan::resolve_plan_mention),
        )
        // Managed worktrees (Phase 3 durable isolation / handoff)
        .route(
            "/sessions/{sid}/worktrees",
            get(routes::worktree::list_managed_worktrees)
                .post(routes::worktree::create_managed_worktree),
        )
        .route(
            "/worktrees/{id}",
            get(routes::worktree::get_managed_worktree),
        )
        .route(
            "/project-bootstrap/{id}",
            get(routes::worktree::get_project_bootstrap_run),
        )
        .route(
            "/project-bootstrap/{id}/cancel",
            post(routes::worktree::cancel_project_bootstrap),
        )
        .route(
            "/worktrees/{id}/archive",
            post(routes::worktree::archive_managed_worktree),
        )
        .route(
            "/worktrees/{id}/restore",
            post(routes::worktree::restore_managed_worktree),
        )
        .route(
            "/worktrees/{id}/handoff",
            post(routes::worktree::handoff_managed_worktree),
        )
        // LSP diagnostics and semantic navigation snapshots (Phase 3.2)
        .route(
            "/sessions/{sid}/lsp/status",
            get(routes::lsp::get_lsp_status),
        )
        .route(
            "/sessions/{sid}/lsp/diagnostics",
            get(routes::lsp::get_lsp_diagnostics),
        )
        // Context Retrieval v2 (Phase 3.5 task-aware context ranking)
        .route(
            "/sessions/{sid}/context-retrieval",
            get(routes::context_retrieval::get_context_retrieval),
        )
        // IDE / ACP context envelope (Phase 3.10)
        .route(
            "/sessions/{sid}/ide-context",
            get(routes::ide_context::get_session_ide_context)
                .put(routes::ide_context::save_session_ide_context)
                .delete(routes::ide_context::clear_session_ide_context),
        )
        // Review Engine (Phase 3.3 durable local code review)
        .route(
            "/sessions/{sid}/review-runs",
            get(routes::review::list_review_runs).post(routes::review::run_code_review),
        )
        .route("/review-runs/{id}", get(routes::review::get_review_run))
        .route(
            "/review-findings/{id}/status",
            post(routes::review::update_review_finding_status),
        )
        // Coding Eval task-level runner (Phase 5.1)
        .route(
            "/coding-eval/task-fixtures/run",
            post(routes::coding_eval::run_coding_task_eval_fixture),
        )
        .route(
            "/coding-eval/gold-tasks",
            get(routes::coding_eval::list_coding_eval_gold_tasks),
        )
        .route(
            "/coding-eval/gold-tasks/run",
            post(routes::coding_eval::run_coding_eval_gold_task_pack),
        )
        .route(
            "/coding-eval/strategy-effects/evaluate",
            post(routes::coding_eval::evaluate_coding_eval_strategy_effect),
        )
        // Coding trend report, improvement proposals, distillation, and promotion loop (Phase 3.11-4.4)
        .route(
            "/sessions/{sid}/coding-trend",
            get(routes::coding_improvement::get_coding_trend_report),
        )
        .route(
            "/sessions/{sid}/coding-improvement/proposals",
            get(routes::coding_improvement::list_coding_improvement_proposals)
                .post(routes::coding_improvement::generate_coding_improvement_proposals),
        )
        .route(
            "/sessions/{sid}/coding-improvement/distill",
            post(routes::coding_improvement::distill_coding_improvement_proposals),
        )
        .route(
            "/coding-improvement/proposals/{id}/status",
            post(routes::coding_improvement::update_coding_improvement_proposal_status),
        )
        .route(
            "/coding-improvement/proposals/{id}/action-preview",
            get(routes::coding_improvement::preview_coding_improvement_proposal_action),
        )
        .route(
            "/coding-improvement/proposals/{id}/apply",
            post(routes::coding_improvement::apply_coding_improvement_proposal),
        )
        .route(
            "/coding-improvement/proposals/{id}/promotion-preview",
            get(routes::coding_improvement::preview_coding_improvement_proposal_promotion),
        )
        .route(
            "/coding-improvement/proposals/{id}/promote",
            post(routes::coding_improvement::promote_coding_improvement_proposal),
        )
        .route(
            "/coding-improvement/eval-runs",
            post(routes::coding_improvement::record_coding_eval_run),
        )
        .route(
            "/coding-improvement/release-gate/evaluate",
            post(routes::coding_improvement::evaluate_coding_eval_release_gate),
        )
        .route(
            "/coding-improvement/generalization/evaluate",
            post(routes::coding_improvement::evaluate_coding_learning_generalization),
        )
        .route(
            "/coding-benchmark/center",
            post(routes::coding_improvement::get_coding_benchmark_center),
        )
        .route(
            "/coding-benchmark/campaigns",
            post(routes::coding_improvement::list_coding_benchmark_campaigns),
        )
        .route(
            "/coding-benchmark/campaigns/create",
            post(routes::coding_improvement::create_coding_benchmark_campaign),
        )
        .route(
            "/coding-benchmark/campaigns/run",
            post(routes::coding_improvement::run_coding_benchmark_campaign),
        )
        .route(
            "/coding-benchmark/campaigns/{id}",
            get(routes::coding_improvement::get_coding_benchmark_campaign),
        )
        .route(
            "/coding-benchmark/campaigns/{id}/cancel",
            post(routes::coding_improvement::cancel_coding_benchmark_campaign),
        )
        .route(
            "/coding-benchmark/leaderboard",
            post(routes::coding_improvement::get_benchmark_leaderboard),
        )
        .route(
            "/coding-benchmark/compare",
            post(routes::coding_improvement::compare_benchmark_models),
        )
        .route(
            "/coding-benchmark/corpus/import",
            post(routes::coding_improvement::import_benchmark_task_pack),
        )
        .route(
            "/coding-benchmark/corpus/packs",
            post(routes::coding_improvement::list_benchmark_task_packs),
        )
        .route(
            "/coding-benchmark/corpus/packs/{pack_id}/{version}",
            get(routes::coding_improvement::get_benchmark_task_pack),
        )
        .route(
            "/coding-benchmark/corpus/packs/status",
            post(routes::coding_improvement::update_benchmark_task_pack_status),
        )
        .route(
            "/coding-benchmark/corpus/packs/validate",
            post(routes::coding_improvement::validate_benchmark_task_pack),
        )
        .route(
            "/coding-benchmark/corpus/health",
            post(routes::coding_improvement::get_benchmark_corpus_health),
        )
        .route(
            "/coding-benchmark/reports/generate",
            post(routes::coding_improvement::generate_benchmark_report),
        )
        .route(
            "/coding-benchmark/reports",
            post(routes::coding_improvement::list_benchmark_reports),
        )
        .route(
            "/coding-benchmark/reports/{reportId}",
            get(routes::coding_improvement::get_benchmark_report),
        )
        .route(
            "/coding-benchmark/reports/release-evidence",
            post(routes::coding_improvement::mark_benchmark_report_release_evidence),
        )
        .route(
            "/coding-benchmark/continuous-gate/evaluate",
            post(routes::coding_improvement::evaluate_continuous_benchmark_gate),
        )
        .route(
            "/coding-benchmark/backlog/materialize",
            post(routes::coding_improvement::materialize_benchmark_backlog),
        )
        .route(
            "/coding-benchmark/backlog",
            post(routes::coding_improvement::list_benchmark_backlog),
        )
        .route(
            "/coding-benchmark/backlog/status",
            post(routes::coding_improvement::update_benchmark_backlog_status),
        )
        .route(
            "/domain-workflows/templates",
            post(routes::domain_workflow::list_domain_workflow_templates),
        )
        .route(
            "/domain-workflows/templates/save",
            post(routes::domain_workflow::save_domain_workflow_template),
        )
        .route(
            "/domain-workflows/preview",
            post(routes::domain_workflow::preview_domain_workflow),
        )
        .route(
            "/domain-evidence/record",
            post(routes::domain_workflow::record_domain_evidence),
        )
        .route(
            "/domain-evidence",
            post(routes::domain_workflow::list_domain_evidence),
        )
        .route(
            "/domain-artifact-export-guard/evaluate",
            post(routes::domain_workflow::evaluate_domain_artifact_export_guard),
        )
        .route(
            "/domain-connector-action-guard/evaluate",
            post(routes::domain_workflow::evaluate_domain_connector_action_guard),
        )
        .route(
            "/domain-connector-e2e-gate/evaluate",
            post(routes::domain_workflow::evaluate_domain_connector_e2e_gate),
        )
        .route(
            "/domain-eval/tasks",
            post(routes::domain_eval::list_domain_eval_tasks),
        )
        .route(
            "/domain-eval/runs/run",
            post(routes::domain_eval::run_domain_eval_task),
        )
        .route(
            "/domain-eval/fixtures/run",
            post(routes::domain_eval::run_domain_eval_fixture),
        )
        .route(
            "/domain-eval/cases/import",
            post(routes::domain_eval::import_domain_eval_case),
        )
        .route(
            "/domain-eval/calibrations/record",
            post(routes::domain_eval::record_domain_eval_calibration),
        )
        .route(
            "/domain-eval/calibrations",
            post(routes::domain_eval::list_domain_eval_calibrations),
        )
        .route(
            "/domain-eval/runs",
            post(routes::domain_eval::list_domain_eval_runs),
        )
        .route(
            "/domain-eval/fixture-runs",
            post(routes::domain_eval::list_domain_eval_fixture_runs),
        )
        .route(
            "/domain-eval/campaigns/create",
            post(routes::domain_eval::create_domain_eval_campaign),
        )
        .route(
            "/domain-eval/campaigns",
            post(routes::domain_eval::list_domain_eval_campaigns),
        )
        .route(
            "/domain-eval/campaigns/run",
            post(routes::domain_eval::run_domain_eval_campaign),
        )
        .route(
            "/domain-eval/campaigns/leaderboard",
            post(routes::domain_eval::get_domain_eval_campaign_leaderboard),
        )
        .route(
            "/domain-eval/campaigns/{campaign_id}",
            get(routes::domain_eval::get_domain_eval_campaign),
        )
        .route(
            "/domain-eval/campaigns/{campaign_id}/cancel",
            post(routes::domain_eval::cancel_domain_eval_campaign),
        )
        .route(
            "/domain-quality-gate/evaluate",
            post(routes::domain_eval::evaluate_domain_quality_gate),
        )
        .route(
            "/domain-readiness-gate/evaluate",
            post(routes::domain_eval::evaluate_domain_readiness_gate),
        )
        .route(
            "/domain-operational-gate/evaluate",
            post(routes::domain_eval::evaluate_domain_operational_gate),
        )
        .route(
            "/domain-soak-report/generate",
            post(routes::domain_eval::generate_domain_soak_report),
        )
        .route(
            "/sessions/{sid}/domain-quality-runs",
            get(routes::domain_quality::list_domain_quality_runs),
        )
        .route(
            "/domain-quality-runs/run",
            post(routes::domain_quality::run_domain_quality),
        )
        .route(
            "/domain-quality-runs/{id}",
            get(routes::domain_quality::get_domain_quality_run),
        )
        // Smart verification selector (Phase 3.4)
        .route(
            "/sessions/{sid}/verification-runs",
            get(routes::verification::list_verification_runs),
        )
        .route(
            "/sessions/{sid}/verification-runs/plan",
            post(routes::verification::plan_smart_verification),
        )
        .route(
            "/sessions/{sid}/verification-runs/run",
            post(routes::verification::run_smart_verification),
        )
        .route(
            "/verification-runs/{id}",
            get(routes::verification::get_verification_run),
        )
        // Workflow runs (Phase 2 durable coding workflows)
        .route(
            "/sessions/{sid}/workflow-runs",
            get(routes::workflow::list_workflow_runs).post(routes::workflow::create_workflow_run),
        )
        .route(
            "/sessions/{sid}/workflow-runs/watchdog",
            get(routes::workflow::list_workflow_watchdog_findings),
        )
        .route(
            "/sessions/{sid}/workflow-runs/preview",
            post(routes::workflow::preview_workflow_script),
        )
        .route(
            "/workflow-templates",
            post(routes::workflow::list_saved_workflow_templates),
        )
        .route(
            "/workflow-templates/save",
            post(routes::workflow::save_workflow_template_from_run),
        )
        .route(
            "/workflow-templates/run",
            post(routes::workflow::create_workflow_run_from_template),
        )
        .route(
            "/workflow-runs/{id}",
            get(routes::workflow::get_workflow_run),
        )
        .route(
            "/workflow-runs/{id}/run",
            post(routes::workflow::run_workflow_run),
        )
        .route(
            "/workflow-runs/{id}/pause",
            post(routes::workflow::pause_workflow_run),
        )
        .route(
            "/workflow-runs/{id}/resume",
            post(routes::workflow::resume_workflow_run),
        )
        .route(
            "/workflow-runs/{id}/approve",
            post(routes::workflow::approve_workflow_run),
        )
        .route(
            "/workflow-runs/{id}/cancel",
            post(routes::workflow::cancel_workflow_run),
        )
        // Logging
        .route("/logs/query", post(routes::logging::query_logs))
        .route("/logs/stats", get(routes::logging::get_log_stats))
        .route("/logs/clear", post(routes::logging::clear_logs))
        .route("/logs/config", get(routes::logging::get_log_config))
        .route("/logs/config", put(routes::logging::save_log_config))
        .route("/logs/files", get(routes::logging::list_log_files))
        .route("/logs/file", get(routes::logging::read_log_file))
        .route("/logs/file-path", get(routes::logging::get_log_file_path))
        .route("/logs/frontend", post(routes::logging::frontend_log))
        .route(
            "/logs/frontend-batch",
            post(routes::logging::frontend_log_batch),
        )
        .route("/logs/export", post(routes::logging::export_logs))
        // Built-in user manual (Help Center)
        .route("/manual/bundle", get(routes::manual::get_bundle))
        .route("/manual/search", get(routes::manual::search))
        // Skills
        .route("/skills", get(routes::skills::list_skills))
        .route(
            "/skills/mentionable",
            get(routes::skills::list_mentionable_skills),
        )
        .route(
            "/skills/env-check",
            get(routes::skills::get_skill_env_check),
        )
        .route(
            "/skills/env-check",
            put(routes::skills::set_skill_env_check),
        )
        .route(
            "/skills/env-status",
            get(routes::skills::get_skills_env_status),
        )
        .route("/skills/status", get(routes::skills::get_skills_status))
        .route("/skills/drafts", get(routes::skills::list_draft_skills))
        .route(
            "/skills/review/run",
            post(routes::skills::trigger_skill_review_now),
        )
        .route(
            "/skills/{name}/activate",
            post(routes::skills::activate_draft_skill),
        )
        .route(
            "/skills/{name}/draft",
            delete(routes::skills::discard_draft_skill),
        )
        .route(
            "/skills/auto-review/promotion",
            get(routes::skills::get_auto_review_promotion)
                .put(routes::skills::set_auto_review_promotion),
        )
        .route(
            "/skills/auto-review/enabled",
            get(routes::skills::get_auto_review_enabled)
                .put(routes::skills::set_auto_review_enabled),
        )
        .route(
            "/skills/auto-review/config",
            get(routes::skills::get_auto_review_config)
                .patch(routes::skills::set_auto_review_config),
        )
        .route(
            "/skills/auto-review/config/reset",
            post(routes::skills::reset_auto_review_config),
        )
        .route(
            "/skills/auto-review/recent-rejects",
            get(routes::skills::get_auto_review_recent_rejects),
        )
        .route(
            "/skills/curator/run",
            post(routes::skills::run_skills_curator_now),
        )
        .route(
            "/skills/curator/apply",
            post(routes::skills::apply_skills_curator_merge),
        )
        .route(
            "/skills/extra-dirs",
            get(routes::skills::get_extra_skills_dirs),
        )
        .route(
            "/skills/extra-dirs",
            post(routes::skills::add_extra_skills_dir),
        )
        .route(
            "/skills/extra-dirs",
            delete(routes::skills::remove_extra_skills_dir),
        )
        .route(
            "/skills/preset-sources",
            get(routes::skills::discover_preset_skill_sources),
        )
        .route("/skills/{name}", get(routes::skills::get_skill_detail))
        .route("/skills/{name}/toggle", post(routes::skills::toggle_skill))
        .route(
            "/skills/{name}/install",
            post(routes::skills::install_skill_dependency),
        )
        .route("/skills/{name}/env", get(routes::skills::get_skill_env))
        .route(
            "/skills/{name}/env",
            post(routes::skills::set_skill_env_var),
        )
        .route(
            "/skills/{name}/env",
            delete(routes::skills::remove_skill_env_var),
        )
        // Channel
        .route("/channel/plugins", get(routes::channel::list_plugins))
        .route("/channel/accounts", get(routes::channel::list_accounts))
        .route("/channel/accounts", post(routes::channel::add_account))
        .route(
            "/channel/accounts/{id}",
            put(routes::channel::update_account),
        )
        .route(
            "/channel/accounts/{id}",
            delete(routes::channel::remove_account),
        )
        .route(
            "/channel/accounts/{id}/start",
            post(routes::channel::start_account),
        )
        .route(
            "/channel/accounts/{id}/stop",
            post(routes::channel::stop_account),
        )
        .route(
            "/channel/accounts/{id}/health",
            get(routes::channel::health),
        )
        .route(
            "/channel/accounts/{id}/test-message",
            post(routes::channel::send_test_message),
        )
        .route(
            "/channel/accounts/{id}/auto-transcribe",
            put(routes::channel::set_auto_transcribe_voice),
        )
        .route("/channel/health", get(routes::channel::health_all))
        .route(
            "/channel/sync-commands",
            post(routes::channel::sync_commands),
        )
        .route(
            "/channel/validate",
            post(routes::channel::validate_credentials),
        )
        .route("/channel/sessions", get(routes::channel::list_sessions))
        .route(
            "/channel/wechat/login/start",
            post(routes::channel::wechat_start_login),
        )
        .route(
            "/channel/wechat/login/wait",
            post(routes::channel::wechat_wait_login),
        )
        .route("/channel/handover", post(routes::channel::handover))
        // Crash / Backup
        .route(
            "/crash/recovery-info",
            get(routes::crash::get_crash_recovery_info),
        )
        .route(
            "/settings/config-health",
            get(routes::crash::get_config_health),
        )
        .route("/crash/history", get(routes::crash::get_crash_history))
        .route("/crash/history", delete(routes::crash::clear_crash_history))
        .route("/crash/backups", get(routes::crash::list_backups))
        .route("/crash/backups", post(routes::crash::create_backup))
        .route(
            "/crash/backups/restore",
            post(routes::crash::restore_backup),
        )
        .route(
            "/settings/backups",
            get(routes::crash::list_settings_backups),
        )
        .route(
            "/settings/backups/restore",
            post(routes::crash::restore_settings_backup),
        )
        .route("/crash/guardian", get(routes::crash::get_guardian_enabled))
        .route("/crash/guardian", put(routes::crash::set_guardian_enabled))
        // URL Preview
        .route("/url-preview", post(routes::url_preview::fetch_url_preview))
        .route(
            "/url-preview/favicon",
            post(routes::url_preview::fetch_url_favicon),
        )
        .route(
            "/url-preview/batch",
            post(routes::url_preview::fetch_url_previews),
        )
        // Panel action timeline
        .route("/tool-actions", get(routes::tool_actions::recent))
        // Embedded browser
        .route("/browser/status", get(routes::browser::get_status))
        .route(
            "/browser/extension/status",
            get(routes::browser::extension_status),
        )
        .route(
            "/browser/extension/install-native-host",
            post(routes::browser::install_native_host_manifest),
        )
        .route(
            "/browser/extension/stop-control",
            post(routes::browser::stop_extension_control),
        )
        .route(
            "/browser/profiles",
            get(routes::browser::list_profiles).post(routes::browser::create_profile),
        )
        .route(
            "/browser/profiles/{name}",
            delete(routes::browser::delete_profile),
        )
        .route("/browser/launch", post(routes::browser::launch))
        .route("/browser/connect", post(routes::browser::connect))
        .route("/browser/disconnect", post(routes::browser::disconnect))
        .route(
            "/browser/capture-frame",
            post(routes::browser::capture_frame),
        )
        .route(
            "/browser/panel-navigate",
            post(routes::browser::panel_navigate),
        )
        .route(
            "/browser/spawn-user-chrome",
            post(routes::browser::spawn_user_chrome),
        )
        .route("/browser/doctor", get(routes::browser::doctor))
        .route(
            "/browser/config",
            get(routes::browser::get_config).post(routes::browser::set_config),
        )
        .route(
            "/browser/install-chromium-runtime",
            post(routes::browser::install_chromium_runtime),
        )
        // Subagent
        .route("/subagent/runs", get(routes::subagent::list_subagent_runs))
        .route(
            "/subagent/runs/batch",
            post(routes::subagent::get_subagent_runs_batch),
        )
        .route(
            "/subagent/runs/{run_id}",
            get(routes::subagent::get_subagent_run),
        )
        .route(
            "/subagent/runs/{run_id}/kill",
            post(routes::subagent::kill_subagent),
        )
        // Agent Team
        .route(
            "/teams",
            get(routes::team::list_teams).post(routes::team::create_team),
        )
        .route("/teams/{id}", get(routes::team::get_team))
        .route("/teams/{id}/members", get(routes::team::get_team_members))
        .route(
            "/teams/{id}/messages",
            get(routes::team::get_team_messages).post(routes::team::send_user_team_message),
        )
        .route(
            "/teams/{id}/messages/before",
            get(routes::team::get_team_messages_before),
        )
        .route("/teams/{id}/tasks", get(routes::team::get_team_tasks))
        .route("/teams/{id}/pause", post(routes::team::pause_team))
        .route("/teams/{id}/resume", post(routes::team::resume_team))
        .route("/teams/{id}/dissolve", post(routes::team::dissolve_team))
        .route(
            "/team-templates",
            get(routes::team::list_team_templates).post(routes::team::save_team_template),
        )
        .route(
            "/team-templates/{id}",
            axum::routing::delete(routes::team::delete_team_template),
        )
        // ACP Control
        .route("/acp/backends", get(routes::acp::list_backends))
        .route("/acp/health-check", get(routes::acp::health_check))
        .route("/acp/refresh", post(routes::acp::refresh_backends))
        .route("/acp/runs", get(routes::acp::list_runs))
        .route("/acp/runs/{run_id}/kill", post(routes::acp::kill_run))
        .route(
            "/acp/runs/{run_id}/result",
            get(routes::acp::get_run_result),
        )
        .route("/acp/config", get(routes::acp::get_config))
        .route("/acp/config", put(routes::acp::set_config))
        // Weather
        .route("/weather/geocode", get(routes::weather::geocode_search))
        .route("/weather/preview", post(routes::weather::preview_weather))
        .route(
            "/weather/current",
            get(routes::weather::get_current_weather),
        )
        .route("/weather/refresh", post(routes::weather::refresh_weather))
        .route(
            "/weather/detect-location",
            get(routes::weather::detect_location),
        )
        // Slash commands
        .route("/slash-commands", get(routes::slash::list_slash_commands))
        .route(
            "/slash-commands/execute",
            post(routes::slash::execute_slash_command),
        )
        .route(
            "/slash-commands/is-slash",
            post(routes::slash::is_slash_command),
        )
        // Canvas
        .route(
            "/canvas/snapshot/{request_id}",
            post(routes::canvas::canvas_submit_snapshot),
        )
        .route(
            "/canvas/eval/{request_id}",
            post(routes::canvas::canvas_submit_eval_result),
        )
        .route("/canvas/show", post(routes::canvas::show_canvas_panel))
        .route(
            "/canvas/by-session/{session_id}",
            get(routes::canvas::list_canvas_projects_by_session),
        )
        // Canvas project CRUD (mirror of Tauri commands).
        .route(
            "/canvas/projects",
            get(routes::canvas::list_canvas_projects),
        )
        .route(
            "/canvas/projects/{project_id}",
            get(routes::canvas::get_canvas_project).delete(routes::canvas::delete_canvas_project),
        )
        // Canvas project static asset tree — serves the iframe's index.html
        // plus its relative CSS / JS / images.
        .route(
            "/canvas/projects/{project_id}/{*rest}",
            get(routes::canvas::serve_canvas_project_file),
        )
        // ── Design Space ──
        .route(
            "/design/projects",
            get(routes::design::list_projects)
                .post(routes::design::create_project)
                .put(routes::design::update_project),
        )
        .route(
            "/design/projects/{id}",
            get(routes::design::get_project).delete(routes::design::delete_project),
        )
        .route(
            "/design/projects/{id}/duplicate",
            post(routes::design::duplicate_project),
        )
        .route(
            "/design/projects/{project_id}/artifacts",
            get(routes::design::list_artifacts),
        )
        .route(
            "/design/projects/{project_id}/chat/thread",
            get(routes::design::chat_thread_latest),
        )
        .route(
            "/design/projects/{project_id}/chat/threads",
            get(routes::design::chat_threads_list),
        )
        .route(
            "/design/artifacts",
            get(routes::design::list_all_artifacts).post(routes::design::create_artifact),
        )
        .route(
            "/design/artifacts/generate",
            // 参考图 base64（「照着这张图做」）可超 axum 默认 2 MiB body 限——放开到 16 MiB。
            post(routes::design::generate_artifact).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/design/artifacts/import-image",
            // 拖入图片 base64 可超默认 body 限——放开到 32 MiB（image 上限 20 MiB + base64 膨胀）。
            post(routes::design::import_image).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/design/artifacts/brand-pack",
            post(routes::design::generate_brand_pack),
        )
        .route(
            "/design/artifacts/{id}/presenter-notes",
            axum::routing::put(routes::design::set_presenter_notes),
        )
        .route(
            "/design/artifacts/{id}/dir",
            axum::routing::put(routes::design::set_artifact_dir),
        )
        .route(
            "/design/artifacts/{id}/page-style",
            axum::routing::put(routes::design::patch_page_style),
        )
        .route(
            "/design/artifacts/{id}/inpaint",
            // image + mask base64 → 放开 body 限到 32 MiB。
            post(routes::design::inpaint_image).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route("/design/patch", post(routes::design::patch_element))
        .route(
            "/design/artifacts/{id}/remove-element",
            post(routes::design::remove_element),
        )
        .route(
            "/design/artifacts/{id}/insert-element",
            post(routes::design::insert_element),
        )
        .route(
            "/design/artifacts/{id}/cancel",
            post(routes::design::cancel_generation),
        )
        .route(
            "/design/artifacts/{id}/critique",
            post(routes::design::critique_artifact),
        )
        .route(
            "/design/artifacts/{id}/restyle",
            post(routes::design::restyle_artifact),
        )
        .route(
            "/design/artifacts/{id}",
            get(routes::design::get_artifact).delete(routes::design::delete_artifact),
        )
        .route(
            "/design/artifacts/{id}/title",
            axum::routing::put(routes::design::rename_artifact),
        )
        .route(
            "/design/artifacts/{id}/duplicate",
            post(routes::design::duplicate_artifact),
        )
        .route(
            "/design/projects/{id}/artifacts/reorder",
            post(routes::design::reorder_artifacts),
        )
        .route(
            "/design/projects/{id}/folders",
            get(routes::design::list_folders)
                .post(routes::design::create_folder)
                .put(routes::design::rename_folder)
                .delete(routes::design::delete_folder),
        )
        .route(
            "/design/artifacts/{id}/folder",
            axum::routing::put(routes::design::move_artifact),
        )
        .route(
            "/design/artifacts/{id}/versions",
            get(routes::design::list_versions),
        )
        .route(
            "/design/artifacts/{id}/versions/{version}/html",
            get(routes::design::get_version_html),
        )
        .route(
            "/design/artifacts/{id}/share",
            get(routes::design::get_share)
                .post(routes::design::create_share)
                .delete(routes::design::revoke_share),
        )
        .route(
            "/design/artifacts/{id}/visual-regression",
            post(routes::design::run_visual_regression),
        )
        .route(
            "/design/artifacts/{id}/visual-baseline",
            get(routes::design::get_visual_baseline).post(routes::design::accept_visual_baseline),
        )
        .route(
            "/design/artifacts/{id}/quality-image",
            post(routes::design::quality_image),
        )
        .route(
            "/design/artifacts/{id}/visual-baseline/restore",
            post(routes::design::restore_visual_baseline),
        )
        .route(
            "/design/visual-baseline",
            post(routes::design::accept_visual_baseline_unscoped),
        )
        .route(
            "/design/artifacts/{id}/scenarios",
            get(routes::design::get_scenarios).put(routes::design::save_scenarios),
        )
        .route(
            "/design/projects/{id}/components",
            get(routes::design::get_components_manifest),
        )
        .route(
            "/design/projects/{id}/components/draft",
            axum::routing::put(routes::design::save_components_draft),
        )
        .route(
            "/design/projects/{id}/components/publish",
            post(routes::design::publish_components_manifest),
        )
        .route(
            "/design/components/publish",
            post(routes::design::publish_components_manifest_unscoped),
        )
        .route(
            "/design/projects/{id}/components/scan",
            post(routes::design::scan_components),
        )
        .route(
            "/design/artifacts/{id}/figma-roundtrip",
            get(routes::design::list_figma_links).post(routes::design::preview_figma_roundtrip),
        )
        .route(
            "/design/artifacts/{id}/figma-roundtrip/reconciliations",
            get(routes::design::list_figma_reconciliations),
        )
        .route(
            "/design/figma-roundtrip/commit",
            post(routes::design::commit_figma_roundtrip),
        )
        .route(
            "/design/figma-roundtrip/reconcile",
            post(routes::design::resolve_figma_reconciliation),
        )
        .route(
            "/design/figma-roundtrip/preview",
            post(routes::design::preview_figma_roundtrip_unscoped),
        )
        .route(
            "/design/artifacts/{id}/review-spaces",
            get(routes::design::list_review_spaces).post(routes::design::create_review_space),
        )
        .route(
            "/design/review-spaces",
            post(routes::design::create_review_space_unscoped),
        )
        .route(
            "/design/artifacts/{id}/review-spaces/{grant_id}",
            axum::routing::delete(routes::design::revoke_review_space),
        )
        .route(
            "/design/deploy/config",
            get(routes::design::get_deploy_config).put(routes::design::save_deploy_config),
        )
        .route(
            "/design/artifacts/{id}/deploy",
            post(routes::design::deploy_artifact),
        )
        .route("/design/deploy/probe", post(routes::design::probe_deploy))
        .route(
            "/design/artifacts/{id}/domains",
            post(routes::design::bind_domain).get(routes::design::list_domains),
        )
        .route(
            "/design/artifacts/{id}/deploy/preflight",
            get(routes::design::preflight_deploy),
        )
        .route(
            "/design/artifacts/{id}/deployments",
            get(routes::design::list_deployments),
        )
        .route(
            "/design/artifacts/{id}/quality-review",
            get(routes::design::quality_review_artifact),
        )
        .route(
            "/design/deploy/vercel/config",
            get(routes::design::get_vercel_config).put(routes::design::save_vercel_config),
        )
        .route(
            "/design/artifacts/{id}/deploy/vercel",
            post(routes::design::deploy_artifact_vercel),
        )
        .route(
            "/design/artifacts/{id}/export",
            get(routes::design::export_artifact),
        )
        .route(
            "/design/artifacts/{id}/review",
            post(routes::design::review_artifact),
        )
        .route("/design/systems/{id}/kit", get(routes::design::system_kit))
        .route(
            "/design/artifacts/{id}/handoff",
            get(routes::design::export_handoff),
        )
        .route(
            "/design/bindings",
            get(routes::design::list_code_bindings).post(routes::design::bind_code),
        )
        .route(
            "/design/bindings/{id}/sync",
            post(routes::design::sync_code),
        )
        .route(
            "/design/bindings/{id}",
            axum::routing::delete(routes::design::unbind_code),
        )
        .route(
            "/design/projects/{id}/code-binding",
            get(routes::design::get_code_binding).put(routes::design::set_code_binding),
        )
        .route(
            "/design/artifacts/{id}/implement",
            post(routes::design::implement_to_code),
        )
        .route(
            "/design/projects/{id}/code-drift/check",
            post(routes::design::check_code_drift),
        )
        .route(
            "/design/artifacts/{id}/code-drift",
            get(routes::design::code_drift_changes),
        )
        .route(
            "/design/artifacts/{id}/code-drift/sync",
            post(routes::design::code_drift_sync),
        )
        .route(
            "/design/artifacts/{id}/opened",
            post(routes::design::mark_artifact_opened),
        )
        .route(
            "/design/artifacts/{id}/restore",
            post(routes::design::restore_version),
        )
        .route(
            "/design/artifacts/{id}/ensure-fresh",
            post(routes::design::ensure_artifact_fresh),
        )
        .route(
            "/design/artifacts/{id}/comments",
            get(routes::design::list_comments).post(routes::design::add_comment),
        )
        .route(
            "/design/artifacts/{id}/comments/{comment_id}",
            put(routes::design::update_comment).delete(routes::design::delete_comment),
        )
        .route(
            "/design/artifacts/{id}/comments/{comment_id}/relocate",
            post(routes::design::relocate_comment),
        )
        .route(
            "/design/artifacts/{id}/comments/{comment_id}/resolve",
            post(routes::design::resolve_comment),
        )
        .route(
            "/design/artifacts/{id}/comments/{comment_id}/refine",
            post(routes::design::refine_comment),
        )
        .route("/design/pptx", post(routes::design::export_pptx))
        .route(
            "/design/artifacts/{id}/pptx-outline",
            get(routes::design::export_pptx_outline),
        )
        .route("/design/zip", post(routes::design::export_zip))
        .route(
            "/design/zip/selected",
            post(routes::design::export_selected_zip),
        )
        .route(
            "/design/systems",
            get(routes::design::list_systems).post(routes::design::save_system),
        )
        .route(
            "/design/systems/extract",
            post(routes::design::extract_system),
        )
        .route(
            "/design/systems/import",
            post(routes::design::import_design_md),
        )
        .route(
            "/design/systems/figma",
            post(routes::design::import_figma_system),
        )
        .route(
            "/design/directions",
            post(routes::design::propose_directions),
        )
        .route("/design/recipes", get(routes::design::list_recipes))
        .route(
            "/design/recipes/{id}/demo",
            get(routes::design::recipe_demo),
        )
        .route(
            "/design/artifacts/{id}/native",
            get(routes::design::export_native),
        )
        .route("/design/ffmpeg/doctor", get(routes::design::ffmpeg_doctor))
        .route(
            "/design/ffmpeg/install",
            post(routes::design::install_ffmpeg),
        )
        .route(
            "/design/browser/doctor",
            get(routes::design::browser_doctor),
        )
        .route(
            "/design/browser/install",
            post(routes::design::install_browser),
        )
        .route(
            "/design/systems/{id}/design-md",
            get(routes::design::export_design_md),
        )
        .route(
            "/design/systems/{id}/tokens/export",
            get(routes::design::export_design_tokens),
        )
        .route(
            "/design/systems/{id}",
            get(routes::design::get_system)
                .patch(routes::design::rename_system)
                .delete(routes::design::delete_system),
        )
        // Design artifact static asset tree — serves the preview iframe's
        // index.html plus its relative CSS / JS / images.
        .route(
            "/design/projects/{project_id}/artifacts/{artifact_id}/{*rest}",
            get(routes::design::serve_artifact_file),
        )
        // Local-first Artifacts control plane. Canvas routes remain as the
        // compatibility rendering surface for at least one minor release.
        .route("/artifacts", get(routes::artifacts::list_artifacts))
        .route(
            "/artifacts/import",
            post(routes::artifacts::import_artifact),
        )
        .route(
            "/artifacts/{id}",
            get(routes::artifacts::get_artifact).delete(routes::artifacts::delete_artifact),
        )
        .route(
            "/artifacts/{id}/versions",
            get(routes::artifacts::list_versions),
        )
        .route(
            "/artifacts/{id}/restore",
            post(routes::artifacts::restore_artifact),
        )
        .route(
            "/artifacts/{id}/verify",
            post(routes::artifacts::verify_artifact),
        )
        .route(
            "/artifacts/{id}/exports",
            post(routes::artifacts::create_export),
        )
        .route(
            "/artifacts/{id}/export-review",
            post(routes::artifacts::review_export),
        )
        .route(
            "/artifacts/{id}/archive",
            post(routes::artifacts::archive_artifact),
        )
        .route(
            "/artifact-exports/{export_id}/download",
            get(routes::artifacts::download_export),
        )
        // Providers extras
        .route(
            "/providers/available-models",
            get(routes::providers::get_available_models),
        )
        .route(
            "/providers/reorder",
            post(routes::providers::reorder_providers),
        )
        // Misc
        .route(
            "/misc/write-export-file",
            post(routes::misc::write_export_file),
        )
        // Security
        .route(
            "/security/dangerous-status",
            get(routes::misc::dangerous_mode_status),
        )
        .route(
            "/security/dangerous-skip-all-approvals",
            post(routes::misc::set_dangerous_skip_all_approvals),
        )
        // Permission system v2 — pattern lists + Smart mode + Global YOLO status
        .route(
            "/permission/protected-paths",
            get(routes::permission::get_protected_paths)
                .post(routes::permission::set_protected_paths),
        )
        .route(
            "/permission/protected-paths/reset",
            post(routes::permission::reset_protected_paths),
        )
        .route(
            "/permission/dangerous-commands",
            get(routes::permission::get_dangerous_commands)
                .post(routes::permission::set_dangerous_commands),
        )
        .route(
            "/permission/dangerous-commands/reset",
            post(routes::permission::reset_dangerous_commands),
        )
        .route(
            "/permission/edit-commands",
            get(routes::permission::get_edit_commands).post(routes::permission::set_edit_commands),
        )
        .route(
            "/permission/edit-commands/reset",
            post(routes::permission::reset_edit_commands),
        )
        .route(
            "/permission/smart",
            get(routes::permission::get_smart_mode_config)
                .post(routes::permission::set_smart_mode_config),
        )
        .route(
            "/permission/global-yolo",
            get(routes::permission::get_global_yolo_status),
        )
        // macOS control readiness (server/headless returns supported=false)
        .route("/mac-control/status", get(routes::mac_control::status))
        .route(
            "/mac-control/permissions",
            get(routes::mac_control::permissions),
        )
        .route("/mac-control/snapshot", post(routes::mac_control::snapshot))
        .route("/mac-control/elements", post(routes::mac_control::elements))
        .route(
            "/mac-control/capture-frame",
            post(routes::mac_control::capture_frame),
        )
        .route(
            "/mac-control/preview-window",
            post(routes::mac_control::preview_window),
        )
        .route("/mac-control/displays", get(routes::mac_control::displays))
        // Local LLM assistant
        .route("/local-llm/hardware", get(routes::local_llm::get_hardware))
        .route(
            "/local-llm/recommendation",
            get(routes::local_llm::get_recommendation),
        )
        .route(
            "/local-llm/chat-catalog",
            get(routes::local_llm::get_chat_catalog),
        )
        .route(
            "/local-llm/ollama-status",
            get(routes::local_llm::get_ollama_status),
        )
        .route(
            "/local-llm/ollama-version",
            get(routes::local_llm::get_ollama_version),
        )
        .route(
            "/local-llm/known-backends",
            get(routes::local_llm::get_known_backends),
        )
        .route("/local-llm/start", post(routes::local_llm::start))
        .route("/local-llm/models", get(routes::local_llm::list_models))
        .route(
            "/local-llm/library/search",
            get(routes::local_llm::search_library),
        )
        .route(
            "/local-llm/library/model",
            post(routes::local_llm::get_library_model),
        )
        .route("/local-llm/preload", post(routes::local_llm::preload))
        .route("/local-llm/stop-model", post(routes::local_llm::stop_model))
        .route(
            "/local-llm/delete-model",
            post(routes::local_llm::delete_model),
        )
        .route(
            "/local-llm/provider-model",
            post(routes::local_llm::add_provider_model),
        )
        .route(
            "/local-llm/default-model",
            post(routes::local_llm::set_default_model),
        )
        .route(
            "/local-llm/embedding-config",
            post(routes::local_llm::add_embedding_config),
        )
        // SearXNG Docker
        .route("/searxng/status", get(routes::searxng::status))
        .route("/searxng/deploy", post(routes::searxng::deploy))
        .route("/searxng/start", post(routes::searxng::start))
        .route("/searxng/stop", post(routes::searxng::stop))
        .route("/searxng", delete(routes::searxng::remove))
        // Auth
        .route("/auth/codex/start", post(routes::auth::start_codex_auth))
        .route(
            "/auth/codex/finalize",
            post(routes::auth::finalize_codex_auth),
        )
        .route("/auth/codex/status", get(routes::auth::check_auth_status))
        .route("/auth/codex/logout", post(routes::auth::logout_codex))
        .route("/auth/codex/models", get(routes::auth::get_codex_models))
        .route("/auth/codex/models", post(routes::auth::set_codex_model))
        .route(
            "/auth/session/restore",
            post(routes::auth::try_restore_session),
        )
        // System (desktop-only stubs)
        .route("/system/restart", post(routes::system::request_app_restart))
        .route("/system/timezone", get(routes::system::get_system_timezone))
        .route(
            "/system/toolchain-doctor",
            get(routes::system::get_toolchain_doctor_report),
        )
        // Desktop (desktop-only stubs)
        .route("/desktop/open-url", post(routes::desktop::open_url))
        .route(
            "/desktop/open-directory",
            post(routes::desktop::open_directory),
        )
        .route(
            "/desktop/reveal-in-folder",
            post(routes::desktop::reveal_in_folder),
        )
        // Filesystem (server-side directory browser for the working-dir picker
        // and the chat-input `@` mention popper)
        .route("/filesystem/list-dir", get(routes::filesystem::list_dir))
        .route(
            "/filesystem/create-dir",
            post(routes::filesystem::create_dir),
        )
        .route(
            "/filesystem/search-files",
            get(routes::filesystem::search_files),
        )
        // Project file browser (workspace-scoped). Reads are always available;
        // writes are gated by `filesystem.allow_remote_writes` in the handlers.
        .route("/fs/capabilities", get(routes::project_fs::fs_capabilities))
        .route("/fs/list", get(routes::project_fs::fs_list))
        .route("/fs/read", get(routes::project_fs::fs_read))
        .route("/fs/extract", get(routes::project_fs::fs_extract))
        .route("/fs/search", get(routes::project_fs::fs_search))
        .route("/fs/raw", get(routes::project_fs::fs_raw))
        .route(
            "/fs/raw-ticket",
            post(routes::project_fs::create_fs_raw_ticket).layer(DefaultBodyLimit::max(8 * 1024)),
        )
        .route("/fs/git", get(routes::project_fs::fs_git_info))
        // Static envelope for the largest configurable UTF-8 edit payload;
        // the handler still applies the current dynamic MiB limit.
        .route(
            "/fs/file",
            put(routes::project_fs::fs_write).layer(DefaultBodyLimit::max(
                (ha_core::config::MAX_MAX_TEXT_EDIT_MB as usize * 6 + 1) * 1024 * 1024,
            )),
        )
        .route("/fs/entry", delete(routes::project_fs::fs_delete))
        .route("/fs/rename", post(routes::project_fs::fs_rename))
        .route("/fs/mkdir", post(routes::project_fs::fs_mkdir))
        .route(
            "/fs/upload",
            post(routes::project_fs::fs_upload).layer(DefaultBodyLimit::max(
                ha_core::filesystem::LEGACY_MAX_WORKSPACE_UPLOAD_BYTES as usize + 1024 * 1024,
            )),
        )
        .route(
            "/fs/upload-claim",
            post(routes::project_fs::fs_claim_upload),
        )
        // Dev tools
        .route("/dev/clear-sessions", post(routes::dev::clear_sessions))
        .route("/dev/clear-cron", post(routes::dev::clear_cron))
        .route("/dev/clear-memory", post(routes::dev::clear_memory))
        .route("/dev/reset-config", post(routes::dev::reset_config))
        .route("/dev/clear-all", post(routes::dev::clear_all))
        // STT subsystem
        .route(
            "/stt/providers",
            get(routes::stt::list_stt_providers).post(routes::stt::add_stt_provider),
        )
        .route(
            "/stt/providers/{id}",
            put(routes::stt::update_stt_provider).delete(routes::stt::delete_stt_provider),
        )
        .route(
            "/stt/providers/reorder",
            post(routes::stt::reorder_stt_providers),
        )
        .route(
            "/stt/active-model",
            get(routes::stt::get_active_stt_model)
                .put(routes::stt::set_active_stt_model)
                .delete(routes::stt::clear_active_stt_model),
        )
        .route(
            "/stt/fallback-models",
            get(routes::stt::get_stt_fallback_models).put(routes::stt::set_stt_fallback_models),
        )
        .route(
            "/stt/im-fallback-model",
            get(routes::stt::get_im_fallback_stt_model).put(routes::stt::set_im_fallback_stt_model),
        )
        .route(
            "/stt/default-options",
            get(routes::stt::get_stt_default_options).put(routes::stt::set_stt_default_options),
        )
        .route(
            "/stt/local-backends",
            get(routes::stt::list_local_stt_backends),
        )
        .route(
            "/stt/local-backends/{key}/probe",
            get(routes::stt::probe_local_stt_backend),
        )
        .route(
            "/stt/local-backends/{backendKey}/upsert",
            post(routes::stt::upsert_local_stt_provider),
        )
        .route(
            "/stt/transcribe",
            post(routes::stt::stt_transcribe_blob)
                // base64-encoded audio is ~4/3 of the decoded byte cap;
                // round up to leave slop for JSON metadata + envelope.
                .layer(DefaultBodyLimit::max(
                    (ha_core::stt::MAX_BATCH_AUDIO_BYTES * 4 / 3) + 1024 * 1024,
                )),
        )
        .route("/stt/sessions", post(routes::stt::stt_start_session))
        .route(
            "/stt/sessions/{id}/chunk",
            post(routes::stt::stt_push_chunk)
                // Per-chunk uplink — match the in-memory `MAX_WS_FRAME_BYTES`
                // (1 MiB) deepgram is willing to accept.
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route(
            "/stt/sessions/{id}/finalize",
            post(routes::stt::stt_finalize_session),
        )
        .route(
            "/stt/sessions/{id}",
            delete(routes::stt::stt_cancel_session),
        )
        // Interactive terminal (Bearer-protected owner surface).
        .route(
            "/terminals",
            get(routes::terminal::list).post(routes::terminal::create),
        )
        .route(
            "/terminals/{id}",
            get(routes::terminal::snapshot).delete(routes::terminal::close),
        )
        .route("/terminals/{id}/input", post(routes::terminal::write))
        .route("/terminals/{id}/resize", post(routes::terminal::resize));

    let ws_routes = Router::new().route("/events", get(ws::events::events_ws));

    // Apply API key auth middleware to protected routes
    let protected = Router::new()
        .nest("/api", api)
        .nest("/ws", ws_routes)
        .route_layer(axum::middleware::from_fn_with_state(
            auth_state.clone(),
            middleware::require_api_key,
        ));

    let base = Router::new().merge(health).merge(protected);

    attach_web_fallback(base)
        .layer(axum::Extension(auth_state))
        .layer(axum::Extension(routes::auth::ScopedResourceService(
            scoped_resources,
        )))
        .layer(axum::Extension(UiRequestPolicy::new(&cors_origins)))
        .layer(build_cors_layer(&cors_origins))
        .layer(axum::middleware::from_fn(middleware::security_headers))
        .layer(axum::middleware::from_fn(middleware::access_log))
        .with_state(ctx)
}

/// Attach the Web GUI static-file fallback to the given router.
///
/// Any request that doesn't match `/api/*`, `/ws/*`, or another
/// already-registered route falls through to the front-end bundle so
/// users can open `http://host:port/` in a browser and get the React UI.
fn attach_web_fallback(router: Router<Arc<AppContext>>) -> Router<Arc<AppContext>> {
    match web_assets::resolve_strategy() {
        web_assets::WebAssetStrategy::ServeDir(path) => {
            let index = path.join("index.html");
            let serve = tower_http::services::ServeDir::new(&path)
                .fallback(tower_http::services::ServeFile::new(index));
            router.fallback_service(serve)
        }
        web_assets::WebAssetStrategy::Embedded => router.fallback(web_assets::serve_embedded),
        web_assets::WebAssetStrategy::Unavailable => {
            router.fallback(web_assets::serve_unavailable_notice)
        }
    }
}

/// Build a CORS layer from the effective explicit origin allowlist. Same-origin
/// requests do not need CORS response headers.
fn build_cors_layer(origins: &[String]) -> CorsLayer {
    let cors = CorsLayer::new()
        .allow_methods(tower_http::cors::Any)
        .allow_headers(tower_http::cors::Any);

    if origins.is_empty() {
        cors
    } else {
        let parsed: Vec<_> = origins.iter().filter_map(|o| o.parse().ok()).collect();
        cors.allow_origin(parsed)
    }
}

#[cfg(test)]
mod ui_request_policy_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{HeaderValue, Method, Request, StatusCode};
    use tower::ServiceExt;

    fn browser_headers(origin: &str, host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, origin.parse().unwrap());
        headers.insert(header::HOST, host.parse().unwrap());
        headers.insert("sec-fetch-mode", "cors".parse().unwrap());
        headers.insert("sec-fetch-dest", "empty".parse().unwrap());
        headers
    }

    #[test]
    fn ui_requests_require_browser_metadata_and_an_approved_origin() {
        let same_origin = browser_headers("http://localhost:8420", "localhost:8420");
        assert!(UiRequestPolicy::new(&[]).accepts(&same_origin));

        let cross_origin = browser_headers("https://app.example", "agent.example");
        assert!(!UiRequestPolicy::new(&[]).accepts(&cross_origin));
        assert!(UiRequestPolicy::new(&["https://app.example".to_string()]).accepts(&cross_origin));

        let desktop = browser_headers("http://tauri.localhost", "agent.example");
        let effective = config::effective_cors_origins(&[]);
        assert!(UiRequestPolicy::new(&effective).accepts(&desktop));

        let mut missing_fetch_metadata = same_origin;
        missing_fetch_metadata.remove("sec-fetch-mode");
        assert!(!UiRequestPolicy::new(&[]).accepts(&missing_fetch_metadata));
    }

    #[tokio::test]
    async fn packaged_desktop_origin_receives_cors_preflight_headers() {
        let origins = config::effective_cors_origins(&[]);
        let app = Router::new()
            .route("/api/health", get(|| async { StatusCode::OK }))
            .layer(build_cors_layer(&origins));

        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/api/health")
                    .header(header::ORIGIN, "http://tauri.localhost")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(&HeaderValue::from_static("http://tauri.localhost"))
        );
    }

    #[tokio::test]
    async fn cors_preflight_does_not_allow_an_unlisted_origin() {
        let app = Router::new()
            .route("/api/health", get(|| async { StatusCode::OK }))
            .layer(build_cors_layer(&["https://app.example".to_string()]));
        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::OPTIONS)
                    .uri("/api/health")
                    .header(header::ORIGIN, "https://unlisted.example")
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(!response
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    }
}
