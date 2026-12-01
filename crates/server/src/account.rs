//! `PUT /api/v1/account` — change the admin username, password or both
//! (spec `change-credentials`).
//!
//! Body `{ "username"?: string, "password"?: string }`, answer
//! `200 { "username": "<current>" }`. A browser session, a desktop session or
//! a request the login mode lets in may change the login; API tokens and the
//! pre-shared token may not (AC-08). After a change every browser session of
//! the old admin username is signed out except the one that made it (AC-06),
//! and the admin's downloads move to the new username (AC-15).

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::put,
};
use serde::Deserialize;

use crate::api::AppState;
use crate::auth::{AuthState, Principal};
use crate::desktop_session::DESKTOP_PRINCIPAL;
use crate::password;

/// Longest username accepted, in UTF-8 bytes.
pub const MAX_USERNAME_BYTES: usize = 256;
/// Shortest password accepted, in UTF-8 bytes (the setup wizard's rule).
pub const MIN_PASSWORD_BYTES: usize = 8;
/// Longest password accepted, in UTF-8 bytes; bounds the hashing work.
pub const MAX_PASSWORD_BYTES: usize = 1024;

#[derive(Deserialize)]
struct ChangeRequest {
    username: Option<String>,
    password: Option<String>,
}

/// The account route, behind `require_auth`.
pub fn account_router(state: AppState, auth: AuthState) -> Router {
    let auth_layer = axum::middleware::from_fn_with_state(auth, crate::auth::require_auth);
    Router::new()
        .route("/api/v1/account", put(change).route_layer(auth_layer))
        .with_state(state)
}

fn refuse(status: StatusCode, code: &str) -> Response {
    (status, Json(serde_json::json!({ "error": code }))).into_response()
}

/// Whether `name` (already trimmed) may become the admin username (AC-05).
fn username_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_USERNAME_BYTES
        && !name.chars().any(char::is_control)
        && name != DESKTOP_PRINCIPAL
}

/// Whether `password` (non-empty) may become the admin password (AC-05).
fn password_ok(password: &str) -> bool {
    (MIN_PASSWORD_BYTES..=MAX_PASSWORD_BYTES).contains(&password.len())
}

async fn change(
    State(app): State<AppState>,
    principal: Option<axum::Extension<Principal>>,
    body: Bytes,
) -> Response {
    // Only a person at a browser (or let in by the login mode) may change
    // the login; a leaked script token may not take over the account.
    let principal = principal.map(|axum::Extension(p)| p);
    let keep_session = match &principal {
        Some(Principal::Session { session_id, .. }) => Some(session_id.clone()),
        Some(Principal::Local { .. }) => None,
        Some(Principal::ApiToken { .. } | Principal::Preshared) | None => {
            return refuse(StatusCode::FORBIDDEN, "forbidden_principal");
        }
    };

    let Ok(req) = serde_json::from_slice::<ChangeRequest>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_body");
    };
    let username = req.username.as_deref().map(str::trim);
    if let Some(name) = username
        && !username_ok(name)
    {
        return refuse(StatusCode::BAD_REQUEST, "invalid_username");
    }
    let password = req.password.filter(|p| !p.is_empty());
    if let Some(p) = &password
        && !password_ok(p)
    {
        return refuse(StatusCode::BAD_REQUEST, "invalid_password");
    }

    // Hash before taking the config lock: Argon2 is slow on purpose.
    let hash = match password.as_deref().map(password::hash_password).transpose() {
        Ok(hash) => hash,
        Err(e) => {
            tracing::error!("account: hash failed: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    // Same queue as every other config write: neither undone by nor undoing
    // a concurrent `PUT /config` (AC-11).
    let _change = app.config_lock.lock().await;
    let storage = app.coordinator.storage();
    // A session signed out by a change that finished while this request
    // waited for the lock changes nothing.
    if let Some(sid) = &keep_session
        && !matches!(storage.get_session(sid).await, Ok(Some(_)))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut cfg = app.coordinator.config().await;
    let Some(old_username) = cfg.server.admin_username.clone() else {
        return refuse(StatusCode::CONFLICT, "setup_required");
    };
    let new_username = username
        .filter(|name| *name != old_username)
        .map(str::to_string);
    if new_username.is_none() && hash.is_none() {
        return Json(serde_json::json!({ "username": old_username })).into_response();
    }
    if let Some(name) = &new_username {
        cfg.server.admin_username = Some(name.clone());
    }
    if let Some(hash) = hash {
        cfg.server.admin_password_hash = Some(hash);
    }
    if let Err(e) = cfg.save(&app.config_path) {
        tracing::error!("account: config save failed: {e}");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    app.coordinator.update_config(cfg.clone()).await;

    // The session that made the change stays only if it is one of the
    // admin's; a desktop session is not touched either way.
    let keep_admin_session = match &principal {
        Some(Principal::Session {
            username,
            session_id,
        }) if *username == old_username => Some(session_id.as_str()),
        _ => None,
    };
    if let Err(e) = storage
        .delete_sessions_of_user(&old_username, keep_admin_session)
        .await
    {
        tracing::error!("account: signing out the other sessions failed: {e}");
    }
    if let Some(name) = &new_username {
        if let Some(sid) = keep_admin_session
            && let Err(e) = storage.rename_session_user(sid, name).await
        {
            tracing::error!("account: moving the session to the new username failed: {e}");
        }
        if let Err(e) = app
            .coordinator
            .rename_download_owner(&old_username, name)
            .await
        {
            tracing::error!("account: moving the downloads to the new username failed: {e}");
        }
    }
    // Open sockets check their login again (signed out ones close, the
    // renamed one follows the new name).
    app.config_epoch.send_modify(|epoch| *epoch += 1);
    tracing::info!("Admin login changed");

    let current = cfg.server.admin_username.unwrap_or_default();
    Json(serde_json::json!({ "username": current })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_rules() {
        assert!(username_ok("admin"));
        assert!(username_ok("Jürgen"));
        assert!(username_ok(&"a".repeat(MAX_USERNAME_BYTES)));
        assert!(!username_ok(""));
        assert!(!username_ok(&"a".repeat(MAX_USERNAME_BYTES + 1)));
        assert!(!username_ok("a\u{7f}b"));
        assert!(!username_ok("desktop"));
    }

    #[test]
    fn password_rules() {
        assert!(password_ok("12345678"));
        assert!(password_ok(" spaced "));
        assert!(!password_ok("1234567"));
        assert!(password_ok(&"p".repeat(MAX_PASSWORD_BYTES)));
        assert!(!password_ok(&"p".repeat(MAX_PASSWORD_BYTES + 1)));
    }
}
