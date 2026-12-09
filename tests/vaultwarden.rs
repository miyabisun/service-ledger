//! Integration tests for Vaultwarden sync (PBKDF2 / Argon2id), non-secret boundaries,
//! matching inference, manual link management, linked soft-delete, and schema v1 -> v2 migration.
#![allow(clippy::too_many_lines, clippy::unwrap_used)]
use std::sync::{Arc, Mutex};

use axum::{
    Form, Json, Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    routing::{delete, get, post, put},
};
use serde_json::{Value, json};
use service_ledger::{
    Store, app, app_with_vaultwarden,
    vaultwarden::{
        Config, KdfConfig, SymmetricKey, decrypt_cipher_string, derive_master_key, encrypt_type2,
        stretch_master_key,
    },
};
use tokio::net::TcpListener;
use tower::ServiceExt;

#[derive(Clone)]
struct MockVwState {
    kdf: KdfConfig,
    user_id: String,
    email: String,
    password: String,
    expected_client_id: String,
    expected_client_secret: String,
    folders: Arc<Mutex<Vec<Value>>>,
    sync_ciphers: Arc<Mutex<Vec<Value>>>,
    soft_deleted: Arc<Mutex<Vec<String>>>,
    created_folders: Arc<Mutex<Vec<(String, String)>>>,
    deleted_folders: Arc<Mutex<Vec<String>>>,
    updated_ciphers: Arc<Mutex<Vec<(String, Value)>>>,
    fail_folder_names: Arc<Mutex<Vec<String>>>,
    fail_cipher_ids: Arc<Mutex<Vec<String>>>,
    fail_all_ciphers_status: Arc<Mutex<Option<StatusCode>>>,
    delete_status: Arc<Mutex<StatusCode>>,
    token_status: Arc<Mutex<StatusCode>>,
}

impl MockVwState {
    fn new(kdf: KdfConfig) -> Self {
        Self {
            kdf,
            user_id: "11111111-2222-3333-4444-555555555555".into(),
            email: "audit@example.com".into(),
            password: "correct-master-password".into(),
            expected_client_id: "user.11111111-2222-3333-4444-555555555555".into(),
            expected_client_secret: "secret-api-key".into(),
            folders: Arc::new(Mutex::new(Vec::new())),
            sync_ciphers: Arc::new(Mutex::new(Vec::new())),
            soft_deleted: Arc::new(Mutex::new(Vec::new())),
            created_folders: Arc::new(Mutex::new(Vec::new())),
            deleted_folders: Arc::new(Mutex::new(Vec::new())),
            updated_ciphers: Arc::new(Mutex::new(Vec::new())),
            fail_folder_names: Arc::new(Mutex::new(Vec::new())),
            fail_cipher_ids: Arc::new(Mutex::new(Vec::new())),
            fail_all_ciphers_status: Arc::new(Mutex::new(None)),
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
    let folders = state.folders.lock().unwrap().clone();
    let ciphers = state.sync_ciphers.lock().unwrap().clone();
    (
        StatusCode::OK,
        Json(json!({
            "profile": {
                "id": state.user_id,
                "email": state.email,
                "key": state.encrypted_user_key(),
                "organizations": [],
            },
            "folders": folders,
            "ciphers": ciphers,
        })),
    )
}

async fn mock_create_folder(
    State(state): State<MockVwState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer mock-bearer-token")
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        );
    }
    let enc_name = body["name"].as_str().unwrap().to_owned();
    let plain =
        String::from_utf8(decrypt_cipher_string(&enc_name, &MockVwState::user_key()).unwrap())
            .unwrap();
    if state.fail_folder_names.lock().unwrap().contains(&plain) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "mock folder failure"})),
        );
    }
    let mut folders = state.folders.lock().unwrap();
    let id = format!("folder-created-{}", folders.len() + 1);
    let created = json!({
        "id": id,
        "name": enc_name,
        "revisionDate": "2026-12-09T02:00:00Z",
        "object": "folder"
    });
    folders.push(created.clone());
    state.created_folders.lock().unwrap().push((id, enc_name));
    (StatusCode::OK, Json(created))
}

async fn mock_delete_folder(
    State(state): State<MockVwState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> StatusCode {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer mock-bearer-token")
    {
        return StatusCode::UNAUTHORIZED;
    }
    let mut folders = state.folders.lock().unwrap();
    let before = folders.len();
    folders.retain(|f| f["id"].as_str() != Some(id.as_str()));
    state.deleted_folders.lock().unwrap().push(id);
    if folders.len() < before {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn mock_put_cipher(
    State(state): State<MockVwState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer mock-bearer-token")
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        );
    }
    // Match Vaultwarden 1.37.5 CipherData requirement: `encryptedFor` is mandatory.
    let encrypted_for = body
        .get("encryptedFor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if encrypted_for != Some(state.user_id.as_str()) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": "missing or invalid field `encryptedFor`"})),
        );
    }
    if let Some(forced) = *state.fail_all_ciphers_status.lock().unwrap() {
        return (
            forced,
            Json(json!({"error": "forced global cipher failure"})),
        );
    }
    if state.fail_cipher_ids.lock().unwrap().contains(&id) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "mock cipher update failure"})),
        );
    }
    state
        .updated_ciphers
        .lock()
        .unwrap()
        .push((id.clone(), body.clone()));
    let mut ciphers = state.sync_ciphers.lock().unwrap();
    if let Some(existing) = ciphers
        .iter_mut()
        .find(|c| c["id"].as_str() == Some(id.as_str()))
        && let (Some(existing_obj), Some(body_obj)) = (existing.as_object_mut(), body.as_object())
    {
        for (k, v) in body_obj {
            existing_obj.insert(k.clone(), v.clone());
        }
    }
    (StatusCode::OK, Json(body))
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
        .route("/api/folders", post(mock_create_folder))
        .route("/api/folders/{id}", delete(mock_delete_folder))
        .route("/api/ciphers/{id}", put(mock_put_cipher))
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

fn dec(cipher_str: &str) -> String {
    String::from_utf8(decrypt_cipher_string(cipher_str, &MockVwState::user_key()).unwrap()).unwrap()
}

