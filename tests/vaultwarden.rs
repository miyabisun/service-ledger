//! Integration tests for Vaultwarden sync (PBKDF2 / Argon2id), non-secret boundaries,
//! matching inference, manual link management, linked soft-delete, and schema v1 -> v2 migration.
#![allow(clippy::too_many_lines, clippy::unwrap_used)]
use std::sync::{Arc, Mutex};

use axum::{
    Form, Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    routing::{get, post, put},
};
use serde_json::{Value, json};
use service_ledger::{
    Store, app, app_with_vaultwarden,
    vaultwarden::{
        Config, KdfConfig, SymmetricKey, derive_master_key, encrypt_type2, stretch_master_key,
    },
};
use tokio::net::TcpListener;
use tower::ServiceExt;

#[derive(Clone)]
struct MockVwState {
    kdf: KdfConfig,
    email: String,
    password: String,
    expected_client_id: String,
    expected_client_secret: String,
    sync_ciphers: Arc<Mutex<Vec<Value>>>,
    soft_deleted: Arc<Mutex<Vec<String>>>,
    delete_status: Arc<Mutex<StatusCode>>,
    token_status: Arc<Mutex<StatusCode>>,
}

impl MockVwState {
    fn new(kdf: KdfConfig) -> Self {
        Self {
            kdf,
            email: "audit@example.com".into(),
            password: "correct-master-password".into(),
            expected_client_id: "user.11111111-2222-3333-4444-555555555555".into(),
            expected_client_secret: "secret-api-key".into(),
            sync_ciphers: Arc::new(Mutex::new(Vec::new())),
            soft_deleted: Arc::new(Mutex::new(Vec::new())),
            delete_status: Arc::new(Mutex::new(StatusCode::OK)),
            token_status: Arc::new(Mutex::new(StatusCode::OK)),
        }
    }

    fn user_key() -> SymmetricKey {
        SymmetricKey {
            enc: [0x42; 32],
            mac: Some([0x24; 32]),
        }
    }

    fn encrypted_user_key(&self) -> String {
        let master = derive_master_key(&self.password, &self.email, self.kdf).unwrap();
        let stretched = stretch_master_key(&master);
        let uk = Self::user_key();
        let mut raw = Vec::with_capacity(64);
        raw.extend_from_slice(&uk.enc);
        raw.extend_from_slice(&uk.mac.unwrap());
        encrypt_type2(&raw, &[0x01; 16], &stretched)
    }
}

async fn mock_token(
    State(state): State<MockVwState>,
    Form(form): Form<Vec<(String, String)>>,
) -> (StatusCode, Json<Value>) {
    let forced = *state.token_status.lock().unwrap();
    if forced != StatusCode::OK {
        return (forced, Json(json!({"error": "invalid_client"})));
    }
    let get = |k: &str| {
        form.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("grant_type"), Some("client_credentials"), "grant_type");
    assert_eq!(get("scope"), Some("api"), "scope");
    assert!(get("device_identifier").is_some(), "device_identifier");
    assert!(get("device_name").is_some(), "device_name");
    assert!(get("device_type").is_some(), "device_type");
    if get("client_id") != Some(state.expected_client_id.as_str())
        || get("client_secret") != Some(state.expected_client_secret.as_str())
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid_client"})),
        );
    }

    let (kdf, iters, mem, par) = match state.kdf {
        KdfConfig::Pbkdf2Sha256 { iterations } => (0, iterations, None, None),
        KdfConfig::Argon2id {
            iterations,
            memory_mib,
            parallelism,
        } => (1, iterations, Some(memory_mib), Some(parallelism)),
    };
    (
        StatusCode::OK,
        Json(json!({
            "access_token": "mock-bearer-token",
            "expires_in": 3600,
            "token_type": "Bearer",
            "Kdf": kdf,
            "KdfIterations": iters,
            "KdfMemory": mem,
            "KdfParallelism": par,
            "Key": state.encrypted_user_key(),
        })),
    )
}

async fn mock_sync(
    State(state): State<MockVwState>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer mock-bearer-token")
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        );
    }
    let ciphers = state.sync_ciphers.lock().unwrap().clone();
    (
        StatusCode::OK,
        Json(json!({
            "profile": {
                "email": state.email,
                "key": state.encrypted_user_key(),
                "organizations": [],
            },
            "ciphers": ciphers,
        })),
    )
}

