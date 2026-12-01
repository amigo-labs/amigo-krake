//! REST API routes.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use serde::{Deserialize, Serialize};

use krake_core::captcha::CaptchaManager;
use krake_core::coordinator::Coordinator;
use krake_core::queue::QueueStatus;
use krake_plugin_runtime::loader::PluginLoader;
use krake_plugin_runtime::updater::PluginUpdater;

use crate::webhooks::WebhookDispatcher;

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    pub coordinator: Arc<Coordinator>,
    pub plugins: Arc<PluginLoader>,
    pub plugin_updater: Arc<PluginUpdater>,
    pub http_client: reqwest::Client,
    pub captcha_manager: Arc<CaptchaManager>,
    pub webhook_dispatcher: Arc<WebhookDispatcher>,
    pub config_path: std::path::PathBuf,
    /// The login mode set by `KRAKE_AUTH_MODE`; it overrides the config and
    /// cannot be changed through the API (spec `local-auth-bypass`, AC-09).
    pub auth_mode_env: Option<krake_core::config::AuthMode>,
    /// Whether the listener was bound to a loopback address at startup.
    pub bind_is_loopback: bool,
    /// Serializes config changes so each is checked against the config it
    /// replaces (AC-11).
    pub config_lock: Arc<tokio::sync::Mutex<()>>,
    /// Bumped after every config change; open WebSockets let in without a
    /// login check themselves again (AC-08).
    pub config_epoch: Arc<tokio::sync::watch::Sender<u64>>,
    /// The desktop app's updater; `Some` only when the server runs embedded
    /// in the desktop app (`docs/specs/desktop-app.md`).
    pub desktop_updater: Option<Arc<dyn crate::update_api::DesktopUpdater>>,
}