#[tokio::test]
async fn vaultwarden_push_preview_apply_idempotency_and_secret_preservation() {
    let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
    *mock.folders.lock().unwrap() = vec![json!({
        "id": "folder-existing-bank",
        "name": enc("銀行")
    })];

    let orig_bank_login = json!({
        "username": enc("bank-user@example.com"),
        "password": enc("bank-super-secret-pass"),
        "totp": enc("otpauth://totp/Bank?secret=BANKSECRET"),
        "uris": [{"uri": enc("https://alpha-bank.example/login?token=secret123"), "match": null}]
    });
    let orig_bank_notes = enc("SECRET-BANK-NOTE");
    let orig_bank_fields = json!([{"name": enc("支店番号"), "value": enc("001-9999"), "type": 1}]);
    let orig_bank_history =
        json!([{"password": enc("old-bank-pass"), "lastUsedDate": "2026-01-01T00:00:00Z"}]);

    let orig_card_body = json!({
        "cardholderName": enc("TARO YAMADA"),
        "number": enc("4111-1111-1111-1111"),
        "expMonth": enc("12"),
        "expYear": enc("2030"),
        "code": enc("999")
    });
    let orig_card_notes = enc("SECRET-CARD-NOTE");

    *mock.sync_ciphers.lock().unwrap() = vec![
        // 1. Confirmed bank login: needs folder reuse ("銀行") + Japanese rename.
        json!({
            "id": "push-bank-1",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": enc("example-bank.jp"),
            "notes": orig_bank_notes,
            "favorite": true,
            "reprompt": 1,
            "login": orig_bank_login,
            "fields": orig_bank_fields,
            "passwordHistory": orig_bank_history,
            "revisionDate": "2026-12-09T01:00:00Z",
            "data": {"name": enc("example-bank.jp"), "notes": orig_bank_notes},
            "deletedDate": null
        }),
        // 2. Confirmed credit card #1: needs NEW folder ("クレジットカード") + rename.
        json!({
            "id": "push-card-1",
            "type": 3,
            "folderId": null,
            "organizationId": null,
            "name": enc("Old Card One"),
            "notes": orig_card_notes,
            "card": orig_card_body,
            "revisionDate": "2026-12-09T01:01:00Z",
            "deletedDate": null
        }),
        // 3. Confirmed credit card #2: shares the SAME newly created folder ("クレジットカード").
        json!({
            "id": "push-card-2",
            "type": 3,
            "folderId": null,
            "organizationId": null,
            "name": enc("Old Card Two"),
            "card": {"number": enc("4222-2222")},
            "deletedDate": null
        }),
        // 4. Confirmed bank login already up-to-date: must be skipped.
        json!({
            "id": "push-unchanged-1",
            "type": 1,
            "folderId": "folder-existing-bank",
            "organizationId": null,
            "name": enc("すでに整理済み銀行"),
            "login": {"uris": [{"uri": enc("https://ready-bank.example")}]},
            "deletedDate": null
        }),
        // 5. Confirmed securities login that will be excluded: folder "証券" must NOT be created.
        json!({
            "id": "push-excluded-1",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": enc("excluded-sec.example"),
            "login": {"uris": [{"uri": enc("https://excluded-sec.example")}]},
            "deletedDate": null
        }),
        // 6. Suggested-only item: must NOT be included in push.
        json!({
            "id": "push-suggested-1",
            "type": 1,
            "folderId": null,
            "organizationId": null,
            "name": enc("サンプル電力"),
            "login": {"uris": []},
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

    let (s, svc_bank) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "サンプル銀行",
            "website_url": "https://alpha-bank.example",
            "category": "bank",
            "source": "fixture"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc_bank}");
    let (s, svc_card1) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "サンプルカード1",
            "category": "credit_card",
            "source": "fixture"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc_card1}");
    let (s, svc_card2) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "サンプルカード2",
            "category": "credit_card",
            "source": "fixture"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc_card2}");
    let (s, svc_ready) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "すでに整理済み銀行",
            "website_url": "https://ready-bank.example",
            "category": "bank",
            "source": "fixture"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc_ready}");
    let (s, svc_excl) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "除外する証券",
            "website_url": "https://excluded-sec.example",
            "category": "securities",
            "source": "fixture"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc_excl}");
    let (s, svc_sug) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "株式会社サンプル電力",
            "category": "utility",
            "source": "fixture"
        })),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{svc_sug}");

    // Pull sync first, then manually confirm the two Card ciphers.
    let (s, _) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "initial sync succeeds");

    let card1_id = svc_card1["id"].as_i64().unwrap();
    let card2_id = svc_card2["id"].as_i64().unwrap();
    let bank_id = svc_bank["id"].as_i64().unwrap();
    let (s, _) = send(
        &router,
        "PUT",
        &format!("/api/services/{card1_id}/vault-links/push-card-1"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "confirm card1");
    let (s, _) = send(
        &router,
        "PUT",
        &format!("/api/services/{card2_id}/vault-links/push-card-2"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "confirm card2");

    // Verify status reports 5 confirmed links (suggested link is not counted).
    let (s, status) = send(&router, "GET", "/api/vaultwarden/status", None).await;
    assert_eq!(s, StatusCode::OK, "{status}");
    assert_eq!(status["confirmed_link_count"], 5, "5 confirmed links");

    // 1. Dry-run preview with push-excluded-1 excluded.
    let (s, preview) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({
            "master_password": mock.password,
            "update_name": true,
            "update_folder": true,
            "exclude_cipher_ids": ["push-excluded-1"]
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview}");
    assert_eq!(preview["to_update"], 3, "bank + 2 cards");
    assert_eq!(preview["unchanged"], 1, "already up-to-date bank");
    assert_eq!(preview["excluded"], 1, "excluded securities");
    assert_eq!(preview["missing_in_vault"], 0, "none missing");
    assert_eq!(
        preview["folders_to_create"],
        json!(["クレジットカード"]),
        "only credit_card folder planned"
    );
    assert_eq!(
        preview["folders_existing"],
        json!(["銀行"]),
        "existing bank folder reused"
    );
    assert!(
        mock.created_folders.lock().unwrap().is_empty(),
        "preview must not create folders"
    );
    assert!(
        mock.updated_ciphers.lock().unwrap().is_empty(),
        "preview must not update ciphers"
    );

    // 2. Folder-only preview check (update_name: false).
    let (s, folder_only_preview) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({
            "master_password": mock.password,
            "update_name": false,
            "update_folder": true,
            "exclude_cipher_ids": ["push-excluded-1"]
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{folder_only_preview}");
    let bank_preview = folder_only_preview["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["cipher_id"] == "push-bank-1")
        .unwrap();
    assert_eq!(bank_preview["name_changed"], false, "name_changed false");
    assert_eq!(bank_preview["folder_changed"], true, "folder_changed true");
    assert_eq!(
        bank_preview["target_name"], "example-bank.jp",
        "target_name unchanged"
    );

    // 3. Reject when both update_name and update_folder are false.
    let (s, invalid_res) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({
            "master_password": mock.password,
            "update_name": false,
            "update_folder": false
        })),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{invalid_res}");

    // 4. Apply execution!
    let (s, applied) = send(
        &router,
        "POST",
        "/api/vaultwarden/push",
        Some(json!({
            "master_password": mock.password,
            "update_name": true,
            "update_folder": true,
            "exclude_cipher_ids": ["push-excluded-1"]
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{applied}");
    assert_eq!(applied["updated"], 3, "3 ciphers updated");
    assert_eq!(applied["skipped"], 1, "1 unchanged skipped");
    assert_eq!(applied["excluded"], 1, "1 excluded");
    assert_eq!(applied["failed"], 0, "0 failures");
    assert_eq!(
        applied["folders_created"],
        json!(["クレジットカード"]),
        "credit card folder created once"
    );
    assert_eq!(
        applied["folders_reused"],
        json!(["銀行"]),
        "existing bank folder reused"
    );

    // Verify folder created ONCE and decrypts to "クレジットカード".
    let created_folders = mock.created_folders.lock().unwrap().clone();
    assert_eq!(created_folders.len(), 1, "folder created exactly once");
    assert_eq!(
        dec(&created_folders[0].1),
        "クレジットカード",
        "folder name encrypted with user_key"
    );
    let new_card_folder_id = created_folders[0].0.clone();

    // Verify PUT payloads: exact secret ciphertext preservation & updated name/folderId.
    let puts = mock.updated_ciphers.lock().unwrap().clone();
    assert_eq!(puts.len(), 3, "exactly 3 PUT requests sent");

    let (_, bank_put) = puts.iter().find(|(id, _)| id == "push-bank-1").unwrap();
    assert_eq!(
        bank_put["folderId"], "folder-existing-bank",
        "reused existing bank folderId"
    );
    assert_eq!(
        dec(bank_put["name"].as_str().unwrap()),
        "サンプル銀行",
        "bank name encrypted to Japanese service name"
    );
    assert_eq!(
        bank_put["login"], orig_bank_login,
        "login secret ciphertexts preserved verbatim"
    );
    assert_eq!(
        bank_put["notes"], orig_bank_notes,
        "notes ciphertext preserved verbatim"
    );
    assert_eq!(
        bank_put["fields"], orig_bank_fields,
        "custom fields ciphertexts preserved verbatim"
    );
    assert_eq!(
        bank_put["passwordHistory"], orig_bank_history,
        "passwordHistory ciphertexts preserved verbatim"
    );
    assert_eq!(bank_put["favorite"], true, "favorite preserved");
    assert_eq!(bank_put["reprompt"], 1, "reprompt preserved");
    assert_eq!(
        bank_put["encryptedFor"], mock.user_id,
        "encryptedFor populated from profile.id"
    );
    assert_eq!(
        bank_put["lastKnownRevisionDate"], "2026-12-09T01:00:00Z",
        "revisionDate forwarded as lastKnownRevisionDate"
    );
    assert!(
        bank_put.get("data").is_none(),
        "legacy data object stripped from PUT"
    );

    let (_, card1_put) = puts.iter().find(|(id, _)| id == "push-card-1").unwrap();
    assert_eq!(
        card1_put["folderId"], new_card_folder_id,
        "card1 assigned to newly created folder"
    );
    assert_eq!(dec(card1_put["name"].as_str().unwrap()), "サンプルカード1");
    assert_eq!(
        card1_put["card"], orig_card_body,
        "card secret ciphertexts preserved verbatim"
    );
    assert_eq!(
        card1_put["notes"], orig_card_notes,
        "card notes preserved verbatim"
    );

    let (_, card2_put) = puts.iter().find(|(id, _)| id == "push-card-2").unwrap();
    assert_eq!(
        card2_put["folderId"], new_card_folder_id,
        "card2 reuses newly created folder"
    );
    assert_eq!(dec(card2_put["name"].as_str().unwrap()), "サンプルカード2");

    // Verify local vault_items cache was refreshed with updated Japanese names.
    let (_, bank_after) = send(&router, "GET", &format!("/api/services/{bank_id}"), None).await;
    assert_eq!(
        bank_after["vault_links"][0]["name"], "サンプル銀行",
        "local vault_items display name refreshed"
    );
    assert_eq!(
        bank_after["vault_links"][0]["uris"],
        json!(["https://alpha-bank.example"]),
        "local cached URIs preserved"
    );

    // 5. Idempotency: re-running preview & apply with same exclusion makes ZERO write calls!
    mock.created_folders.lock().unwrap().clear();
    mock.updated_ciphers.lock().unwrap().clear();

    let (s, preview2) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({
            "master_password": mock.password,
            "update_name": true,
            "update_folder": true,
            "exclude_cipher_ids": ["push-excluded-1"]
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview2}");
    assert_eq!(preview2["to_update"], 0, "idempotent preview has 0 updates");
    assert_eq!(preview2["unchanged"], 4, "4 items now unchanged");

    let (s, applied2) = send(
        &router,
        "POST",
        "/api/vaultwarden/push",
        Some(json!({
            "master_password": mock.password,
            "update_name": true,
            "update_folder": true,
            "exclude_cipher_ids": ["push-excluded-1"]
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{applied2}");
    assert_eq!(applied2["updated"], 0, "idempotent apply updates 0");
    assert_eq!(applied2["skipped"], 4, "4 items skipped");
    assert!(
        mock.created_folders.lock().unwrap().is_empty(),
        "idempotent apply creates 0 folders"
    );
    assert!(
        mock.updated_ciphers.lock().unwrap().is_empty(),
        "idempotent apply sends 0 PUTs"
    );

    // Verify NO secrets exist in responses or SQLite DB!
    let combined = format!("{preview}{applied}{bank_after}");
    let db_lossy = String::from_utf8_lossy(&std::fs::read(&db_path).unwrap()).into_owned();
    for secret in [
        "correct-master-password",
        "secret-api-key",
        "mock-bearer-token",
        "bank-super-secret-pass",
        "bank-user@example.com",
        "BANKSECRET",
        "SECRET-BANK-NOTE",
        "001-9999",
        "old-bank-pass",
        "4111-1111-1111-1111",
        "SECRET-CARD-NOTE",
        "secret123",
    ] {
        assert!(
            !combined.contains(secret),
            "secret leaked in JSON: {secret}"
        );
        assert!(!db_lossy.contains(secret), "secret leaked in DB: {secret}");
    }
}

#[tokio::test]
async fn vaultwarden_push_partial_failure_and_folder_creation_failure() {
    let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
    *mock.sync_ciphers.lock().unwrap() = vec![
        json!({
            "id": "pf-ok",
            "type": 1,
            "folderId": null,
            "name": enc("ok-bank.example"),
            "login": {"uris": [{"uri": enc("https://ok-bank.example")}]},
            "deletedDate": null
        }),
        json!({
            "id": "pf-cipher-fail",
            "type": 1,
            "folderId": null,
            "name": enc("fail-bank.example"),
            "login": {"uris": [{"uri": enc("https://fail-bank.example")}]},
            "deletedDate": null
        }),
        json!({
            "id": "pf-folder-fail",
            "type": 1,
            "folderId": null,
            "name": enc("fail-sec.example"),
            "login": {"uris": [{"uri": enc("https://fail-sec.example")}]},
            "deletedDate": null
        }),
    ];
    *mock.fail_cipher_ids.lock().unwrap() = vec!["pf-cipher-fail".into()];
    *mock.fail_folder_names.lock().unwrap() = vec!["証券".into()];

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

    let (_, svc_ok) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "成功銀行",
            "website_url": "https://ok-bank.example",
            "category": "bank",
            "source": "fixture"
        })),
    )
    .await;
    let (_, svc_fail) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "失敗銀行",
            "website_url": "https://fail-bank.example",
            "category": "bank",
            "source": "fixture"
        })),
    )
    .await;
    let _ = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "フォルダ失敗証券",
            "website_url": "https://fail-sec.example",
            "category": "securities",
            "source": "fixture"
        })),
    )
    .await;

    let (s, _) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "sync succeeds");

    let (s, res) = send(
        &router,
        "POST",
        "/api/vaultwarden/push",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{res}");
    assert_eq!(res["updated"], 1, "1 cipher succeeded");
    assert_eq!(res["failed"], 2, "1 cipher PUT failed + 1 folder failed");
    assert_eq!(
        res["folders_created"],
        json!(["銀行"]),
        "bank folder created"
    );
    let failures = res["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 2, "two failure entries");
    assert!(
        failures.iter().any(|f| f["cipher_id"] == "pf-cipher-fail"),
        "cipher failure reported"
    );
    assert!(
        failures.iter().any(|f| f["cipher_id"] == "pf-folder-fail"),
        "folder failure reported"
    );
    assert!(
        !res.to_string().contains("correct-master-password")
            && !res.to_string().contains("mock-bearer-token"),
        "no secrets in partial failure response"
    );

    // Local cache updated ONLY for succeeded item, NOT for failed item.
    let (_, ok_after) = send(
        &router,
        "GET",
        &format!("/api/services/{}", svc_ok["id"].as_i64().unwrap()),
        None,
    )
    .await;
    assert_eq!(ok_after["vault_links"][0]["name"], "成功銀行");
    let (_, fail_after) = send(
        &router,
        "GET",
        &format!("/api/services/{}", svc_fail["id"].as_i64().unwrap()),
        None,
    )
    .await;
    assert_eq!(
        fail_after["vault_links"][0]["name"], "fail-bank.example",
        "failed item keeps previous cached name"
    );
}

#[tokio::test]
async fn vaultwarden_push_unconfigured_auth_error_and_zero_targets() {
    // 1. Unconfigured returns 503 on both preview and apply.
    let dir = tempfile::tempdir().unwrap();
    let unconfigured = app(Store::open(&dir.path().join("unconf.db")).unwrap());
    for path in ["/api/vaultwarden/push/preview", "/api/vaultwarden/push"] {
        let (s, err) = send(
            &unconfigured,
            "POST",
            path,
            Some(json!({"master_password": "any"})),
        )
        .await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{path}: {err}");
        assert_eq!(err["code"], "unavailable");
    }

    // 2. Configured with 0 confirmed targets returns 200 with empty summary.
    let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
    *mock.sync_ciphers.lock().unwrap() = vec![json!({
        "id": "auth-test-1",
        "type": 1,
        "folderId": null,
        "name": enc("auth-bank.example"),
        "login": {"uris": [{"uri": enc("https://auth-bank.example")}]},
        "deletedDate": null
    })];
    let vw_url = start_mock_vw(mock.clone()).await;
    let config = Config::new(
        Some(vw_url),
        None,
        Some(mock.expected_client_id.clone()),
        Some(mock.expected_client_secret.clone()),
    );
    let store =
        Store::open_with_public_url(&dir.path().join("conf.db"), &config.public_url).unwrap();
    let router = app_with_vaultwarden(store, config);

    let (s, empty_preview) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{empty_preview}");
    assert_eq!(empty_preview["items"], json!([]));
    assert_eq!(empty_preview["to_update"], 0);

    let (s, empty_apply) = send(
        &router,
        "POST",
        "/api/vaultwarden/push",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{empty_apply}");
    assert_eq!(empty_apply["updated"], 0);
    assert_eq!(empty_apply["failed"], 0);

    // 3. Create service + sync so there is 1 confirmed link, then test wrong master password -> 401.
    let _ = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "認証テスト銀行",
            "website_url": "https://auth-bank.example",
            "category": "bank",
            "source": "fixture"
        })),
    )
    .await;
    let (s, _) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "sync succeeds");

    for path in ["/api/vaultwarden/push/preview", "/api/vaultwarden/push"] {
        let (s, err) = send(
            &router,
            "POST",
            path,
            Some(json!({"master_password": "wrong-password"})),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{path}: {err}");
        assert_eq!(err["code"], "vaultwarden_auth");
    }

    // 4. Token endpoint 401 -> returns 401 vaultwarden_auth.
    *mock.token_status.lock().unwrap() = StatusCode::UNAUTHORIZED;
    let (s, err) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{err}");
    assert_eq!(err["code"], "vaultwarden_auth");
}

