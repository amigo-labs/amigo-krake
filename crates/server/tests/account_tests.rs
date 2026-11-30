//! Changing the admin login, end to end (spec `change-credentials`).
//!
//! Every test starts a real server whose setup is complete, with the admin
//! `admin` / `old-password` and a pre-shared token, and talks to it like
//! browsers and scripts do.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::StreamExt;
use krake_core::config::Config;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

const PRESHARED: &str = "preshared-token-for-tests";
const OLD_USER: &str = "admin";
const OLD_PASSWORD: &str = "old-password";

struct Server {
    addr: SocketAddr,
    state: krake_server::api::AppState,
}

fn init_tracing_once() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("krake_server=debug")
            .with_test_writer()
            .try_init();
    });
}

async fn spawn_with(tweak: impl FnOnce(&mut Config)) -> Server {
    init_tracing_once();
    let mut config = Config::default();
    config.server.bind = "0.0.0.0:0".into();
    config.server.setup_complete = true;
    config.server.api_token = Some(PRESHARED.into());
    config.server.admin_username = Some(OLD_USER.into());
    config.server.admin_password_hash =
        Some(krake_server::password::hash_password(OLD_PASSWORD).unwrap());
    tweak(&mut config);
    let bind_is_loopback = config.server.is_bind_loopback();

    let state = krake_server::build_test_state(config);
    let app = krake_server::build_full_test_router(state.clone(), None, bind_is_loopback).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    Server { addr, state }
}

async fn spawn() -> Server {
    spawn_with(|_| {}).await
}