impl AppState {
    /// The login mode in effect for `config`: the environment's, else the
    /// config's (an unreadable value counts as `always`).
    pub fn auth_mode(&self, config: &krake_core::config::Config) -> krake_core::config::AuthMode {
        self.auth_mode_env.unwrap_or_else(|| {
            krake_core::config::AuthMode::parse(&config.server.auth_mode)
                .unwrap_or(krake_core::config::AuthMode::Always)
        })
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/status", get(status))
        .route("/api/v1/stats", get(stats))
        .route("/api/v1/downloads", post(add_download))
        .route("/api/v1/downloads", get(list_downloads))
        // Specific download routes MUST come before {id} routes
        .route("/api/v1/downloads/batch", post(add_batch))
        .route("/api/v1/downloads/batch", patch(batch_update_downloads))
        .route("/api/v1/downloads/batch", delete(batch_delete_downloads))
        // NZB JSON bodies can be a few MiB for large releases; cap at 64 MiB
        // so a malicious client can't exhaust memory by uploading a multi-GiB
        // body. DLC containers are tiny (tens of KiB at most), so cap them
        // at 1 MiB. Both overrides come from the audit's CRITICAL #3 finding
        // — without them axum's default 2 MiB applied to one route and the
        // multipart handler on the other could buffer arbitrary sizes.
        .route(
            "/api/v1/downloads/nzb",
            post(upload_nzb).layer(DefaultBodyLimit::max(MAX_NZB_BODY_BYTES)),
        )
        .route(
            "/api/v1/downloads/container",
            post(upload_container).layer(DefaultBodyLimit::max(MAX_DLC_BODY_BYTES)),
        )
        .route("/api/v1/downloads/usenet", get(list_usenet_downloads))
        .route("/api/v1/downloads/{id}", get(get_download))
        .route("/api/v1/downloads/{id}", patch(update_download))
        .route("/api/v1/downloads/{id}", delete(delete_download))
        .route("/api/v1/queue", get(get_queue))
        .route("/api/v1/queue/reorder", patch(reorder_queue))
        .route("/api/v1/history", get(get_history))
        .route("/api/v1/history", delete(delete_history))
        // Usenet endpoints
        .route("/api/v1/usenet/servers", get(list_usenet_servers))
        .route("/api/v1/usenet/servers", post(add_usenet_server))
        .route("/api/v1/usenet/servers/{id}", delete(delete_usenet_server))
        .route("/api/v1/usenet/watch-dir", get(get_nzb_watch_dir))
        .route("/api/v1/usenet/watch-dir", post(set_nzb_watch_dir))
        // Unified config endpoint
        .route("/api/v1/config", get(get_config))
        .route("/api/v1/config", put(put_config))
        // RSS feed endpoints (feature-gated in handlers)
        .route("/api/v1/rss", get(list_rss_feeds))
        .route("/api/v1/rss", post(add_rss_feed))
        .route("/api/v1/rss/{id}", delete(delete_rss_feed))
        // Plugin endpoints — specific routes before {id}
        .route("/api/v1/plugins", get(list_plugins))
        .route("/api/v1/plugins/suggest", post(suggest_plugin))
        .route("/api/v1/plugins/{id}", patch(update_plugin))
        // Captcha endpoints — specific routes before {id}
        .route("/api/v1/captcha/pending", get(list_pending_captchas))
        .route("/api/v1/captcha/{id}/solve", post(solve_captcha))
        .route("/api/v1/captcha/{id}/cancel", post(cancel_captcha))
        // Webhook endpoints
        .route("/api/v1/webhooks", get(list_webhooks))
        .route("/api/v1/webhooks", post(create_webhook))
        .route("/api/v1/webhooks/{id}", delete(delete_webhook))
        .route("/api/v1/webhooks/{id}/test", post(test_webhook))
        .with_state(state)
}

// --- Request / Response types ---

#[derive(Deserialize)]
struct AddDownloadRequest {
    url: String,
    filename: Option<String>,
}

#[derive(Deserialize)]
struct BatchRequest {
    urls: Vec<String>,
}

#[derive(Deserialize)]
struct UpdateDownloadRequest {
    action: String, // "pause", "resume", "retry"
}

#[derive(Deserialize)]
struct BatchUpdateRequest {
    ids: Vec<String>,
    action: String, // "pause", "resume", "retry"
}

#[derive(Deserialize)]
struct BatchDeleteRequest {
    ids: Vec<String>,
}

#[derive(Serialize)]
struct BatchOutcomeResponse {
    ok: Vec<String>,
    failed: Vec<BatchFailure>,
}

#[derive(Serialize)]
struct BatchFailure {
    id: String,
    error: String,
}

#[derive(Deserialize)]
struct UpdatePluginRequest {
    enabled: Option<bool>,
}

#[derive(Serialize)]
struct StatusResponse {
    status: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct StatsResponse {
    active_downloads: usize,
    speed_bytes_per_sec: u64,
    queued: u32,
    completed: u32,
}

#[derive(Serialize)]
struct AddResponse {
    /// The first download the add stands for.
    id: String,
    /// Every download the add stands for, in package order.
    ids: Vec<String>,
}

#[derive(Serialize)]
struct BatchResponse {
    ids: Vec<String>,
    errors: Vec<String>,
}

#[derive(Serialize)]
struct DownloadResponse {
    id: String,
    url: String,
    protocol: String,
    filename: Option<String>,
    filesize: Option<u64>,
    status: String,
    priority: i32,
    bytes_downloaded: u64,
    speed: u64,
    error: Option<String>,
    created_at: String,
}

#[derive(Serialize)]
struct PluginResponse {
    id: String,
    name: String,
    version: String,
    url_pattern: String,
    enabled: bool,
    /// Host-API major the plugin declared.
    api_version: u32,
    /// Declared permissions; `permissions.domains == null` = unscoped.
    permissions: krake_plugin_runtime::types::PluginPermissions,
    /// The plugin host crashed during this plugin's last call.
    failing: bool,
}

impl From<krake_plugin_runtime::types::PluginMeta> for PluginResponse {
    fn from(p: krake_plugin_runtime::types::PluginMeta) -> Self {
        Self {
            id: p.id,
            name: p.name,
            version: p.version,
            url_pattern: p.url_pattern,
            enabled: p.enabled,
            api_version: p.api_version,
            permissions: p.permissions,
            failing: p.failing,
        }
    }
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

// --- Handlers ---

async fn status() -> Json<StatusResponse> {
    Json(StatusResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

async fn stats(State(state): State<AppState>) -> Json<StatsResponse> {
    let active = state.coordinator.active_count().await;
    let speed = state.coordinator.total_speed().await;
    let queued = state
        .coordinator
        .storage()
        .count_by_status(QueueStatus::Queued)
        .await
        .unwrap_or(0);
    let completed = state
        .coordinator
        .storage()
        .count_by_status(QueueStatus::Completed)
        .await
        .unwrap_or(0);

    Json(StatsResponse {
        active_downloads: active,
        speed_bytes_per_sec: speed,
        queued,
        completed,
    })
}

/// Validate a user-submitted download URL against the SSRF guard. Mirrors the
/// policy already enforced on Click'n'Load, RSS, and webhook URLs so every
/// URL-submission path blocks loopback / RFC1918 / link-local / metadata
/// targets consistently. Returns a human-readable rejection reason.
async fn guard_download_url(url: &str) -> Result<(), String> {
    crate::net_guard::validate_outbound_url(url, false)
        .await
        .map_err(|e| format!("URL rejected: {e}"))
}

/// Derive the owner string stored on downloads (and used to scope real-time
/// events) from the authenticated principal. Only login sessions are scoped by
/// username; operator credentials (pre-shared / API token) and unauthenticated
/// paths create unowned downloads that only admin clients see in the stream.
fn principal_owner(principal: &Option<axum::Extension<crate::auth::Principal>>) -> Option<String> {
    match principal.as_deref() {
        Some(crate::auth::Principal::Session { username, .. }) => Some(username.clone()),
        _ => None,
    }
}

async fn add_download(
    State(state): State<AppState>,
    principal: Option<axum::Extension<crate::auth::Principal>>,
    Json(req): Json<AddDownloadRequest>,
) -> Result<(StatusCode, Json<AddResponse>), (StatusCode, Json<ErrorResponse>)> {
    if let Err(error) = guard_download_url(&req.url).await {
        return Err((StatusCode::BAD_REQUEST, Json(ErrorResponse { error })));
    }
    let owner = principal_owner(&principal);
    match state
        .coordinator
        .add_download_all(&req.url, req.filename, None, 0, owner)
        .await
    {
        Ok(ids) => Ok((
            StatusCode::CREATED,
            Json(AddResponse {
                id: ids[0].clone(),
                ids,
            }),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

async fn add_batch(
    State(state): State<AppState>,
    principal: Option<axum::Extension<crate::auth::Principal>>,
    Json(req): Json<BatchRequest>,
) -> (StatusCode, Json<BatchResponse>) {
    let mut ids = Vec::new();
    let mut errors = Vec::new();
    let owner = principal_owner(&principal);
    for url in &req.urls {
        if let Err(e) = guard_download_url(url).await {
            errors.push(format!("{url}: {e}"));
            continue;
        }
        match state
            .coordinator
            .add_download_with_options(url, None, None, 0, owner.clone())
            .await
        {
            Ok(id) => ids.push(id),
            Err(e) => errors.push(format!("{url}: {e}")),
        }
    }
    let status = if !errors.is_empty() {
        StatusCode::MULTI_STATUS
    } else {
        StatusCode::CREATED
    };
    (status, Json(BatchResponse { ids, errors }))
}

async fn list_downloads(State(state): State<AppState>) -> Json<Vec<DownloadResponse>> {
    let rows = state
        .coordinator
        .storage()
        .list_downloads()
        .await
        .unwrap_or_default();
    Json(live_responses(&state, rows).await)
}

async fn get_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DownloadResponse>, StatusCode> {
    match state.coordinator.storage().get_download(&id).await {
        Ok(Some(row)) => Ok(Json(
            live_responses(&state, vec![row])
                .await
                .pop()
                .ok_or(StatusCode::NOT_FOUND)?,
        )),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

async fn update_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateDownloadRequest>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    let Some(result) = apply_action(&state, &id, &req.action).await else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "Invalid action. Use 'pause', 'resume' or 'retry'.".into(),
            }),
        ));
    };

    match result {
        Ok(()) => Ok(StatusCode::OK),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

/// Apply a download action by name. `None` means the name is not recognised.
///
/// Shared by the single-id and batch endpoints so the set of valid actions
/// cannot drift between them -- the web UI has been sending "retry" since the
/// retry button was added, and the single-id handler rejected it with a 400.
async fn apply_action(
    state: &AppState,
    id: &str,
    action: &str,
) -> Option<Result<(), krake_core::Error>> {
    Some(match action {
        "pause" => state.coordinator.pause(id).await,
        "resume" => state.coordinator.resume(id).await,
        "retry" => state.coordinator.retry(id).await,
        _ => return None,
    })
}

/// Apply one action to many downloads in a single request.
///
/// Doing this per id from the browser meant N round-trips, N WebSocket events
/// and N triggered refetches -- deleting 100 finished downloads was visibly
/// slow and hammered the server. Partial failure is reported per id rather
/// than failing the whole call, so the client can keep exactly the failures
/// selected for a retry.
async fn batch_update_downloads(
    State(state): State<AppState>,
    Json(req): Json<BatchUpdateRequest>,
) -> Result<Json<BatchOutcomeResponse>, (StatusCode, Json<ErrorResponse>)> {
    let mut ok = Vec::new();
    let mut failed = Vec::new();

    for id in &req.ids {
        match apply_action(&state, id, &req.action).await {
            None => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: "Invalid action. Use 'pause', 'resume' or 'retry'.".into(),
                    }),
                ));
            }
            Some(Ok(())) => ok.push(id.clone()),
            Some(Err(e)) => failed.push(BatchFailure {
                id: id.clone(),
                error: e.to_string(),
            }),
        }
    }