async fn mock_soft_delete(
    State(state): State<MockVwState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> StatusCode {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer mock-bearer-token")
    {
        return StatusCode::UNAUTHORIZED;
    }
    let status = *state.delete_status.lock().unwrap();
    state.soft_deleted.lock().unwrap().push(id);
    status
}

async fn start_mock_vw(state: MockVwState) -> String {
    let router = Router::new()
        .route("/identity/connect/token", post(mock_token))
        .route("/api/sync", get(mock_sync))
        .route("/api/ciphers/{id}/delete", put(mock_soft_delete))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn enc(text: &str) -> String {
    encrypt_type2(text.as_bytes(), &[0x09; 16], &MockVwState::user_key())
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let payload = if let Some(b) = body {
        req = req.header("content-type", "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(req.body(payload).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn vaultwarden_sync_pbkdf2_extracts_non_secrets_and_infers_links() {
    let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
    *mock.sync_ciphers.lock().unwrap() = vec![
        json!({
            "id": "11111111-1111-1111-1111-111111111111",
            "type": 1,
            "name": enc("Example Mobile Main"),
            "notes": enc("TOP-SECRET-NOTE"),
            "login": {
                "username": enc("secret-user@example.com"),
                "password": enc("hunter2-super-secret"),
                "totp": enc("otpauth://totp/Example?secret=JBSWY3DPEHPK3PXP"),
                "uris": [
                    {"uri": enc("https://accounts.example.com/login?token=leakme")},
                    {"uri": enc("androidapp://com.example.mobile")}
                ]
            },
            "fields": [{"name": enc("PIN"), "value": enc("987654")}],
            "deletedDate": null
        }),
        json!({
            "id": "22222222-2222-2222-2222-222222222222",
            "type": 1,
            "name": enc("Example Mobile Sub"),
            "login": {
                "uris": [{"uri": enc("https://www.example.com/sub")}]
            },
            "deletedDate": null
        }),
        json!({
            "id": "33333333-3333-3333-3333-333333333333",
            "type": 1,
            "name": enc("サンプル電力"),
            "login": {"uris": []},
            "deletedDate": null
        }),
        json!({
            "id": "44444444-4444-4444-4444-444444444444",
            "type": 1,
            "name": enc("Trashed Entry"),
            "deletedDate": "2026-12-01T00:00:00Z"
        }),
        json!({
            "id": "55555555-5555-5555-5555-555555555555",
            "type": 2,
            "name": enc("Private Secure Note"),
            "deletedDate": null
        }),
    ];
    let vw_url = start_mock_vw(mock.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("ledger.db");
    let config = Config::new(
        Some(vw_url),
        Some("https://vault.example.test".into()),
        Some(mock.expected_client_id.clone()),
        Some(mock.expected_client_secret.clone()),
    );
    let store = Store::open_with_public_url(&db_path, &config.public_url).unwrap();
    let router = app_with_vaultwarden(store, config);

    // Register two services: one matches two ciphers by registered domain, one matches by corporate-stripped name.
    let (s, mobile) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "Example Mobile",
            "website_url": "https://www.example.com/",
            "source": "fixture"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{mobile}");
    let mobile_id = mobile["id"].as_i64().unwrap();

    let (s, power) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "株式会社サンプル電力",
            "source": "fixture"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{power}");
    let power_id = power["id"].as_i64().unwrap();

    // Trigger on-demand sync
    let (s, sync_res) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{sync_res}");
    assert_eq!(
        sync_res["items"], 3,
        "deleted and note items must be skipped"
    );
    assert_eq!(
        sync_res["confirmed"], 2,
        "two ciphers confirmed for Example Mobile"
    );
    assert_eq!(
        sync_res["suggested"], 1,
        "one cipher suggested for サンプル電力"
    );

    // Verify Example Mobile has 2 confirmed links with direct URLs and origins only.
    let (s, mobile_after) = send(&router, "GET", &format!("/api/services/{mobile_id}"), None).await;
    assert_eq!(s, StatusCode::OK, "{mobile_after}");
    let links = mobile_after["vault_links"].as_array().unwrap();
    assert_eq!(links.len(), 2, "1 service linked to 2 vault items");
    assert!(links.iter().all(|l| l["status"] == "confirmed"));
    assert_eq!(
        links[0]["url"],
        "https://vault.example.test/#/vault?itemId=11111111-1111-1111-1111-111111111111"
    );
    assert_eq!(links[0]["uris"], json!(["https://accounts.example.com"]));

    // Verify サンプル電力 has 1 suggested link, then confirm it with 1 click.
    let (s, power_after) = send(&router, "GET", &format!("/api/services/{power_id}"), None).await;
    assert_eq!(s, StatusCode::OK, "{power_after}");
    assert_eq!(power_after["vault_links"][0]["status"], "suggested");

    let (s, power_confirmed) = send(
        &router,
        "PUT",
        &format!("/api/services/{power_id}/vault-links/33333333-3333-3333-3333-333333333333"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{power_confirmed}");
    assert_eq!(power_confirmed["vault_links"][0]["status"], "confirmed");
    assert_eq!(power_confirmed["vault_links"][0]["source"], "manual");

    // Unlink it and verify re-sync does NOT re-suggest it!
    let (s, power_unlinked) = send(
        &router,
        "DELETE",
        &format!("/api/services/{power_id}/vault-links/33333333-3333-3333-3333-333333333333"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{power_unlinked}");
    assert_eq!(power_unlinked["vault_links"], json!([]));

    // Remove cipher-2 on Vaultwarden side and re-sync: verify cleanup and manual rejection preserved.
    mock.sync_ciphers
        .lock()
        .unwrap()
        .retain(|c| c["id"].as_str() != Some("22222222-2222-2222-2222-222222222222"));
    let (s, resync) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{resync}");
    assert_eq!(resync["removed"], 1, "deleted cipher removed from cache");
    let (_, power_resynced) =
        send(&router, "GET", &format!("/api/services/{power_id}"), None).await;
    assert_eq!(
        power_resynced["vault_links"],
        json!([]),
        "manual unlink persists across sync"
    );

    // New service created AFTER sync auto-links against cached vault_items.
    let (s, new_svc) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "サンプル電力 マイページ",
            "source": "home-butler"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{new_svc}");
    assert_eq!(
        new_svc["vault_links"][0]["cipher_id"],
        "33333333-3333-3333-3333-333333333333"
    );
    assert_eq!(new_svc["vault_links"][0]["status"], "suggested");

    // Verify NO secret values exist in the SQLite file or responses!
    let (_, all_services) = send(&router, "GET", "/api/services", None).await;
    let (_, all_items) = send(&router, "GET", "/api/vaultwarden/items", None).await;
    let combined_json = format!("{sync_res}{all_services}{all_items}");
    let db_bytes = std::fs::read(&db_path).unwrap();
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    for secret in [
        "correct-master-password",
        "secret-api-key",
        "mock-bearer-token",
        "hunter2-super-secret",
        "secret-user@example.com",
        "TOP-SECRET-NOTE",
        "JBSWY3DPEHPK3PXP",
        "987654",
        "leakme",
        "/login",
        "Private Secure Note",
    ] {
        assert!(
            !combined_json.contains(secret),
            "secret leaked in JSON: {secret}"
        );
        assert!(!db_lossy.contains(secret), "secret leaked in DB: {secret}");
    }
}

#[tokio::test]
async fn vaultwarden_sync_argon2id_and_wrong_password() {
    let mock = MockVwState::new(KdfConfig::Argon2id {
        iterations: 1,
        memory_mib: 16,
        parallelism: 1,
    });
    *mock.sync_ciphers.lock().unwrap() = vec![json!({
        "id": "aaaa1111-1111-1111-1111-111111111111",
        "type": 3,
        "name": enc("Example Credit Card"),
        "deletedDate": null
    })];
    let vw_url = start_mock_vw(mock.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(
        Some(vw_url),
        None,
        Some(mock.expected_client_id.clone()),
        Some(mock.expected_client_secret.clone()),
    );
    let store =
        Store::open_with_public_url(&dir.path().join("ledger.db"), &config.public_url).unwrap();
    let router = app_with_vaultwarden(store, config);

    let (s, err) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": "wrong-password"})),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{err}");
    assert_eq!(err["code"], "vaultwarden_auth");

    let (s, ok) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{ok}");
    assert_eq!(ok["items"], 1);
}

#[tokio::test]
async fn vaultwarden_soft_delete_and_404_idempotency_and_failure_rollback() {
    let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
    *mock.sync_ciphers.lock().unwrap() = vec![
        json!({
            "id": "cccc1111-1111-1111-1111-111111111111",
            "type": 1,
            "name": enc("Service A"),
            "login": {"uris": [{"uri": enc("https://service-a.example")}]},
            "deletedDate": null
        }),
        json!({
            "id": "cccc2222-2222-2222-2222-222222222222",
            "type": 1,
            "name": enc("Service B"),
            "login": {"uris": [{"uri": enc("https://service-b.example")}]},
            "deletedDate": null
        }),
        json!({
            "id": "cccc3333-3333-3333-3333-333333333333",
            "type": 1,
            "name": enc("Service C"),
            "login": {"uris": [{"uri": enc("https://service-c.example")}]},
            "deletedDate": null
        }),
    ];
    let vw_url = start_mock_vw(mock.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(
        Some(vw_url),
        None,
        Some(mock.expected_client_id.clone()),
        Some(mock.expected_client_secret.clone()),
    );
    let store =
        Store::open_with_public_url(&dir.path().join("ledger.db"), &config.public_url).unwrap();
    let router = app_with_vaultwarden(store, config);

    let (_, svc_a) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({"name": "Service A", "website_url": "https://service-a.example", "source": "fixture"})),
    )
    .await;
    let (_, svc_b) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({"name": "Service B", "website_url": "https://service-b.example", "source": "fixture"})),
    )
    .await;
    let (_, svc_c) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({"name": "Service C", "website_url": "https://service-c.example", "source": "fixture"})),
    )
    .await;
    let id_a = svc_a["id"].as_i64().unwrap();
    let id_b = svc_b["id"].as_i64().unwrap();
    let id_c = svc_c["id"].as_i64().unwrap();

    let (s, _) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "sync succeeds");

    // 1. Failure rollback: Vaultwarden returns 500 -> service A must NOT be deleted.
    *mock.delete_status.lock().unwrap() = StatusCode::INTERNAL_SERVER_ERROR;
    let (s, err) = send(
        &router,
        "DELETE",
        &format!("/api/services/{id_a}?trash_vault_items=true"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "{err}");
    let (s, still_exists) = send(&router, "GET", &format!("/api/services/{id_a}"), None).await;
    assert_eq!(
        s,
        StatusCode::OK,
        "service A must remain after VW failure: {still_exists}"
    );

    // 2. Success: Vaultwarden returns 200 -> PUT /api/ciphers/.../delete called & service A deleted.
    *mock.delete_status.lock().unwrap() = StatusCode::OK;
    mock.soft_deleted.lock().unwrap().clear();
    let (s, _) = send(
        &router,
        "DELETE",
        &format!("/api/services/{id_a}?trash_vault_items=true"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "linked delete succeeds");
    assert_eq!(
        *mock.soft_deleted.lock().unwrap(),
        vec!["cccc1111-1111-1111-1111-111111111111"]
    );
    let (s, _) = send(&router, "GET", &format!("/api/services/{id_a}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "service A deleted");

    // 3. 404 idempotency: Vaultwarden returns 404 -> still succeeds and deletes service B.
    *mock.delete_status.lock().unwrap() = StatusCode::NOT_FOUND;
    mock.soft_deleted.lock().unwrap().clear();
    let (s, _) = send(
        &router,
        "DELETE",
        &format!("/api/services/{id_b}?trash_vault_items=true"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "404 on VW delete is idempotent");
    let (s, _) = send(&router, "GET", &format!("/api/services/{id_b}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "service B deleted");

    // 4. Default delete (without trash_vault_items=true) does NOT call Vaultwarden.
    mock.soft_deleted.lock().unwrap().clear();
    let (s, _) = send(&router, "DELETE", &format!("/api/services/{id_c}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "plain delete succeeds");
    assert!(
        mock.soft_deleted.lock().unwrap().is_empty(),
        "plain delete must not touch Vaultwarden"
    );
}

#[tokio::test]
async fn bitwarden_json_import_preserves_cipher_id_without_vw_config() {
    let dir = tempfile::tempdir().unwrap();
    let router = app(Store::open(&dir.path().join("ledger.db")).unwrap());

    let import_json = json!([
        {
            "id": "dddd1111-2222-3333-4444-555555555555",
            "name": "Example Cloud",
            "uris": ["https://cloud.example.net/login?x=1"],
            "type": "Login"
        }
    ]);
    let req = Request::builder()
        .method("POST")
        .uri("/api/import/bitwarden")
        .body(Body::from(import_json.to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "import succeeds without VW env"
    );

    let (s, list) = send(&router, "GET", "/api/services", None).await;
    assert_eq!(s, StatusCode::OK, "{list}");
    let svc = &list["services"][0];
    assert_eq!(svc["name"], "Example Cloud");
    assert_eq!(
        svc["vault_links"][0]["cipher_id"],
        "dddd1111-2222-3333-4444-555555555555"
    );
    assert_eq!(svc["vault_links"][0]["status"], "confirmed");
    assert_eq!(
        svc["vault_links"][0]["url"],
        "https://vault.sis.jp/#/vault?itemId=dddd1111-2222-3333-4444-555555555555"
    );
}

#[test]
fn schema_v1_migrates_cleanly_to_v3() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("v1.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE services (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                website_url TEXT,
                address_change_url TEXT,
                change_method TEXT NOT NULL
                    CHECK (change_method IN ('bulk', 'member_page', 'phone_or_paper', 'unknown')),
                address_status TEXT NOT NULL
                    CHECK (address_status IN ('old', 'changed', 'unknown')),
                source TEXT NOT NULL,
                note TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );
             INSERT INTO services (name, website_url, address_change_url, change_method, address_status, source, note, created_at, updated_at)
             VALUES ('Legacy Service', 'https://legacy.example.com', NULL, 'unknown', 'old', 'v1', '', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let store = Store::open(&db_path).unwrap();
    let svc = store.get(1).unwrap();
    assert_eq!(svc.fields.name, "Legacy Service");
    assert_eq!(
        svc.fields.category,
        service_ledger::service::Category::Other
    );
    assert!(svc.vault_links.is_empty());
    let summary = store
        .sync_vault_items(&[service_ledger::vaultwarden::VaultItemInput {
            cipher_id: "legacy-cipher-1".into(),
            name: "Legacy Service".into(),
            uris: vec!["https://legacy.example.com".into()],
        }])
        .unwrap();
    assert_eq!(summary.confirmed, 1);
    let svc_after = store.get(1).unwrap();
    assert_eq!(svc_after.vault_links.len(), 1);
    assert_eq!(svc_after.vault_links[0].cipher_id, "legacy-cipher-1");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 3);
}

#[test]
fn schema_v2_migrates_cleanly_to_v3() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("v2.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE services (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                website_url TEXT,
                address_change_url TEXT,
                change_method TEXT NOT NULL
                    CHECK (change_method IN ('bulk', 'member_page', 'phone_or_paper', 'unknown')),
                address_status TEXT NOT NULL
                    CHECK (address_status IN ('old', 'changed', 'unknown')),
                source TEXT NOT NULL,
                note TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );
             CREATE INDEX services_address_status ON services (address_status);
             CREATE TABLE vault_items (
                cipher_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                uris_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );
             CREATE TABLE service_vault_links (
                service_id INTEGER NOT NULL REFERENCES services(id) ON DELETE CASCADE,
                cipher_id TEXT NOT NULL REFERENCES vault_items(cipher_id) ON DELETE CASCADE,
                status TEXT NOT NULL CHECK (status IN ('confirmed', 'suggested', 'rejected')),
                source TEXT NOT NULL CHECK (source IN ('auto', 'manual')),
                updated_at TEXT NOT NULL,
                PRIMARY KEY (service_id, cipher_id)
             );
             CREATE INDEX service_vault_links_cipher ON service_vault_links (cipher_id);
             CREATE TABLE vault_sync_state (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                last_synced_at TEXT
             );
             INSERT INTO services (name, website_url, address_change_url, change_method, address_status, source, note, created_at, updated_at)
             VALUES ('V2 Bank', 'https://v2bank.example.jp', NULL, 'member_page', 'old', 'v2', 'note', '2026-02-01T00:00:00Z', '2026-02-01T00:00:00Z');
             INSERT INTO vault_items (cipher_id, name, uris_json, updated_at)
             VALUES ('v2-cipher-1', 'V2 Bank', '[\"https://v2bank.example.jp\"]', '2026-02-01T00:00:00Z');
             INSERT INTO service_vault_links (service_id, cipher_id, status, source, updated_at)
             VALUES (1, 'v2-cipher-1', 'confirmed', 'manual', '2026-02-01T00:00:00Z');
             PRAGMA user_version = 2;",
        )
        .unwrap();
    }
    let store = Store::open(&db_path).unwrap();
    let svc = store.get(1).unwrap();
    assert_eq!(svc.fields.name, "V2 Bank");
    assert_eq!(
        svc.fields.category,
        service_ledger::service::Category::Other
    );
    assert_eq!(svc.vault_links.len(), 1);
    assert_eq!(svc.vault_links[0].cipher_id, "v2-cipher-1");

    let updated = store
        .update(
            1,
            service_ledger::service::Patch {
                category: Some(service_ledger::service::Category::Bank),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        updated.fields.category,
        service_ledger::service::Category::Bank
    );

    let found = store
        .search(&service_ledger::db::Filter {
            category: Some(service_ledger::service::Category::Bank),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(found.services.len(), 1);
    assert_eq!(found.category_counts["bank"], 1);
    assert_eq!(found.category_counts["other"], 0);

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 3);
}