/// A browser: keeps its own cookies.
fn browser() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    async fn login_status(&self, c: &reqwest::Client, user: &str, password: &str) -> u16 {
        c.post(self.url("/api/v1/login"))
            .json(&serde_json::json!({ "username": user, "password": password }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    /// A browser signed in as the admin.
    async fn signed_in(&self) -> reqwest::Client {
        let c = browser();
        assert_eq!(self.login_status(&c, OLD_USER, OLD_PASSWORD).await, 200);
        c
    }

    async fn change(
        &self,
        c: &reqwest::Client,
        body: serde_json::Value,
    ) -> (u16, serde_json::Value) {
        let res = c
            .put(self.url("/api/v1/account"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        let body = res.json().await.unwrap_or(serde_json::Value::Null);
        (status, body)
    }

    async fn status_of(&self, c: &reqwest::Client, path: &str) -> u16 {
        c.get(self.url(path))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    async fn me(&self, c: &reqwest::Client) -> serde_json::Value {
        c.get(self.url("/api/v1/me"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn stored_login(&self) -> (Option<String>, Option<String>) {
        let cfg = self.state.coordinator.config().await;
        (cfg.server.admin_username, cfg.server.admin_password_hash)
    }

    async fn get_config(&self) -> serde_json::Value {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(self.url("/api/v1/config"))
            .bearer_auth(PRESHARED)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn put_config(&self, config: &serde_json::Value) -> u16 {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .put(self.url("/api/v1/config"))
            .bearer_auth(PRESHARED)
            .json(config)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

#[tokio::test]
async fn ac01_a_new_password_replaces_the_old_one() {
    let s = spawn().await;
    let c = s.signed_in().await;
    let (status, body) = s
        .change(&c, serde_json::json!({ "password": "new-password" }))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["username"], OLD_USER);

    assert_eq!(
        s.login_status(&browser(), OLD_USER, "new-password").await,
        200
    );
    assert_eq!(
        s.login_status(&browser(), OLD_USER, OLD_PASSWORD).await,
        401
    );
    // The file holds the new login too, not just the running server.
    let on_disk = Config::load(&s.state.config_path).unwrap();
    assert_eq!(on_disk.server.admin_password_hash, s.stored_login().await.1);
}

#[tokio::test]
async fn ac02_a_new_username_keeps_the_password() {
    let s = spawn().await;
    let c = s.signed_in().await;
    let (status, body) = s
        .change(&c, serde_json::json!({ "username": "chief" }))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["username"], "chief");

    assert_eq!(s.login_status(&browser(), "chief", OLD_PASSWORD).await, 200);
    assert_eq!(
        s.login_status(&browser(), OLD_USER, OLD_PASSWORD).await,
        401
    );
}

#[tokio::test]
async fn ac03_username_and_password_change_together() {
    let s = spawn().await;
    let c = s.signed_in().await;
    let (status, _) = s
        .change(
            &c,
            serde_json::json!({ "username": "chief", "password": "new-password" }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        s.login_status(&browser(), "chief", "new-password").await,
        200
    );
    assert_eq!(s.login_status(&browser(), "chief", OLD_PASSWORD).await, 401);
    assert_eq!(
        s.login_status(&browser(), OLD_USER, "new-password").await,
        401
    );
}

#[tokio::test]
async fn ac04_whitespace_and_missing_fields_keep_what_is_stored() {
    let s = spawn().await;
    let c = s.signed_in().await;
    let other = s.signed_in().await;
    let before = s.stored_login().await;

    // Same username after trimming, empty password: nothing changes, and
    // nobody is signed out.
    let (status, body) = s
        .change(
            &c,
            serde_json::json!({ "username": "  admin \t", "password": "" }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["username"], OLD_USER);
    let (status, _) = s.change(&c, serde_json::json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(s.stored_login().await, before);
    assert_eq!(s.status_of(&other, "/api/v1/downloads").await, 200);

    // A new username is stored trimmed; the password stays.
    let (status, body) = s
        .change(&c, serde_json::json!({ "username": "  chief  " }))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["username"], "chief");
    assert_eq!(s.stored_login().await.0.as_deref(), Some("chief"));
    assert_eq!(s.stored_login().await.1, before.1);
}

#[tokio::test]
async fn ac05_invalid_input_is_refused_and_changes_nothing() {
    let s = spawn().await;
    let c = s.signed_in().await;
    let before = s.stored_login().await;

    let cases = [
        (serde_json::json!({ "username": "   " }), "invalid_username"),
        (
            serde_json::json!({ "username": "a".repeat(257) }),
            "invalid_username",
        ),
        // 129 two-byte letters: 258 bytes.
        (
            serde_json::json!({ "username": "ü".repeat(129) }),
            "invalid_username",
        ),
        (
            serde_json::json!({ "username": "ad\nmin" }),
            "invalid_username",
        ),
        (
            serde_json::json!({ "username": "tab\tbed" }),
            "invalid_username",
        ),
        (
            serde_json::json!({ "username": "desktop" }),
            "invalid_username",
        ),
        (
            serde_json::json!({ "password": "short12" }),
            "invalid_password",
        ),
        (
            serde_json::json!({ "password": "p".repeat(1025) }),
            "invalid_password",
        ),
        // Valid username, invalid password: nothing of it is stored.
        (
            serde_json::json!({ "username": "chief", "password": "short" }),
            "invalid_password",
        ),
        (serde_json::json!({ "username": 5 }), "invalid_body"),
        (serde_json::json!(["admin"]), "invalid_body"),
    ];
    for (body, code) in cases {
        let (status, answer) = s.change(&c, body.clone()).await;
        assert!((400..500).contains(&status), "{body}: {status}");
        assert_eq!(answer["error"], code, "{body}");
        assert_eq!(s.stored_login().await, before, "{body}");
    }

    // Not JSON at all.
    let res = c
        .put(s.url("/api/v1/account"))
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert!(res.status().is_client_error());
    let answer: serde_json::Value = res.json().await.unwrap();
    assert_eq!(answer["error"], "invalid_body");

    // The limits themselves are allowed: 256 bytes, 8 and 1 024 bytes.
    let (status, _) = s
        .change(
            &c,
            serde_json::json!({ "username": "a".repeat(256), "password": "p".repeat(1024) }),
        )
        .await;
    assert_eq!(status, 200);
    let (status, _) = s
        .change(
            &c,
            serde_json::json!({ "username": "Jürgen", "password": "12345678" }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(s.login_status(&browser(), "Jürgen", "12345678").await, 200);
}

#[tokio::test]
async fn ac06_other_browser_sessions_are_signed_out() {
    let s = spawn().await;
    let changer = s.signed_in().await;
    let other = s.signed_in().await;

    // Even a password equal to the old one counts as a change.
    let (status, _) = s
        .change(&changer, serde_json::json!({ "password": OLD_PASSWORD }))
        .await;
    assert_eq!(status, 200);
    assert_eq!(s.status_of(&other, "/api/v1/downloads").await, 401);
    assert_eq!(s.status_of(&changer, "/api/v1/downloads").await, 200);

    // A username change: the changer stays signed in under the new name.
    let third = s.signed_in().await;
    let (status, _) = s
        .change(&changer, serde_json::json!({ "username": "chief" }))
        .await;
    assert_eq!(status, 200);
    assert_eq!(s.status_of(&third, "/api/v1/downloads").await, 401);
    let me = s.me(&changer).await;
    assert_eq!(me["kind"], "session");
    assert_eq!(me["username"], "chief");

    // A signed-out session that tries a change next gets 401 and changes
    // nothing.
    let before = s.stored_login().await;
    let (status, _) = s
        .change(&other, serde_json::json!({ "username": "intruder" }))
        .await;
    assert_eq!(status, 401);
    assert_eq!(s.stored_login().await, before);
}

#[tokio::test]
async fn ac07_tokens_devices_and_desktop_sessions_keep_working() {
    let s = spawn().await;
    // A paired device / script token.
    let plain = "device-token-for-tests";
    s.state
        .coordinator
        .storage()
        .create_api_token(&krake_core::storage::ApiTokenRow {
            id: "tok1".into(),
            token_hash: krake_server::auth::hash_api_token(plain),
            name: "laptop".into(),
            created_at: 0,
            last_used_at: None,
            last_used_ip: None,
            expires_at: None,
            revoked: false,
        })
        .await
        .unwrap();
    let desktop_sid = krake_server::login::create_session(
        &s.state,
        krake_server::desktop_session::DESKTOP_PRINCIPAL,
        3600,
    )
    .await
    .unwrap();

    let c = s.signed_in().await;
    let (status, _) = s
        .change(
            &c,
            serde_json::json!({ "username": "chief", "password": "new-password" }),
        )
        .await;
    assert_eq!(status, 200);

    let plain_client = reqwest::Client::builder().no_proxy().build().unwrap();
    for token in [plain, PRESHARED] {
        let status = plain_client
            .get(s.url("/api/v1/downloads"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, 200, "{token}");
    }
    let status = plain_client
        .get(s.url("/api/v1/downloads"))
        .header("cookie", format!("krake_session={desktop_sid}"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, 200);
}

#[tokio::test]
async fn ac07_a_desktop_session_may_change_the_login_and_stays_desktop() {
    let s = spawn().await;
    let desktop_sid = krake_server::login::create_session(
        &s.state,
        krake_server::desktop_session::DESKTOP_PRINCIPAL,
        3600,
    )
    .await
    .unwrap();
    let admin = s.signed_in().await;
    let desktop = reqwest::Client::builder()
        .no_proxy()
        .default_headers({
            let mut h = reqwest::header::HeaderMap::new();
            h.insert(
                "cookie",
                format!("krake_session={desktop_sid}").parse().unwrap(),
            );
            h
        })
        .build()
        .unwrap();
    let (status, _) = s
        .change(&desktop, serde_json::json!({ "username": "chief" }))
        .await;
    assert_eq!(status, 200);
    assert_eq!(s.me(&desktop).await["username"], "desktop");
    // No admin session made the change: every one is signed out.
    assert_eq!(s.status_of(&admin, "/api/v1/downloads").await, 401);
}

#[tokio::test]
async fn ac08_tokens_may_not_change_the_login() {
    let s = spawn().await;
    let plain = "device-token-for-tests";
    s.state
        .coordinator
        .storage()
        .create_api_token(&krake_core::storage::ApiTokenRow {
            id: "tok1".into(),
            token_hash: krake_server::auth::hash_api_token(plain),
            name: "laptop".into(),
            created_at: 0,
            last_used_at: None,
            last_used_ip: None,
            expires_at: None,
            revoked: false,
        })
        .await
        .unwrap();
    let before = s.stored_login().await;
    let c = reqwest::Client::builder().no_proxy().build().unwrap();
    for token in [plain, PRESHARED] {
        let res = c
            .put(s.url("/api/v1/account"))
            .bearer_auth(token)
            .json(&serde_json::json!({ "username": "chief", "password": "new-password" }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403, "{token}");
        let body: serde_json::Value = res.json().await.unwrap();
        assert_eq!(body["error"], "forbidden_principal");
        assert_eq!(s.stored_login().await, before);
    }
}

#[tokio::test]
async fn ac09_a_request_let_in_without_login_may_change_it() {
    // `private`: the test client on 127.0.0.1 is let in without a login.
    let s = spawn_with(|c| c.server.auth_mode = "private".into()).await;
    let admin = s.signed_in().await;
    let anonymous = reqwest::Client::builder().no_proxy().build().unwrap();
    let (status, body) = s
        .change(
            &anonymous,
            serde_json::json!({ "password": "new-password" }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        s.login_status(&browser(), OLD_USER, "new-password").await,
        200
    );
    // The admin session was signed out; the request after is let in without
    // login again, so `/me` no longer names a session.
    assert_eq!(s.me(&admin).await["kind"], "local");
}

#[tokio::test]
async fn ac10_put_config_never_changes_the_login() {
    let s = spawn().await;
    let before = s.stored_login().await;
    let mut cfg = s.get_config().await;
    assert_eq!(cfg["server"]["admin_username"], OLD_USER);
    assert_eq!(cfg["server"]["admin_password_hash"], "__redacted__");

    cfg["server"]["admin_username"] = "intruder".into();
    cfg["server"]["admin_password_hash"] = "$argon2id$v=19$forged".into();
    cfg["max_concurrent_downloads"] = 7.into();
    assert_eq!(s.put_config(&cfg).await, 200);

    assert_eq!(s.stored_login().await, before);
    let after = s.get_config().await;
    assert_eq!(after["server"]["admin_username"], OLD_USER);
    assert_eq!(after["server"]["admin_password_hash"], "__redacted__");
    assert_eq!(after["max_concurrent_downloads"], 7);
    let on_disk = Config::load(&s.state.config_path).unwrap();
    assert_eq!(on_disk.server.admin_username.as_deref(), Some(OLD_USER));

    // Clearing them does not either.
    let mut cleared = s.get_config().await;
    cleared["server"]["admin_username"] = serde_json::Value::Null;
    cleared["server"]["admin_password_hash"] = serde_json::Value::Null;
    assert_eq!(s.put_config(&cleared).await, 200);
    assert_eq!(s.stored_login().await, before);
}

#[tokio::test]
async fn ac11_a_stale_config_does_not_undo_a_login_change_and_vice_versa() {
    let s = spawn().await;
    let c = s.signed_in().await;

    // A settings change saved before the login change survives it.
    let mut cfg = s.get_config().await;
    cfg["max_concurrent_downloads"] = 4.into();
    assert_eq!(s.put_config(&cfg).await, 200);

    let stale = s.get_config().await;
    let (status, _) = s
        .change(
            &c,
            serde_json::json!({ "username": "chief", "password": "new-password" }),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(s.get_config().await["max_concurrent_downloads"], 4);

    // A config read before the change, saved after it, keeps the new login.
    assert_eq!(s.put_config(&stale).await, 200);
    assert_eq!(s.stored_login().await.0.as_deref(), Some("chief"));
    assert_eq!(
        s.login_status(&browser(), "chief", "new-password").await,
        200
    );
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_ws(addr: SocketAddr, cookie: &str) -> Ws {
    let mut req = format!("ws://{addr}/api/v1/ws")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("cookie", HeaderValue::from_str(cookie).unwrap());
    let (stream, response) = tokio_tungstenite::connect_async(req).await.unwrap();
    assert_eq!(response.status(), 101);
    stream
}

/// The next event about download `id`, skipping every other message.
async fn next_event_for(ws: &mut Ws, id: &str) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let msg = timeout(left, ws.next())
            .await
            .expect("timed out waiting for an event")
            .expect("ws closed")
            .expect("ws error");
        if let Message::Text(t) = msg {
            let v: serde_json::Value = serde_json::from_str(&t).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }
}

#[tokio::test]
async fn ac15_downloads_follow_the_renamed_admin() {
    let s = spawn().await;
    let sid = krake_server::login::create_session(&s.state, OLD_USER, 3600)
        .await
        .unwrap();
    let cookie = format!("krake_session={sid}");
    let c = reqwest::Client::builder().no_proxy().build().unwrap();
    let added: serde_json::Value = c
        .post(s.url("/api/v1/downloads"))
        .header("cookie", &cookie)
        .json(&serde_json::json!({ "url": "https://example.com/owned.zip" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = added["id"].as_str().unwrap().to_string();
    // Warm the owner cache, as a running socket does.
    assert_eq!(
        s.state.coordinator.download_owner(&id).await.as_deref(),
        Some(OLD_USER)
    );
    let mut ws = connect_ws(s.addr, &cookie).await;

    let res = c
        .put(s.url("/api/v1/account"))
        .header("cookie", &cookie)
        .json(&serde_json::json!({ "username": "chief" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    assert_eq!(
        s.state.coordinator.download_owner(&id).await.as_deref(),
        Some("chief")
    );
    let row = s
        .state
        .coordinator
        .storage()
        .get_download(&id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.owner.as_deref(), Some("chief"));

    // The socket of the session that made the change keeps getting the
    // download's events, and so does a fresh login under the new name.
    let fresh = browser();
    assert_eq!(s.login_status(&fresh, "chief", OLD_PASSWORD).await, 200);
    let res = c
        .patch(s.url(&format!("/api/v1/downloads/{id}")))
        .header("cookie", &cookie)
        .json(&serde_json::json!({ "action": "pause" }))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    let event = next_event_for(&mut ws, &id).await;
    assert_eq!(event["id"], id);
}