    Ok(Json(BatchOutcomeResponse { ok, failed }))
}

async fn batch_delete_downloads(
    State(state): State<AppState>,
    Json(req): Json<BatchDeleteRequest>,
) -> Json<BatchOutcomeResponse> {
    let mut ok = Vec::new();
    let mut failed = Vec::new();

    for id in &req.ids {
        match state.coordinator.cancel(id).await {
            Ok(()) => ok.push(id.clone()),
            Err(e) => failed.push(BatchFailure {
                id: id.clone(),
                error: e.to_string(),
            }),
        }
    }

    Json(BatchOutcomeResponse { ok, failed })
}

async fn delete_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    match state.coordinator.cancel(&id).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

async fn get_queue(State(state): State<AppState>) -> Json<Vec<DownloadResponse>> {
    let rows = state
        .coordinator
        .storage()
        .list_downloads_by_status(QueueStatus::Queued)
        .await
        .unwrap_or_default();
    Json(rows.into_iter().map(row_to_response).collect())
}

async fn get_history(State(state): State<AppState>) -> Json<Vec<DownloadResponse>> {
    let rows = state
        .coordinator
        .storage()
        .get_history()
        .await
        .unwrap_or_default();
    Json(rows.into_iter().map(row_to_response).collect())
}

#[derive(Deserialize)]
struct ReorderRequest {
    /// Download IDs in desired order. Priority is set based on position.
    ids: Vec<String>,
}

async fn reorder_queue(
    State(state): State<AppState>,
    Json(req): Json<ReorderRequest>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    for (i, id) in req.ids.iter().enumerate() {
        // Higher position index = lower priority (executed later)
        let priority = -(i as i32);
        state
            .coordinator
            .set_priority(id, priority)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: e.to_string(),
                    }),
                )
            })?;
    }
    Ok(StatusCode::OK)
}

