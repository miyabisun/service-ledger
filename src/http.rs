use std::{collections::HashSet, sync::Arc};

use axum::{
    Json,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroize;

use crate::{
    AppContext, Error, bitwarden,
    db::{Filter, ImportResult, SearchResult, SyncSummary, VaultItemsFilter},
    service::{
        AddressStatus, Category, CategoryGroup, ChangeMethod, NewService, Patch, Service,
        VaultItemSummary, VaultLinkFilter,
    },
    vaultwarden_push::{
        FolderProtection, VaultPushApplyResponse, VaultPushOptions, VaultPushPreviewResponse,
    },
};

pub type AppState = Arc<AppContext>;

#[derive(Deserialize)]
pub struct ListQuery {
    q: Option<String>,
    address_status: Option<String>,
    change_method: Option<String>,
    category: Option<String>,
    category_group: Option<String>,
    vault_link: Option<String>,
}

#[derive(Deserialize)]
pub struct DeleteQuery {
    #[serde(default)]
    trash_vault_items: bool,
}

#[derive(Deserialize)]
pub struct VaultItemsQuery {
    q: Option<String>,
    #[serde(default)]
    unlinked_only: bool,
    #[serde(default)]
    exclude_non_services: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultSyncRequest {
    master_password: String,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultPushRequest {
    master_password: String,
    #[serde(default = "default_true")]
    update_name: bool,
    #[serde(default = "default_true")]
    update_folder: bool,
    #[serde(default)]
    skip_other_folder: Option<bool>,
    #[serde(default)]
    preserve_existing_folder: Option<bool>,
    #[serde(default)]
    exclude_cipher_ids: Vec<String>,
}

#[derive(Serialize)]
pub struct VaultStatusResponse {
    pub configured: bool,
    pub public_url: String,
    pub item_count: usize,
    pub confirmed_link_count: usize,
    pub suggested_link_count: usize,
    pub unlinked_service_count: usize,
    pub unlinked_item_count: usize,
    pub last_synced_at: Option<String>,
}

#[derive(Serialize)]
pub struct VaultItemsResponse {
    pub items: Vec<VaultItemSummary>,
    pub total_count: usize,
    pub non_service_count: usize,
    pub excluded_non_service_count: usize,
}

/// Build a filter from wire values; empty strings mean "any".
pub fn filter(
    query: Option<String>,
    address_status: Option<&str>,
    change_method: Option<&str>,
    category: Option<&str>,
    category_group: Option<&str>,
    vault_link: Option<&str>,
) -> Result<Filter, Error> {
    let status = match address_status.filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => Some(AddressStatus::parse(s).ok_or_else(|| {
            Error::Invalid("address_status は old / changed / unknown のいずれかです".into())
        })?),
    };
    let method = match change_method.filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => Some(ChangeMethod::parse(s).ok_or_else(|| {
            Error::Invalid(
                "change_method は bulk / member_page / phone_or_paper / unknown のいずれかです"
                    .into(),
            )
        })?),
    };
    let category = match category.filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => Some(Category::parse(s).ok_or_else(|| {
            Error::Invalid(
                "category は bank / securities / credit_card / payment / insurance / utility / government / shopping / dev / web / other のいずれかです"
                    .into(),
            )
        })?),
    };
    let category_group = match category_group.filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => Some(CategoryGroup::parse(s).ok_or_else(|| {
            Error::Invalid("category_group は essential のみ指定できます".into())
        })?),
    };
    let vault_link = match vault_link.filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => Some(VaultLinkFilter::parse(s).ok_or_else(|| {
            Error::Invalid("vault_link は confirmed / suggested / unlinked のいずれかです".into())
        })?),
    };
    Ok(Filter {
        query,
        address_status: status,
        change_method: method,
        category,
        category_group,
        vault_link,
    })
}

fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, Error> {
    payload
        .map(|Json(value)| value)
        .map_err(|rejection| Error::Invalid(rejection.body_text()))
}

pub async fn healthz() -> &'static str {
    "ok\n"
}

pub async fn api_health() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

pub async fn list(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Json<SearchResult>, Error> {
    let filter = filter(
        query.q,
        query.address_status.as_deref(),
        query.change_method.as_deref(),
        query.category.as_deref(),
        query.category_group.as_deref(),
        query.vault_link.as_deref(),
    )?;
    state.store.search(&filter).map(Json)
}

pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<Service>, Error> {
    state.store.get(id).map(Json)
}

pub async fn create(
    State(state): State<AppState>,
    payload: Result<Json<NewService>, JsonRejection>,
) -> Result<impl IntoResponse, Error> {
    let fields = body(payload)?.validate().map_err(Error::Invalid)?;
    Ok((StatusCode::CREATED, Json(state.store.create(&fields)?)))
}

pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    payload: Result<Json<Patch>, JsonRejection>,
) -> Result<Json<Service>, Error> {
    state.store.update(id, body(payload)?).map(Json)
}

pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Query(query): Query<DeleteQuery>,
) -> Result<StatusCode, Error> {
    state
        .delete_service(id, query.trash_vault_items)
        .await
        .map(|()| StatusCode::NO_CONTENT)
}

/// The raw listing is parsed in memory and dropped; only cipher IDs, names and origins reach the ledger.
pub async fn import_bitwarden(
    State(state): State<AppState>,
    text: String,
) -> Result<Json<ImportResult>, Error> {
    let candidates = bitwarden::parse(&text).map_err(Error::Invalid)?;
    state.store.import(candidates).map(Json)
}

pub async fn vaultwarden_status(
    State(state): State<AppState>,
) -> Result<Json<VaultStatusResponse>, Error> {
    let cache = state.store.vault_status()?;
    let config = state.vaultwarden.config();
    Ok(Json(VaultStatusResponse {
        configured: config.is_configured(),
        public_url: config.public_url.clone(),
        item_count: cache.item_count,
        confirmed_link_count: cache.confirmed_link_count,
        suggested_link_count: cache.suggested_link_count,
        unlinked_service_count: cache.unlinked_service_count,
        unlinked_item_count: cache.unlinked_item_count,
        last_synced_at: cache.last_synced_at,
    }))
}

fn parse_push_request(
    payload: Result<Json<VaultPushRequest>, JsonRejection>,
) -> Result<(String, VaultPushOptions), Error> {
    let mut req = body(payload)?;
    if req.master_password.is_empty() {
        return Err(Error::Invalid(
            "マスターパスワードを入力してください".into(),
        ));
    }
    if !req.update_name && !req.update_folder {
        req.master_password.zeroize();
        return Err(Error::Invalid(
            "名前またはフォルダの少なくとも一方を選択してください".into(),
        ));
    }
    let password = std::mem::take(&mut req.master_password);
    req.master_password.zeroize();
    let exclude_cipher_ids: HashSet<String> = req
        .exclude_cipher_ids
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let options = VaultPushOptions {
        update_name: req.update_name,
        update_folder: req.update_folder,
        folder_protection: FolderProtection {
            skip_other: req.skip_other_folder.unwrap_or(true),
            preserve_existing: req.preserve_existing_folder.unwrap_or(true),
        },
        exclude_cipher_ids,
    };
    Ok((password, options))
}

pub async fn vaultwarden_push_preview(
    State(state): State<AppState>,
    payload: Result<Json<VaultPushRequest>, JsonRejection>,
) -> Result<Json<VaultPushPreviewResponse>, Error> {
    let (password, options) = parse_push_request(payload)?;
    let targets = state.store.confirmed_push_targets()?;
    state
        .vaultwarden
        .preview_push(password, targets, options)
        .await
        .map(Json)
}

pub async fn vaultwarden_push_apply(
    State(state): State<AppState>,
    payload: Result<Json<VaultPushRequest>, JsonRejection>,
) -> Result<Json<VaultPushApplyResponse>, Error> {
    let (password, options) = parse_push_request(payload)?;
    let targets = state.store.confirmed_push_targets()?;
    let (summary, renamed_items) = state
        .vaultwarden
        .apply_push(password, targets, options)
        .await?;
    if !renamed_items.is_empty() {
        state.store.update_vault_item_names(&renamed_items)?;
    }
    Ok(Json(summary))
}

pub async fn vaultwarden_sync(
    State(state): State<AppState>,
    payload: Result<Json<VaultSyncRequest>, JsonRejection>,
) -> Result<Json<SyncSummary>, Error> {
    let mut req = body(payload)?;
    if req.master_password.is_empty() {
        return Err(Error::Invalid(
            "マスターパスワードを入力してください".into(),
        ));
    }
    let password = std::mem::take(&mut req.master_password);
    req.master_password.zeroize();
    let items = state.vaultwarden.sync(password).await?;
    state.store.sync_vault_items(&items).map(Json)
}

pub async fn vaultwarden_items(
    State(state): State<AppState>,
    Query(query): Query<VaultItemsQuery>,
) -> Result<Json<VaultItemsResponse>, Error> {
    let listed = state.store.list_vault_items_filtered(&VaultItemsFilter {
        query: query.q.as_deref(),
        unlinked_only: query.unlinked_only,
        exclude_non_services: query.exclude_non_services,
    })?;
    Ok(Json(VaultItemsResponse {
        items: listed.items,
        total_count: listed.total_count,
        non_service_count: listed.non_service_count,
        excluded_non_service_count: listed.excluded_non_service_count,
    }))
}

pub async fn confirm_vault_link(
    State(state): State<AppState>,
    Path((id, cipher_id)): Path<(i64, String)>,
) -> Result<Json<Service>, Error> {
    state.store.confirm_vault_link(id, &cipher_id).map(Json)
}

pub async fn unlink_vault_link(
    State(state): State<AppState>,
    Path((id, cipher_id)): Path<(i64, String)>,
) -> Result<Json<Service>, Error> {
    state.store.unlink_vault_link(id, &cipher_id).map(Json)
}

pub async fn api_not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, "API route not found\n")
}
