//! Library of the `krake-server` crate — the API router, middleware and background tasks.
//! Shared by the `krake-server` binary (`main.rs`) and the integration tests.

pub mod account;
pub mod api;
pub mod auth;
pub mod background;
pub mod clicknload;
pub mod desktop;
pub mod desktop_session;
pub mod embedded;
pub mod feedback;
pub mod local_auth;
pub mod login;
pub mod net_guard;
pub mod nzbget_api;
mod security_headers;
pub use security_headers::security_headers as security_headers_layer;
pub mod pairing;
pub mod password;
pub mod resolver;
pub mod setup;
pub mod static_files;
pub mod update_api;
pub mod webhooks;
pub mod ws;

use std::path::PathBuf;
use std::sync::Arc;

use krake_core::captcha::CaptchaManager;
use krake_core::config::Config;
use krake_core::coordinator::Coordinator;
use krake_core::storage::Storage;
use krake_plugin_runtime::loader::PluginLoader;
use krake_plugin_runtime::sandbox::SandboxLimits;
use krake_plugin_runtime::updater::PluginUpdater;

/// Build the full application state suitable for testing.
/// Uses in-memory storage and a no-discover plugin loader.
pub fn build_test_state(config: Config) -> api::AppState {
    // The configured registry, like `main.rs`, without an on-disk cache so
    // tests never share or leave behind an index.
    let mut registry_config = krake_plugin_runtime::registry::RegistryConfig::for_index(
        config.update.plugin_registry_url.clone(),
        false,
    );
    registry_config.cache_path = None;
    build_test_state_with_registry(config, registry_config)
}

/// [`build_test_state`] with an explicit registry configuration (for tests
/// that pin a signing key).
pub fn build_test_state_with_registry(
    config: Config,
    registry_config: krake_plugin_runtime::registry::RegistryConfig,
) -> api::AppState {
    build_test_state_full(config, registry_config, Vec::new())
}

/// [`build_test_state`] with URL resolvers wired into the coordinator (for
/// tests of what an add queues).
pub fn build_test_state_with_resolvers(
    config: Config,
    resolvers: Vec<Arc<dyn krake_core::protocol::UrlResolver>>,
) -> api::AppState {
    let mut registry_config = krake_plugin_runtime::registry::RegistryConfig::for_index(
        config.update.plugin_registry_url.clone(),
        false,
    );
    registry_config.cache_path = None;
    build_test_state_full(config, registry_config, resolvers)
}

fn build_test_state_full(
    config: Config,
    registry_config: krake_plugin_runtime::registry::RegistryConfig,
    resolvers: Vec<Arc<dyn krake_core::protocol::UrlResolver>>,
) -> api::AppState {
    let storage = Storage::open_memory().expect("Failed to open in-memory storage");
    let mut coordinator = Coordinator::new(config.clone(), storage);
    coordinator.set_resolvers(resolvers);
    let coordinator = Arc::new(coordinator);

    let http_client = reqwest::Client::builder()
        .user_agent("krake-test")
        .build()
        .expect("Failed to build HTTP client");

    let captcha_manager = Arc::new(CaptchaManager::new(
        coordinator.event_sender(),
        &config.captcha,
    ));

    let plugin_loader = Arc::new(
        PluginLoader::new(PathBuf::from("plugins"), SandboxLimits::default())
            .expect("Failed to init plugin loader"),
    );

    let plugin_updater = Arc::new(PluginUpdater::new(
        registry_config,
        http_client.clone(),
        plugin_loader.clone(),
    ));

    let webhook_dispatcher = Arc::new(webhooks::WebhookDispatcher::new(Vec::new()));

    let config_path =
        std::env::temp_dir().join(format!("krake-test-config-{}.toml", uuid::Uuid::new_v4()));

    api::AppState {
        coordinator,
        plugins: plugin_loader,
        plugin_updater,
        http_client,
        captcha_manager,
        webhook_dispatcher,
        config_path,
        auth_mode_env: None,
        bind_is_loopback: config.server.is_bind_loopback(),
        config_lock: Arc::new(tokio::sync::Mutex::new(())),
        config_epoch: Arc::new(tokio::sync::watch::channel(0).0),
        desktop_updater: None,
    }
}

/// Check the login mode at startup (spec `local-auth-bypass`, AC-04, AC-10)
/// and return the one `KRAKE_AUTH_MODE` sets, if any. An empty or blank
/// `env` counts as unset. Errors name the value and the allowed values, or
/// the bind address `never` cannot run on.
pub fn resolve_auth_mode(
    config: &Config,
    env: Option<&str>,
) -> Result<Option<krake_core::config::AuthMode>, String> {
    use krake_core::config::AuthMode;
    let env_mode = match env.map(str::trim).filter(|v| !v.is_empty()) {
        None => None,
        Some(value) => Some(AuthMode::parse(value).ok_or_else(|| {
            format!(
                "KRAKE_AUTH_MODE: unknown value \"{value}\" (allowed: {})",
                AuthMode::ALLOWED
            )
        })?),
    };
    let file_mode = AuthMode::parse(&config.server.auth_mode).ok_or_else(|| {
        format!(
            "server.auth_mode: unknown value \"{}\" (allowed: {})",
            config.server.auth_mode,
            AuthMode::ALLOWED
        )
    })?;
    if env_mode.unwrap_or(file_mode) == AuthMode::Never && !config.server.is_bind_loopback() {
        let setting = if env_mode.is_some() {
            "KRAKE_AUTH_MODE"
        } else {
            "server.auth_mode"
        };
        return Err(format!(
            "{setting} \"never\" needs a loopback bind (127.0.0.1, ::1 or localhost), \
             but server.bind is \"{}\"",
            config.server.bind
        ));
    }
    Ok(env_mode)
}

/// Build the full Axum router for testing (API + WS, no static files).
pub fn build_test_router(state: api::AppState) -> axum::Router {
    api::router(state.clone()).merge(ws::ws_router(state.clone()))
}

/// Build the full router including setup / login / pairing routes and the
/// auth + setup-guard middleware, matching production wiring. Used by the
/// end-to-end integration tests.
pub async fn build_full_test_router(
    state: api::AppState,
    setup_pin: Option<String>,
    bind_is_loopback: bool,
) -> axum::Router {
    let config = state.coordinator.config().await;
    let auth_state = auth::AuthState::new(
        state.clone(),
        config.server.api_token.clone(),
        setup_pin,
        config.server.setup_complete,
        bind_is_loopback,
    );
    let auth_layer = axum::middleware::from_fn_with_state(auth_state.clone(), auth::require_auth);
    let setup_guard_layer =
        axum::middleware::from_fn_with_state(auth_state.clone(), auth::setup_guard);

    let protected = api::router(state.clone())
        .merge(ws::ws_router(state.clone()))
        .layer(auth_layer);

    let open = setup::setup_router(state.clone(), auth_state.clone())
        .merge(login::login_router(state.clone(), auth_state.clone()))
        .merge(account::account_router(state.clone(), auth_state.clone()))
        .merge(pairing::pairing_router(state.clone(), auth_state.clone()));

    protected.merge(open).layer(setup_guard_layer)
}