async fn delete_history(
    State(state): State<AppState>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    state
        .coordinator
        .storage()
        .clear_history()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Plugin handlers ---

async fn list_plugins(State(state): State<AppState>) -> Json<Vec<PluginResponse>> {
    let plugins = state.plugins.list_plugins().await;
    Json(plugins.into_iter().map(PluginResponse::from).collect())
}

async fn update_plugin(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdatePluginRequest>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    if let Some(enabled) = req.enabled {
        state.plugins.set_enabled(&id, enabled).await.map_err(|e| {
            (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;
    }
    Ok(StatusCode::OK)
}

// --- Plugin suggestion ---

/// `{"url": ...}` (one link, plugin-registry AC-17) or `{"urls": [...]}`
/// (a list, plugin-suggest-on-add).
///
/// A field given as `null` counts as given, so `{"url": .., "urls": null}`
/// is refused instead of read as the single form (AC-08).
#[derive(Deserialize)]
struct SuggestPluginRequest {
    #[serde(default, deserialize_with = "given")]
    url: Option<Option<String>>,
    #[serde(default, deserialize_with = "given")]
    urls: Option<Option<Vec<String>>>,
}

/// `Some(..)` for a field present in the body, `null` included.
fn given<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Serialize)]
struct SuggestPluginResponse {
    found: bool,
    plugin_id: Option<String>,
    plugin_name: Option<String>,
    install_command: Option<String>,
}

#[derive(Serialize)]
struct SuggestLinksResponse {
    suggestions: Vec<krake_plugin_runtime::registry::LinkSuggestion>,
}

/// Most links one list request may carry (plugin-suggest-on-add AC-08).
const MAX_SUGGEST_LINKS: usize = 1000;

async fn suggest_plugin(
    State(state): State<AppState>,
    Json(req): Json<SuggestPluginRequest>,
) -> Response {
    match (req.url, req.urls) {
        (Some(Some(url)), None) => suggest_one(&state, &url).await.into_response(),
        (None, Some(Some(urls))) if urls.len() <= MAX_SUGGEST_LINKS => {
            // An unavailable or unverified registry leaves only the
            // suggestions that need none (AC-07).
            let index = state.plugin_updater.load_index().await.ok();
            let installed = state.plugins.list_plugins().await;
            let suggestions = krake_plugin_runtime::registry::suggest_for_links(
                index.as_ref(),
                &installed,
                &urls,
            );
            Json(SuggestLinksResponse { suggestions }).into_response()
        }
        (None, Some(Some(_))) => {
            bad_request(format!("at most {MAX_SUGGEST_LINKS} links per request"))
        }
        _ => bad_request("give either url or urls, not null".into()),
    }
}

fn bad_request(error: String) -> Response {
    (StatusCode::BAD_REQUEST, Json(ErrorResponse { error })).into_response()
}

async fn suggest_one(state: &AppState, url: &str) -> Json<SuggestPluginResponse> {
    // The registry the server is configured with (URL and signature
    // verification), the same one installs and updates use.
    let index = state.plugin_updater.load_index().await;

    if let Ok(index) = index
        && let Some(plugin) = krake_plugin_runtime::registry::suggest_plugin_for_url(&index, url)
    {
        return Json(SuggestPluginResponse {
            found: true,
            plugin_id: Some(plugin.id.clone()),
            plugin_name: Some(plugin.name.clone()),
            install_command: Some(format!("krake plugins install {}", plugin.id)),
        });
    }

    Json(SuggestPluginResponse {
        found: false,
        plugin_id: None,
        plugin_name: None,
        install_command: None,
    })
}

// --- Usenet handlers ---

#[derive(Deserialize)]
struct NzbUploadRequest {
    nzb_data: String,
}

#[derive(Deserialize)]
struct AddUsenetServerRequest {
    name: String,
    host: String,
    port: u16,
    ssl: bool,
    username: String,
    password: String,
    connections: u32,
    priority: u32,
}

#[derive(Serialize)]
struct UsenetServerResponse {
    id: String,
    name: String,
    host: String,
    port: u16,
    ssl: bool,
    connections: u32,
    priority: u32,
}

#[derive(Deserialize)]
struct SetWatchDirRequest {
    path: String,
}

#[derive(Serialize)]
struct WatchDirResponse {
    path: String,
}

async fn upload_nzb(
    State(state): State<AppState>,
    Json(req): Json<NzbUploadRequest>,
) -> Result<(StatusCode, Json<AddResponse>), (StatusCode, Json<ErrorResponse>)> {
    if !state.coordinator.config().await.features.usenet {
        return Err((
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                error: "Usenet feature is disabled".into(),
            }),
        ));
    }

    let nzb = krake_core::protocol::usenet::nzb::parse_nzb(&req.nzb_data).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!("Invalid NZB: {e}"),
            }),
        )
    })?;

    let first_name = nzb
        .files
        .first()
        .map(|f| f.filename())
        .unwrap_or_else(|| "nzb-import".into());

    match state
        .coordinator
        .add_nzb_download(&first_name, &req.nzb_data, None)
        .await
    {
        Ok(id) => Ok((
            StatusCode::CREATED,
            Json(AddResponse {
                ids: vec![id.clone()],
                id,
            }),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

#[derive(Serialize)]
struct ContainerImportResponse {
    packages: usize,
    added: Vec<String>,
}

async fn upload_container(
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<ContainerImportResponse>), (StatusCode, Json<ErrorResponse>)> {
    let mut data: Option<Vec<u8>> = None;
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!("Invalid multipart body: {e}"),
            }),
        )
    })? {
        if field.name() == Some("file") {
            let bytes = field.bytes().await.map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse {
                        error: format!("Failed to read file field: {e}"),
                    }),
                )
            })?;
            data = Some(bytes.to_vec());
            break;
        }
    }

    let data = data.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "Missing 'file' field in multipart body".into(),
            }),
        )
    })?;

    let packages = krake_core::container::import_dlc(&data).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: format!("Invalid DLC: {e}"),
            }),
        )
    })?;

    let mut added = Vec::new();
    for pkg in &packages {
        for link in &pkg.links {
            if let Err(e) = guard_download_url(&link.url).await {
                tracing::warn!("DLC link {} rejected: {e}", link.url);
                continue;
            }
            match state
                .coordinator
                .add_download(&link.url, link.filename.clone())
                .await
            {
                Ok(id) => added.push(id),
                Err(e) => {
                    tracing::warn!("DLC link {} failed to queue: {e}", link.url);
                }
            }
        }
    }

    tracing::info!(
        "DLC imported: {} package(s), {} download(s) queued",
        packages.len(),
        added.len()
    );

    Ok((
        StatusCode::CREATED,
        Json(ContainerImportResponse {
            packages: packages.len(),
            added,
        }),
    ))
}

async fn list_usenet_downloads(
    State(state): State<AppState>,
) -> Result<Json<Vec<DownloadResponse>>, (StatusCode, Json<ErrorResponse>)> {
    if !state.coordinator.config().await.features.usenet {
        return Ok(Json(Vec::new()));
    }

    let rows = state
        .coordinator
        .storage()
        .list_downloads_by_protocol("usenet")
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;

    Ok(Json(live_responses(&state, rows).await))
}

