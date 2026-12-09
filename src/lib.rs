#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod bitwarden;
pub mod db;
pub mod error;
pub mod http;
pub mod mcp;
pub mod service;
pub mod vault_match;
pub mod vaultwarden;
pub mod vaultwarden_push;

use std::sync::Arc;

use axum::{
    Router,
    http::{Uri, header},
    response::{IntoResponse, Response},
    routing::{any, get, post, put},
};
use tower_http::trace::TraceLayer;

pub use db::Store;
pub use error::Error;

static UI: include_dir::Dir<'_> = include_dir::include_dir!("$CARGO_MANIFEST_DIR/client/dist");

pub struct AppContext {
    pub store: Store,
    pub vaultwarden: vaultwarden::Client,
}

impl AppContext {
    pub async fn delete_service(&self, id: i64, trash_vault_items: bool) -> Result<(), Error> {
        if trash_vault_items {
            let cipher_ids = self.store.confirmed_cipher_ids(id)?;
            if !cipher_ids.is_empty() {
                self.vaultwarden.soft_delete_ciphers(&cipher_ids).await?;
                self.store.remove_vault_items(&cipher_ids)?;
            }
        }
        self.store.delete(id)
    }
}

pub fn app(store: Store) -> Router {
    app_with_vaultwarden(store, vaultwarden::Config::default())
}

pub fn app_with_vaultwarden(store: Store, vw_config: vaultwarden::Config) -> Router {
    let state = Arc::new(AppContext {
        store,
        vaultwarden: vaultwarden::Client::new(vw_config),
    });
    let api = Router::new()
        .route("/health", get(http::api_health))
        .route("/services", get(http::list).post(http::create))
        .route(
            "/services/{id}",
            get(http::get).patch(http::update).delete(http::delete),
        )
        .route(
            "/services/{id}/vault-links/{cipher_id}",
            put(http::confirm_vault_link).delete(http::unlink_vault_link),
        )
        .route("/import/bitwarden", post(http::import_bitwarden))
        .route("/vaultwarden/status", get(http::vaultwarden_status))
        .route("/vaultwarden/sync", post(http::vaultwarden_sync))
        .route("/vaultwarden/items", get(http::vaultwarden_items))
        .route(
            "/vaultwarden/push/preview",
            post(http::vaultwarden_push_preview),
        )
        .route("/vaultwarden/push", post(http::vaultwarden_push_apply))
        .fallback(http::api_not_found);

    Router::new()
        .route("/healthz", get(http::healthz))
        .route("/api", any(http::api_not_found))
        .route("/api/", any(http::api_not_found))
        .nest("/api", api)
        .merge(mcp::endpoint(&state))
        .fallback_service(get(ui))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn ui(uri: Uri) -> Response {
    let file = UI
        .get_file(uri.path().trim_start_matches('/'))
        .unwrap_or_else(|| {
            UI.get_file("index.html")
                .expect("build requires index.html")
        });
    let content_type = mime_guess::from_path(file.path()).first_or_octet_stream();
    (
        [(header::CONTENT_TYPE, content_type.as_ref())],
        file.contents(),
    )
        .into_response()
}