#[tokio::test]
async fn vaultwarden_push_rolls_back_empty_folders_on_all_fail_and_partial_success() {
    // Part 1: All cipher updates fail with 500 -> every newly created folder is rolled back, 0 remain.
    let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
    *mock.sync_ciphers.lock().unwrap() = vec![
        json!({
            "id": "rb-bank",
            "type": 1,
            "folderId": null,
            "name": enc("rb-bank.example"),
            "login": {"uris": [{"uri": enc("https://rb-bank.example")}]},
            "deletedDate": null
        }),
        json!({
            "id": "rb-sec",
            "type": 1,
            "folderId": null,
            "name": enc("rb-sec.example"),
            "login": {"uris": [{"uri": enc("https://rb-sec.example")}]},
            "deletedDate": null
        }),
        json!({
            "id": "rb-util",
            "type": 1,
            "folderId": null,
            "name": enc("rb-util.example"),
            "login": {"uris": [{"uri": enc("https://rb-util.example")}]},
            "deletedDate": null
        }),
    ];
    *mock.fail_cipher_ids.lock().unwrap() =
        vec!["rb-bank".into(), "rb-sec".into(), "rb-util".into()];

    let vw_url = start_mock_vw(mock.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(
        Some(vw_url),
        None,
        Some(mock.expected_client_id.clone()),
        Some(mock.expected_client_secret.clone()),
    );
    let store =
        Store::open_with_public_url(&dir.path().join("rollback.db"), &config.public_url).unwrap();
    let router = app_with_vaultwarden(store, config);

    for (name, url, cat) in [
        ("ロールバック銀行", "https://rb-bank.example", "bank"),
        ("ロールバック証券", "https://rb-sec.example", "securities"),
        ("ロールバック電力", "https://rb-util.example", "utility"),
    ] {
        let (s, body) = send(
            &router,
            "POST",
            "/api/services",
            Some(json!({"name": name, "website_url": url, "category": cat, "source": "fixture"})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
    }
    let (s, _) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let (s, res) = send(
        &router,
        "POST",
        "/api/vaultwarden/push",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{res}");
    assert_eq!(res["updated"], 0, "all items failed");
    assert_eq!(res["failed"], 3, "3 failures recorded");
    assert_eq!(
        res["folders_created"],
        json!([]),
        "rolled-back folders must not be reported as created"
    );
    assert!(
        mock.folders.lock().unwrap().is_empty(),
        "0 empty folders may remain on Vaultwarden when all updates fail"
    );
    assert_eq!(
        mock.deleted_folders.lock().unwrap().len(),
        3,
        "all 3 empty folders deleted via DELETE /api/folders/{{id}}"
    );

    // Part 2: Partial success (rb-bank succeeds, rb-sec & rb-util fail) -> only 銀行 remains.
    mock.created_folders.lock().unwrap().clear();
    mock.deleted_folders.lock().unwrap().clear();
    mock.updated_ciphers.lock().unwrap().clear();
    *mock.fail_cipher_ids.lock().unwrap() = vec!["rb-sec".into(), "rb-util".into()];

    let (s, partial) = send(
        &router,
        "POST",
        "/api/vaultwarden/push",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{partial}");
    assert_eq!(partial["updated"], 1, "only rb-bank succeeded");
    assert_eq!(partial["failed"], 2, "two categories failed");
    assert_eq!(
        partial["folders_created"],
        json!(["銀行"]),
        "only succeeded category folder remains"
    );
    let remaining_folders = mock.folders.lock().unwrap().clone();
    assert_eq!(remaining_folders.len(), 1, "only 1 folder remains in vault");
    assert_eq!(dec(remaining_folders[0]["name"].as_str().unwrap()), "銀行");
    assert_eq!(
        mock.deleted_folders.lock().unwrap().len(),
        2,
        "both failed-category folders rolled back"
    );
}

#[tokio::test]
async fn vaultwarden_push_aborts_new_folder_creation_on_common_401_403_422_errors() {
    for status_code in [
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::UNPROCESSABLE_ENTITY,
    ] {
        let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
        *mock.sync_ciphers.lock().unwrap() = vec![
            json!({
                "id": "sys-bank",
                "type": 1,
                "folderId": null,
                "name": enc("sys-bank.example"),
                "login": {"uris": [{"uri": enc("https://sys-bank.example")}]},
                "deletedDate": null
            }),
            json!({
                "id": "sys-sec",
                "type": 1,
                "folderId": null,
                "name": enc("sys-sec.example"),
                "login": {"uris": [{"uri": enc("https://sys-sec.example")}]},
                "deletedDate": null
            }),
            json!({
                "id": "sys-web",
                "type": 1,
                "folderId": null,
                "name": enc("sys-web.example"),
                "login": {"uris": [{"uri": enc("https://sys-web.example")}]},
                "deletedDate": null
            }),
        ];
        *mock.fail_all_ciphers_status.lock().unwrap() = Some(status_code);

        let vw_url = start_mock_vw(mock.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new(
            Some(vw_url),
            None,
            Some(mock.expected_client_id.clone()),
            Some(mock.expected_client_secret.clone()),
        );
        let store =
            Store::open_with_public_url(&dir.path().join("abort.db"), &config.public_url).unwrap();
        let router = app_with_vaultwarden(store, config);

        for (name, url, cat) in [
            ("共通失敗銀行", "https://sys-bank.example", "bank"),
            ("共通失敗証券", "https://sys-sec.example", "securities"),
            ("共通失敗Web", "https://sys-web.example", "web"),
        ] {
            let (s, body) = send(
                &router,
                "POST",
                "/api/services",
                Some(
                    json!({"name": name, "website_url": url, "category": cat, "source": "fixture"}),
                ),
            )
            .await;
            assert_eq!(s, StatusCode::CREATED, "{body}");
        }
        let (s, _) = send(
            &router,
            "POST",
            "/api/vaultwarden/sync",
            Some(json!({"master_password": mock.password})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        let (s, res) = send(
            &router,
            "POST",
            "/api/vaultwarden/push",
            Some(json!({"master_password": mock.password})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "status={status_code}: {res}");
        assert_eq!(res["updated"], 0, "status={status_code}");
        assert_eq!(res["failed"], 3, "status={status_code}");
        assert_eq!(
            res["folders_created"],
            json!([]),
            "status={status_code}: no created folders kept"
        );
        assert_eq!(
            mock.created_folders.lock().unwrap().len(),
            1,
            "status={status_code}: must stop after first folder instead of mass-creating all 3"
        );
        assert_eq!(
            mock.deleted_folders.lock().unwrap().len(),
            1,
            "status={status_code}: first folder must be rolled back"
        );
        assert!(
            mock.folders.lock().unwrap().is_empty(),
            "status={status_code}: 0 folders remain in vault"
        );
    }
}

#[tokio::test]
async fn vaultwarden_push_skip_other_and_preserve_existing_folder_match_preview_and_apply() {
    let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
    *mock.folders.lock().unwrap() = vec![json!({
        "id": "folder-custom-1",
        "name": enc("個人フォルダ")
    })];
    *mock.sync_ciphers.lock().unwrap() = vec![
        // 1. Category other, same name, no folder -> skipped when skip_other_folder=true.
        json!({
            "id": "prot-other-same",
            "type": 1,
            "folderId": null,
            "name": enc("未分類サービス"),
            "login": {"uris": [{"uri": enc("https://other-same.example")}]},
            "deletedDate": null
        }),
        // 2. Category other, different name, no folder -> rename only, no "その他" folder when skip_other_folder=true.
        json!({
            "id": "prot-other-rename",
            "type": 1,
            "folderId": null,
            "name": enc("old-other.example"),
            "login": {"uris": [{"uri": enc("https://other-rename.example")}]},
            "deletedDate": null
        }),
        // 3. Category bank, already in custom folder, same name -> skipped when preserve_existing_folder=true.
        json!({
            "id": "prot-custom-same",
            "type": 1,
            "folderId": "folder-custom-1",
            "name": enc("既存フォルダ銀行"),
            "login": {"uris": [{"uri": enc("https://custom-same.example")}]},
            "deletedDate": null
        }),
        // 4. Category bank, already in custom folder, different name -> rename only, custom folder preserved.
        json!({
            "id": "prot-custom-rename",
            "type": 1,
            "folderId": "folder-custom-1",
            "name": enc("old-custom.example"),
            "login": {"uris": [{"uri": enc("https://custom-rename.example")}]},
            "deletedDate": null
        }),
        // 5. Category credit_card, no folder -> assigned to new folder クレジットカード.
        json!({
            "id": "prot-unassigned",
            "type": 1,
            "folderId": null,
            "name": enc("未分類カード"),
            "login": {"uris": [{"uri": enc("https://unassigned-card.example")}]},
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
        Store::open_with_public_url(&dir.path().join("protect.db"), &config.public_url).unwrap();
    let router = app_with_vaultwarden(store, config);

    for (name, url, cat) in [
        ("未分類サービス", "https://other-same.example", "other"),
        ("その他サービス", "https://other-rename.example", "other"),
        ("既存フォルダ銀行", "https://custom-same.example", "bank"),
        ("既存フォルダ銀行2", "https://custom-rename.example", "bank"),
        (
            "未分類カード",
            "https://unassigned-card.example",
            "credit_card",
        ),
    ] {
        let (s, body) = send(
            &router,
            "POST",
            "/api/services",
            Some(json!({"name": name, "website_url": url, "category": cat, "source": "fixture"})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
    }
    let (s, _) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // 1. Default payload (omits new fields -> backward compatible, both protections default to true).
    let (s, preview_default) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview_default}");
    assert_eq!(
        preview_default["to_update"], 3,
        "2 rename-only + 1 unassigned card"
    );
    assert_eq!(
        preview_default["unchanged"], 2,
        "other-same + custom-same skipped"
    );
    assert_eq!(
        preview_default["folders_to_create"],
        json!(["クレジットカード"]),
        "must not plan その他 or 銀行"
    );

    let (s, apply_default) = send(
        &router,
        "POST",
        "/api/vaultwarden/push",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{apply_default}");
    assert_eq!(
        apply_default["updated"], preview_default["to_update"],
        "apply updated count matches preview to_update"
    );
    assert_eq!(
        apply_default["skipped"], preview_default["unchanged"],
        "apply skipped count matches preview unchanged"
    );
    assert_eq!(
        apply_default["folders_created"], preview_default["folders_to_create"],
        "created folders match preview"
    );

    let puts = mock.updated_ciphers.lock().unwrap().clone();
    let (_, other_put) = puts
        .iter()
        .find(|(id, _)| id == "prot-other-rename")
        .unwrap();
    assert_eq!(
        other_put["folderId"],
        Value::Null,
        "other item stays without folder"
    );
    assert_eq!(dec(other_put["name"].as_str().unwrap()), "その他サービス");

    let (_, custom_put) = puts
        .iter()
        .find(|(id, _)| id == "prot-custom-rename")
        .unwrap();
    assert_eq!(
        custom_put["folderId"], "folder-custom-1",
        "existing custom folder preserved verbatim"
    );
    assert_eq!(
        dec(custom_put["name"].as_str().unwrap()),
        "既存フォルダ銀行2"
    );

    // 2. Explicitly disable both protections -> remaining 4 items move to その他 / 銀行.
    mock.updated_ciphers.lock().unwrap().clear();
    mock.created_folders.lock().unwrap().clear();

    let (s, preview_overwrite) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({
            "master_password": mock.password,
            "update_name": true,
            "update_folder": true,
            "skip_other_folder": false,
            "preserve_existing_folder": false
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview_overwrite}");
    assert_eq!(preview_overwrite["to_update"], 4, "2 other + 2 custom bank");
    assert_eq!(preview_overwrite["unchanged"], 1, "card already moved");
    assert_eq!(
        preview_overwrite["folders_to_create"],
        json!(["その他", "銀行"])
    );

    let (s, apply_overwrite) = send(
        &router,
        "POST",
        "/api/vaultwarden/push",
        Some(json!({
            "master_password": mock.password,
            "update_name": true,
            "update_folder": true,
            "skip_other_folder": false,
            "preserve_existing_folder": false
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{apply_overwrite}");
    assert_eq!(apply_overwrite["updated"], preview_overwrite["to_update"]);
    assert_eq!(apply_overwrite["skipped"], preview_overwrite["unchanged"]);
    assert_eq!(
        apply_overwrite["folders_created"],
        preview_overwrite["folders_to_create"]
    );
}

#[tokio::test]
async fn vaultwarden_link_triage_filters_and_updates_push_coverage() {
    let mock = MockVwState::new(KdfConfig::Pbkdf2Sha256 { iterations: 1000 });
    *mock.sync_ciphers.lock().unwrap() = vec![
        // 1. Confirmed auto-match by domain
        json!({
            "id": "triage-confirmed-1",
            "type": 1,
            "name": enc("confirmed-bank"),
            "login": {"uris": [{"uri": enc("https://confirmed.bank.example.jp/login")}]},
            "deletedDate": null
        }),
        // 2. Suggested match for 株式会社サンプル電力
        json!({
            "id": "triage-suggested-1",
            "type": 1,
            "name": enc("サンプル電力"),
            "login": {"uris": []},
            "deletedDate": null
        }),
        // 3. Suggested match for テストガス株式会社 (to be rejected)
        json!({
            "id": "triage-suggested-2",
            "type": 1,
            "name": enc("テストガス"),
            "login": {"uris": []},
            "deletedDate": null
        }),
        // 4. Unlinked major web service (for manual link)
        json!({
            "id": "triage-unlinked-web-1",
            "type": 1,
            "name": enc("Mizuho Direct Portal"),
            "login": {
                "username": enc("secret-login-user"),
                "password": enc("secret-login-pass"),
                "uris": [{"uri": enc("https://direct.example-bank.co.jp/auth?secret=no")}]
            },
            "deletedDate": null
        }),
        // 5. Unlinked non-service: local IP
        json!({
            "id": "triage-nonservice-ip",
            "type": 1,
            "name": enc("Home Router"),
            "login": {"uris": [{"uri": enc("http://192.168.1.1/admin")}]},
            "deletedDate": null
        }),
        // 6. Unlinked non-service: dev token
        json!({
            "id": "triage-nonservice-token",
            "type": 1,
            "name": enc("GitHub Personal Access Token"),
            "login": {"uris": [{"uri": enc("https://github.com/settings/tokens")}]},
            "deletedDate": null
        }),
    ];
    let vw_url = start_mock_vw(mock.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(
        Some(vw_url),
        Some("https://vault.example.test".into()),
        Some(mock.expected_client_id.clone()),
        Some(mock.expected_client_secret.clone()),
    );
    let store =
        Store::open_with_public_url(&dir.path().join("triage.db"), &config.public_url).unwrap();
    let router = app_with_vaultwarden(store, config);

    // Register services across categories
    let (_, svc_confirmed) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "確定済み銀行",
            "website_url": "https://confirmed.bank.example.jp",
            "category": "bank",
            "source": "fixture"
        })),
    )
    .await;
    assert_ne!(svc_confirmed["id"], Value::Null, "confirmed created");

    let (_, svc_power) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "株式会社サンプル電力",
            "category": "utility",
            "source": "fixture"
        })),
    )
    .await;
    let power_id = svc_power["id"].as_i64().unwrap();

    let (_, svc_gas) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "テストガス株式会社",
            "category": "utility",
            "source": "fixture"
        })),
    )
    .await;
    let gas_id = svc_gas["id"].as_i64().unwrap();

    let (_, svc_unlinked_bank) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "未リンク銀行",
            "category": "bank",
            "source": "fixture"
        })),
    )
    .await;
    let unlinked_bank_id = svc_unlinked_bank["id"].as_i64().unwrap();

    let (_, svc_unlinked_shop) = send(
        &router,
        "POST",
        "/api/services",
        Some(json!({
            "name": "未リンクショップ",
            "category": "shopping",
            "source": "fixture"
        })),
    )
    .await;
    assert_ne!(svc_unlinked_shop["id"], Value::Null, "shop created");

    // Sync Vaultwarden items
    let (s, sync_res) = send(
        &router,
        "POST",
        "/api/vaultwarden/sync",
        Some(json!({"master_password": mock.password})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{sync_res}");

    // Verify initial status counts
    let (s, status) = send(&router, "GET", "/api/vaultwarden/status", None).await;
    assert_eq!(s, StatusCode::OK, "{status}");
    assert_eq!(status["item_count"], 6, "6 vault items cached");
    assert_eq!(status["confirmed_link_count"], 1, "1 confirmed cipher");
    assert_eq!(status["suggested_link_count"], 2, "2 suggested links");
    assert_eq!(status["unlinked_service_count"], 2, "2 unlinked services");
    assert_eq!(status["unlinked_item_count"], 5, "5 unconfirmed items");

    // Verify GET /api/services filters
    let (s, suggested) = send(&router, "GET", "/api/services?vault_link=suggested", None).await;
    assert_eq!(s, StatusCode::OK, "{suggested}");
    assert_eq!(
        suggested["services"].as_array().unwrap().len(),
        2,
        "2 suggested services"
    );

    let (s, unlinked_all) = send(&router, "GET", "/api/services?vault_link=unlinked", None).await;
    assert_eq!(s, StatusCode::OK, "{unlinked_all}");
    assert_eq!(
        unlinked_all["services"].as_array().unwrap().len(),
        2,
        "2 unlinked services total"
    );

    let (s, unlinked_essential) = send(
        &router,
        "GET",
        "/api/services?vault_link=unlinked&category_group=essential",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{unlinked_essential}");
    let ess_svcs = unlinked_essential["services"].as_array().unwrap();
    assert_eq!(ess_svcs.len(), 1, "only bank is essential among unlinked");
    assert_eq!(ess_svcs[0]["name"], "未リンク銀行");
    // category_counts stays ungrouped so dropdown counts remain accurate.
    assert_eq!(
        unlinked_essential["category_counts"]["shopping"], 1,
        "shopping count preserved"
    );

    // Invalid filter values return 400
    let (s, _) = send(&router, "GET", "/api/services?vault_link=bogus", None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "invalid vault_link rejected");
    let (s, _) = send(&router, "GET", "/api/services?category_group=bogus", None).await;
    assert_eq!(
        s,
        StatusCode::BAD_REQUEST,
        "invalid category_group rejected"
    );

    // Verify GET /api/vaultwarden/items unlinked_only & exclude_non_services
    let (s, items_filtered) = send(
        &router,
        "GET",
        "/api/vaultwarden/items?unlinked_only=true&exclude_non_services=true",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{items_filtered}");
    assert_eq!(
        items_filtered["total_count"], 5,
        "5 unconfirmed items total"
    );
    assert_eq!(
        items_filtered["non_service_count"], 2,
        "2 non-service items detected"
    );
    assert_eq!(
        items_filtered["excluded_non_service_count"], 2,
        "2 non-service items excluded"
    );
    let kept_ids: Vec<&str> = items_filtered["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["cipher_id"].as_str().unwrap())
        .collect();
    assert_eq!(kept_ids.len(), 3, "3 web/service items kept");
    assert!(
        !kept_ids.contains(&"triage-nonservice-ip")
            && !kept_ids.contains(&"triage-nonservice-token")
            && !kept_ids.contains(&"triage-confirmed-1"),
        "local IP, dev token, and already confirmed item excluded: {kept_ids:?}"
    );
    // Secret check
    let filtered_text = items_filtered.to_string();
    assert!(!filtered_text.contains("secret-login-pass"), "no password");
    assert!(!filtered_text.contains("secret-login-user"), "no username");
    assert!(!filtered_text.contains("secret=no"), "no URI query");

    let (s, items_all_unlinked) = send(
        &router,
        "GET",
        "/api/vaultwarden/items?unlinked_only=true&exclude_non_services=false",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{items_all_unlinked}");
    assert_eq!(
        items_all_unlinked["items"].as_array().unwrap().len(),
        5,
        "all 5 unlinked shown"
    );
    assert_eq!(
        items_all_unlinked["excluded_non_service_count"], 0,
        "0 excluded when toggle off"
    );

    // 1. Confirm suggested link for サンプル電力 and reject テストガス
    let (s, _) = send(
        &router,
        "PUT",
        &format!("/api/services/{power_id}/vault-links/triage-suggested-1"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "confirm suggested power");

    let (s, _) = send(
        &router,
        "DELETE",
        &format!("/api/services/{gas_id}/vault-links/triage-suggested-2"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "reject suggested gas");

    let (s, status_after_review) = send(&router, "GET", "/api/vaultwarden/status", None).await;
    assert_eq!(s, StatusCode::OK, "{status_after_review}");
    assert_eq!(
        status_after_review["confirmed_link_count"], 2,
        "confirmed count rose to 2"
    );
    assert_eq!(
        status_after_review["suggested_link_count"], 0,
        "all suggestions resolved"
    );
    assert_eq!(
        status_after_review["unlinked_service_count"], 3,
        "rejected gas moved to unlinked services"
    );

    // 2. Manual link unlinked bank -> triage-unlinked-web-1, verify push preview sees 3 confirmed links!
    let (s, _) = send(
        &router,
        "PUT",
        &format!("/api/services/{unlinked_bank_id}/vault-links/triage-unlinked-web-1"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "manual link bank");

    let (s, status_after_manual) = send(&router, "GET", "/api/vaultwarden/status", None).await;
    assert_eq!(s, StatusCode::OK, "{status_after_manual}");
    assert_eq!(
        status_after_manual["confirmed_link_count"], 3,
        "confirmed count rose to 3"
    );

    let (s, preview_linked) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({
            "master_password": mock.password,
            "update_name": true,
            "update_folder": true
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview_linked}");
    let preview_ids: Vec<&str> = preview_linked["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["cipher_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        preview_ids.len(),
        3,
        "push preview includes all 3 confirmed links"
    );
    assert!(
        preview_ids.contains(&"triage-suggested-1"),
        "confirmed suggestion in preview"
    );
    assert!(
        preview_ids.contains(&"triage-unlinked-web-1"),
        "manual link in preview"
    );

    // 3. Pair operation: unlink the manually linked bank -> confirmed count and preview drop back to 2!
    let (s, _) = send(
        &router,
        "DELETE",
        &format!("/api/services/{unlinked_bank_id}/vault-links/triage-unlinked-web-1"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "unlink bank");

    let (s, status_after_unlink) = send(&router, "GET", "/api/vaultwarden/status", None).await;
    assert_eq!(s, StatusCode::OK, "{status_after_unlink}");
    assert_eq!(
        status_after_unlink["confirmed_link_count"], 2,
        "confirmed count dropped back to 2"
    );

    let (s, preview_unlinked) = send(
        &router,
        "POST",
        "/api/vaultwarden/push/preview",
        Some(json!({
            "master_password": mock.password,
            "update_name": true,
            "update_folder": true
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{preview_unlinked}");
    let preview_ids_after: Vec<&str> = preview_unlinked["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["cipher_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        preview_ids_after.len(),
        2,
        "unlinked cipher removed from push preview"
    );
    assert!(!preview_ids_after.contains(&"triage-unlinked-web-1"));
}