async fn list_usenet_servers(
    State(state): State<AppState>,
) -> Result<Json<Vec<UsenetServerResponse>>, (StatusCode, Json<ErrorResponse>)> {
    if !state.coordinator.config().await.features.usenet {
        return Ok(Json(Vec::new()));
    }

    let rows = state
        .coordinator
        .storage()
        .list_usenet_servers()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;

    let servers = rows
        .into_iter()
        .map(|r| UsenetServerResponse {
            id: r.id,
            name: r.name,
            host: r.host,
            port: r.port,
            ssl: r.ssl,
            connections: r.connections,
            priority: r.priority,
        })
        .collect();
    Ok(Json(servers))
}

async fn add_usenet_server(
    State(state): State<AppState>,
    Json(req): Json<AddUsenetServerRequest>,
) -> Result<(StatusCode, Json<UsenetServerResponse>), (StatusCode, Json<ErrorResponse>)> {
    if !state.coordinator.config().await.features.usenet {
        return Err((
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                error: "Usenet feature is disabled".into(),
            }),
        ));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let row = krake_core::storage::UsenetServerRow {
        id: id.clone(),
        name: req.name.clone(),
        host: req.host.clone(),
        port: req.port,
        ssl: req.ssl,
        username: req.username,
        password: req.password,
        connections: req.connections,
        priority: req.priority,
        created_at: String::new(),
    };

    state
        .coordinator
        .storage()
        .insert_usenet_server(&row)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;

    Ok((
        StatusCode::CREATED,
        Json(UsenetServerResponse {
            id,
            name: req.name,
            host: req.host,
            port: req.port,
            ssl: req.ssl,
            connections: req.connections,
            priority: req.priority,
        }),
    ))
}

async fn delete_usenet_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    state
        .coordinator
        .storage()
        .delete_usenet_server(&id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_nzb_watch_dir(
    State(state): State<AppState>,
) -> Result<Json<WatchDirResponse>, (StatusCode, Json<ErrorResponse>)> {
    let path = state
        .coordinator
        .storage()
        .get_update_state("nzb_watch_dir")
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?
        .unwrap_or_default();
    Ok(Json(WatchDirResponse { path }))
}

async fn set_nzb_watch_dir(
    State(state): State<AppState>,
    Json(req): Json<SetWatchDirRequest>,
) -> Result<Json<WatchDirResponse>, (StatusCode, Json<ErrorResponse>)> {
    state
        .coordinator
        .storage()
        .set_update_state("nzb_watch_dir", &req.path)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;
    Ok(Json(WatchDirResponse { path: req.path }))
}

// --- Body-size limits for upload endpoints (audit finding #3) ---

/// Maximum size of an NZB JSON body. Real-world NZBs grow with article count;
/// 64 MiB comfortably handles even multi-thousand-article releases while
/// blocking obvious DoS payloads.
const MAX_NZB_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Maximum size of a DLC container upload. DLC files carry an AES-CBC-
/// encrypted XML link list; legitimate ones are kilobytes, never megabytes.
const MAX_DLC_BODY_BYTES: usize = 1024 * 1024;

// --- Unified config endpoint ---

/// Sentinel string substituted for secret fields in config responses. The UI
/// renders these as masked inputs ("••••") and round-trips them back on PUT;
/// `apply_secret_passthrough` preserves the on-disk value whenever the
/// sentinel arrives unchanged so non-secret edits don't accidentally wipe
/// credentials.
const REDACTED_SENTINEL: &str = "__redacted__";

/// Build a copy of `config` safe to return over the API. Plaintext secrets
/// (API tokens, GitHub PAT, NZBGet password, webhook signing secrets, the
/// admin password hash) are replaced with [`REDACTED_SENTINEL`] when set,
/// or left as `None`/empty when not configured.
fn redact_config(mut config: krake_core::config::Config) -> krake_core::config::Config {
    if config.server.api_token.is_some() {
        config.server.api_token = Some(REDACTED_SENTINEL.into());
    }
    if config.server.admin_password_hash.is_some() {
        config.server.admin_password_hash = Some(REDACTED_SENTINEL.into());
    }
    if !config.nzbget_api.password.is_empty() {
        config.nzbget_api.password = REDACTED_SENTINEL.into();
    }
    if !config.feedback.github_token.is_empty() {
        config.feedback.github_token = REDACTED_SENTINEL.into();
    }
    for hook in &mut config.webhooks {
        // Signing secrets are always set now; always mask.
        hook.secret = REDACTED_SENTINEL.into();
    }
    config
}

/// When a PUT request comes back with a secret field still equal to
/// [`REDACTED_SENTINEL`], that means the UI never saw the plaintext and is
/// just round-tripping the masked value — keep the existing on-disk secret
/// instead of overwriting it with the sentinel string.
fn apply_secret_passthrough(
    incoming: &mut krake_core::config::Config,
    existing: &krake_core::config::Config,
) {
    if incoming.server.api_token.as_deref() == Some(REDACTED_SENTINEL) {
        incoming.server.api_token = existing.server.api_token.clone();
    }
    if incoming.server.admin_password_hash.as_deref() == Some(REDACTED_SENTINEL) {
        incoming.server.admin_password_hash = existing.server.admin_password_hash.clone();
    }
    if incoming.nzbget_api.password == REDACTED_SENTINEL {
        incoming.nzbget_api.password = existing.nzbget_api.password.clone();
    }
    if incoming.feedback.github_token == REDACTED_SENTINEL {
        incoming.feedback.github_token = existing.feedback.github_token.clone();
    }
    // Webhooks are matched by id; if a hook with the same id already exists
    // and the incoming secret is the sentinel, restore the previous secret.
    for hook in &mut incoming.webhooks {
        if hook.secret == REDACTED_SENTINEL {
            // Restore the previous secret if we know it; otherwise generate a
            // fresh one so an endpoint can never end up with the sentinel as
            // its literal signing key.
            hook.secret = existing
                .webhooks
                .iter()
                .find(|h| h.id == hook.id)
                .map(|h| h.secret.clone())
                .unwrap_or_else(krake_core::config::generate_webhook_secret);
        }
    }
}

async fn get_config(State(state): State<AppState>) -> Json<krake_core::config::Config> {
    let config = state.coordinator.config().await;
    Json(with_effective_auth_mode(&state, redact_config(config)))
}

/// Report the login mode in effect: the environment's, flagged as such
/// (spec `local-auth-bypass`, AC-09).
fn with_effective_auth_mode(
    state: &AppState,
    mut config: krake_core::config::Config,
) -> krake_core::config::Config {
    if let Some(mode) = state.auth_mode_env {
        config.server.auth_mode = mode.as_str().into();
        config.server.auth_mode_from_env = true;
    }
    config
}

/// Check and normalize the login mode of a config about to be stored
/// (spec `local-auth-bypass`, AC-04, AC-09, AC-10).
fn check_auth_mode(
    state: &AppState,
    incoming: &mut krake_core::config::Config,
    existing: &krake_core::config::Config,
) -> Result<(), String> {
    use krake_core::config::AuthMode;
    let sent = AuthMode::parse(&incoming.server.auth_mode).ok_or_else(|| {
        format!(
            "server.auth_mode: unknown value \"{}\" (allowed: {})",
            incoming.server.auth_mode,
            AuthMode::ALLOWED
        )
    })?;
    incoming.server.auth_mode_from_env = false;
    let mode = match state.auth_mode_env {
        Some(env) if env != sent => {
            return Err(format!(
                "server.auth_mode is set to \"{}\" by KRAKE_AUTH_MODE and cannot be changed here",
                env.as_str()
            ));
        }
        Some(env) => {
            // The document as read carries the environment's mode; keep the
            // file's own value.
            incoming.server.auth_mode = existing.server.auth_mode.clone();
            env
        }
        None => {
            incoming.server.auth_mode = sent.as_str().into();
            sent
        }
    };
    if mode == AuthMode::Never && !(state.bind_is_loopback && incoming.server.is_bind_loopback()) {
        return Err(format!(
            "server.auth_mode \"never\" needs a loopback bind (127.0.0.1, ::1 or localhost); \
             server.bind is \"{}\"",
            incoming.server.bind
        ));
    }
    Ok(())
}

async fn put_config(
    State(state): State<AppState>,
    Json(mut new_config): Json<krake_core::config::Config>,
) -> Result<Json<krake_core::config::Config>, (StatusCode, Json<ErrorResponse>)> {
    // One change at a time, each checked against the config it replaces.
    let _change = state.config_lock.lock().await;
    // Restore secrets the UI never saw so a "save settings" round-trip from
    // a masked GET response cannot accidentally erase credentials.
    let existing = state.coordinator.config().await;
    apply_secret_passthrough(&mut new_config, &existing);
    // The admin login changes only through `PUT /account` (spec
    // `change-credentials`, AC-10, AC-11): a config read before a login
    // change must not undo it when saved.
    new_config.server.admin_username = existing.server.admin_username.clone();
    new_config.server.admin_password_hash = existing.server.admin_password_hash.clone();
    check_auth_mode(&state, &mut new_config, &existing)
        .map_err(|error| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error })))?;

    // Save to TOML file
    new_config.save(&state.config_path).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
    })?;

    // Update runtime state (bandwidth limiter, retry policy, etc.)
    state.coordinator.update_config(new_config.clone()).await;

    // Keep the webhook dispatcher in sync with the persisted config so hooks
    // added/edited via PUT /config actually fire (and removed ones stop).
    state
        .webhook_dispatcher
        .set_endpoints(new_config.webhooks.clone())
        .await;

    // Sockets let in without a login check themselves against the new config.
    state.config_epoch.send_modify(|epoch| *epoch += 1);

    tracing::info!("Config updated and saved to {:?}", state.config_path);
    Ok(Json(with_effective_auth_mode(
        &state,
        redact_config(new_config),
    )))
}

// --- RSS feed handlers (feature-gated) ---

#[derive(Serialize)]
struct RssFeedResponse {
    id: String,
    name: String,
    url: String,
    category: String,
    interval_minutes: u32,
    enabled: bool,
    last_check: Option<String>,
    last_error: Option<String>,
}

#[derive(Deserialize)]
struct AddRssFeedRequest {
    name: String,
    url: String,
    #[serde(default)]
    category: String,
    #[serde(default = "default_rss_interval")]
    interval_minutes: u32,
}

fn default_rss_interval() -> u32 {
    15
}

async fn list_rss_feeds(
    State(state): State<AppState>,
) -> Result<Json<Vec<RssFeedResponse>>, (StatusCode, Json<ErrorResponse>)> {
    if !state.coordinator.config().await.features.rss_feeds {
        return Ok(Json(Vec::new()));
    }

    let rows = state
        .coordinator
        .storage()
        .list_rss_feeds()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;

    Ok(Json(
        rows.into_iter()
            .map(|r| RssFeedResponse {
                id: r.id,
                name: r.name,
                url: r.url,
                category: r.category,
                interval_minutes: r.interval_minutes,
                enabled: r.enabled,
                last_check: r.last_check,
                last_error: r.last_error,
            })
            .collect(),
    ))
}

async fn add_rss_feed(
    State(state): State<AppState>,
    Json(req): Json<AddRssFeedRequest>,
) -> Result<(StatusCode, Json<RssFeedResponse>), (StatusCode, Json<ErrorResponse>)> {
    if !state.coordinator.config().await.features.rss_feeds {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "RSS feeds feature is disabled. Enable it in Settings.".into(),
            }),
        ));
    }

    // SSRF guard: refuse RSS feeds whose URL points at non-public targets
    // (loopback, RFC1918, link-local, cloud metadata, …) or non-http(s)
    // schemes. Without this, a privileged user could turn the feed poller
    // into an internal scanner.
    crate::net_guard::validate_outbound_url(&req.url, false)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!("RSS feed URL rejected: {e}"),
                }),
            )
        })?;

    let id = uuid::Uuid::new_v4().to_string();
    let row = krake_core::storage::RssFeedRow {
        id: id.clone(),
        name: req.name.clone(),
        url: req.url.clone(),
        category: req.category.clone(),
        interval_minutes: req.interval_minutes,
        enabled: true,
        last_check: None,
        last_error: None,
        created_at: String::new(),
    };

    state
        .coordinator
        .storage()
        .insert_rss_feed(&row)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;

    Ok((
        StatusCode::CREATED,
        Json(RssFeedResponse {
            id,
            name: req.name,
            url: req.url,
            category: req.category,
            interval_minutes: req.interval_minutes,
            enabled: true,
            last_check: None,
            last_error: None,
        }),
    ))
}

async fn delete_rss_feed(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    state
        .coordinator
        .storage()
        .delete_rss_feed(&id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Captcha handlers ---

async fn list_pending_captchas(State(state): State<AppState>) -> Json<serde_json::Value> {
    let pending = state.captcha_manager.list_pending().await;
    Json(serde_json::to_value(pending).unwrap_or_default())
}

#[derive(Deserialize)]
struct SolveCaptchaRequest {
    answer: String,
}

async fn solve_captcha(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SolveCaptchaRequest>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    state
        .captcha_manager
        .submit_solution(&id, &req.answer)
        .await
        .map_err(|e| {
            (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;
    Ok(StatusCode::OK)
}

async fn cancel_captcha(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<ErrorResponse>)> {
    state.captcha_manager.cancel(&id).await.map_err(|e| {
        (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
    })?;
    Ok(StatusCode::OK)
}

// --- Webhook handlers ---

/// Persist the current in-memory webhook set to the config file (so it
/// survives a restart) and refresh the coordinator's runtime config. Keeps the
/// two sources of truth — the dispatcher and `config.webhooks` — in sync;
/// previously create/delete only touched the dispatcher, so hooks vanished on
/// restart and `GET /config` disagreed with `GET /webhooks`.
async fn persist_webhooks(state: &AppState) {
    // Same queue as `PUT /config`: a stale snapshot written here must never
    // undo a concurrent config change (spec `local-auth-bypass`, AC-11).
    let _change = state.config_lock.lock().await;
    let endpoints = state.webhook_dispatcher.list_endpoints().await;
    let mut config = state.coordinator.config().await;
    config.webhooks = endpoints;
    // Best-effort: the webhook is already live in the dispatcher, so a save
    // failure (e.g. read-only fs) must not fail the request — just log it. A
    // valid production config always saves cleanly.
    if let Err(e) = config.save(&state.config_path) {
        tracing::error!("Failed to persist webhooks to config: {e}");
        return;
    }
    state.coordinator.update_config(config).await;
    state.config_epoch.send_modify(|epoch| *epoch += 1);
}

async fn list_webhooks(State(state): State<AppState>) -> Json<serde_json::Value> {
    let mut endpoints = state.webhook_dispatcher.list_endpoints().await;
    // Never expose the plaintext signing secret in a listing — the operator
    // only sees it once, in the create response. Mask it like the config route.
    for hook in &mut endpoints {
        hook.secret = REDACTED_SENTINEL.into();
    }
    Json(serde_json::to_value(endpoints).unwrap_or_default())
}

#[derive(Deserialize)]
struct CreateWebhookRequest {
    name: String,
    url: String,
    secret: Option<String>,
    events: Option<Vec<String>>,
}

async fn create_webhook(
    State(state): State<AppState>,
    Json(req): Json<CreateWebhookRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<ErrorResponse>)> {
    // SSRF guard: webhook URLs are operator-supplied. Without validation, a
    // privileged user could register http://169.254.169.254/ (cloud metadata)
    // or http://10.0.0.1/admin and have the server probe / exfiltrate.
    crate::net_guard::validate_outbound_url(&req.url, false)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: format!("Webhook URL rejected: {e}"),
                }),
            )
        })?;

    // Signing is mandatory. If the caller didn't supply a secret, generate a
    // random one server-side so the endpoint is always signed. The plaintext
    // secret is returned once in this response (and never again by the listing
    // route) so the operator can configure verification on the receiver.
    let secret = req
        .secret
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(krake_core::config::generate_webhook_secret);

    let endpoint = krake_core::config::WebhookEndpoint {
        id: uuid::Uuid::new_v4().to_string(),
        name: req.name,
        url: req.url,
        secret,
        events: req.events.unwrap_or_else(|| vec!["*".into()]),
        enabled: true,
        retry_count: 3,
        retry_delay_secs: 10,
    };
    let resp = serde_json::to_value(&endpoint).unwrap_or_default();
    state.webhook_dispatcher.add_endpoint(endpoint).await;
    persist_webhooks(&state).await;
    Ok((StatusCode::CREATED, Json(resp)))
}

async fn delete_webhook(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, StatusCode> {
    if state.webhook_dispatcher.remove_endpoint(&id).await {
        persist_webhooks(&state).await;
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

#[derive(Serialize)]
struct TestWebhookResponse {
    status: u16,
}

async fn test_webhook(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<TestWebhookResponse>, (StatusCode, Json<ErrorResponse>)> {
    match state.webhook_dispatcher.send_test(&id).await {
        Ok(status) => Ok(Json(TestWebhookResponse { status })),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )),
    }
}

/// Rows as API responses, with the live progress of running transfers.
async fn live_responses(
    state: &AppState,
    mut rows: Vec<krake_core::storage::DownloadRow>,
) -> Vec<DownloadResponse> {
    state.coordinator.overlay_live_progress(&mut rows).await;
    rows.into_iter().map(row_to_response).collect()
}

fn row_to_response(row: krake_core::storage::DownloadRow) -> DownloadResponse {
    DownloadResponse {
        id: row.id,
        url: row.url,
        protocol: row.protocol,
        filename: row.filename,
        filesize: row.filesize,
        status: row.status,
        priority: row.priority,
        bytes_downloaded: row.bytes_downloaded,
        speed: row.speed_current,
        error: row.error_message,
        created_at: row.created_at,
    }
}

#[cfg(test)]
mod config_redact_tests {
    use super::*;
    use krake_core::config::{Config, WebhookEndpoint};

    fn config_with_secrets() -> Config {
        let mut cfg = Config::default();
        cfg.server.api_token = Some("ApiTokenAbc123".into());
        cfg.server.admin_password_hash = Some("$argon2id$v=19$...".into());
        cfg.nzbget_api.password = "nzbpass".into();
        cfg.feedback.github_token = "ghp_realtoken".into();
        cfg.webhooks.push(WebhookEndpoint {
            id: "hook-1".into(),
            name: "test".into(),
            url: "https://example.com".into(),
            secret: "hmacsecret".into(),
            events: vec!["*".into()],
            enabled: true,
            retry_count: 3,
            retry_delay_secs: 10,
        });
        cfg
    }

    #[test]
    fn redact_replaces_every_secret_field() {
        let redacted = redact_config(config_with_secrets());
        assert_eq!(
            redacted.server.api_token.as_deref(),
            Some(REDACTED_SENTINEL)
        );
        assert_eq!(
            redacted.server.admin_password_hash.as_deref(),
            Some(REDACTED_SENTINEL)
        );
        assert_eq!(redacted.nzbget_api.password, REDACTED_SENTINEL);
        assert_eq!(redacted.feedback.github_token, REDACTED_SENTINEL);
        assert_eq!(redacted.webhooks[0].secret, REDACTED_SENTINEL);
    }

    #[test]
    fn redact_leaves_unset_fields_unset() {
        let redacted = redact_config(Config::default());
        assert!(redacted.server.api_token.is_none());
        assert!(redacted.server.admin_password_hash.is_none());
        assert_eq!(redacted.nzbget_api.password, "");
        assert_eq!(redacted.feedback.github_token, "");
        assert!(redacted.webhooks.is_empty());
    }

    #[test]
    fn redacted_response_does_not_serialize_real_secrets() {
        // Belt-and-braces: serialise the redacted config to JSON and grep
        // for the plaintext secret values. They must not appear anywhere.
        let cfg = config_with_secrets();
        let redacted = redact_config(cfg);
        let json = serde_json::to_string(&redacted).expect("serialise");
        for needle in [
            "ApiTokenAbc123",
            "$argon2id$v=19$",
            "nzbpass",
            "ghp_realtoken",
            "hmacsecret",
        ] {
            assert!(
                !json.contains(needle),
                "redacted config still contains plaintext '{needle}': {json}"
            );
        }
    }

    #[test]
    fn passthrough_restores_sentinel_secrets_on_put() {
        let existing = config_with_secrets();
        let mut incoming = redact_config(existing.clone());
        // The UI hands the masked sentinel back to us unchanged.
        apply_secret_passthrough(&mut incoming, &existing);
        assert_eq!(incoming.server.api_token, existing.server.api_token);
        assert_eq!(
            incoming.server.admin_password_hash,
            existing.server.admin_password_hash
        );
        assert_eq!(incoming.nzbget_api.password, existing.nzbget_api.password);
        assert_eq!(
            incoming.feedback.github_token,
            existing.feedback.github_token
        );
        assert_eq!(incoming.webhooks[0].secret, existing.webhooks[0].secret);
    }

    #[test]
    fn passthrough_accepts_real_replacement_values() {
        let existing = config_with_secrets();
        let mut incoming = config_with_secrets();
        incoming.feedback.github_token = "ghp_replaced".into();
        incoming.nzbget_api.password = "newpass".into();
        apply_secret_passthrough(&mut incoming, &existing);
        // Non-sentinel secrets must come through unchanged so operators
        // can actually rotate them.
        assert_eq!(incoming.feedback.github_token, "ghp_replaced");
        assert_eq!(incoming.nzbget_api.password, "newpass");
    }
}

#[cfg(test)]
mod plugin_response_tests {
    use super::*;
    use krake_plugin_runtime::types::{PluginMeta, PluginPermissions};

    fn meta(domains: Option<Vec<String>>) -> PluginMeta {
        PluginMeta {
            id: "rd".into(),
            name: "RD".into(),
            version: "1.0.0".into(),
            url_pattern: ".*".into(),
            file_path: "/p/plugin.ts".into(),
            enabled: true,
            description: None,
            author: None,
            plugin_type: Default::default(),
            api_version: 1,
            permissions: PluginPermissions { domains },
            failing: false,
        }
    }

    #[test]
    fn plugin_response_carries_api_version_and_permissions() {
        let scoped = meta(Some(vec!["api.real-debrid.com".into()]));
        let json = serde_json::to_value(PluginResponse::from(scoped)).unwrap();
        assert_eq!(json["api_version"], 1);
        assert_eq!(json["permissions"]["domains"][0], "api.real-debrid.com");

        // An unscoped plugin serializes `domains: null`, which the UI flags.
        let json = serde_json::to_value(PluginResponse::from(meta(None))).unwrap();
        assert!(json["permissions"]["domains"].is_null());
    }
}
