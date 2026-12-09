//! Safe in-memory planning and payload construction for pushing service names and
//! category folders to Vaultwarden without decrypting or modifying cipher secrets.
use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zeroize::Zeroize;

use crate::{
    db::VaultPushTarget,
    service::Category,
    vaultwarden::{
        KdfConfig, SymmetricKey, SyncProfile, decrypt_cipher_string, decrypt_org_keys,
        derive_master_key, encrypt_type2_random, stretch_master_key,
    },
};

/// Folder protection policy when `update_folder` is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderProtection {
    pub skip_other: bool,
    pub preserve_existing: bool,
}

impl Default for FolderProtection {
    fn default() -> Self {
        Self {
            skip_other: true,
            preserve_existing: true,
        }
    }
}

/// Options controlling which fields and items are pushed to Vaultwarden.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultPushOptions {
    pub update_name: bool,
    pub update_folder: bool,
    pub folder_protection: FolderProtection,
    pub exclude_cipher_ids: HashSet<String>,
}

impl Default for VaultPushOptions {
    fn default() -> Self {
        Self {
            update_name: true,
            update_folder: true,
            folder_protection: FolderProtection::default(),
            exclude_cipher_ids: HashSet::new(),
        }
    }
}

/// Returns true when a cipher update failure indicates a systemic error (auth rejection or
/// schema-level 422 before any item succeeded) and remaining new folder creations / updates
/// should stop immediately.
#[must_use]
pub fn should_abort_push_after_cipher_error(
    updated_so_far: usize,
    http_status: Option<u16>,
) -> bool {
    match http_status {
        Some(401) => true,
        Some(403 | 422) => updated_so_far == 0,
        _ => false,
    }
}

/// Returns true when a folder creation failure indicates an auth rejection that will also
/// fail all remaining requests.
#[must_use]
pub fn should_abort_push_after_folder_error(http_status: Option<u16>) -> bool {
    matches!(http_status, Some(401 | 403))
}

/// Action planned for one confirmed Vaultwarden item.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VaultPushItemStatus {
    Update,
    Unchanged,
    Excluded,
}

/// One confirmed Vaultwarden item in a dry-run push preview.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VaultPushPreviewItem {
    pub service_id: i64,
    pub service_name: String,
    pub category: Category,
    pub cipher_id: String,
    pub current_name: String,
    pub target_name: String,
    pub name_changed: bool,
    pub current_folder: Option<String>,
    pub target_folder: Option<String>,
    pub target_folder_exists: bool,
    pub folder_changed: bool,
    pub status: VaultPushItemStatus,
}

/// Dry-run preview of changes that would be pushed to Vaultwarden.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VaultPushPreviewResponse {
    pub items: Vec<VaultPushPreviewItem>,
    pub folders_to_create: Vec<String>,
    pub folders_existing: Vec<String>,
    pub to_update: usize,
    pub unchanged: usize,
    pub excluded: usize,
    pub missing_in_vault: usize,
}

impl VaultPushPreviewResponse {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            items: Vec::new(),
            folders_to_create: Vec::new(),
            folders_existing: Vec::new(),
            to_update: 0,
            unchanged: 0,
            excluded: 0,
            missing_in_vault: 0,
        }
    }
}

/// Non-secret failure details for one cipher during push execution.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VaultPushFailure {
    pub service_id: i64,
    pub service_name: String,
    pub cipher_id: String,
    pub error: String,
}

/// Result summary returned after applying updates to Vaultwarden.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VaultPushApplyResponse {
    pub updated: usize,
    pub skipped: usize,
    pub excluded: usize,
    pub missing_in_vault: usize,
    pub failed: usize,
    pub folders_created: Vec<String>,
    pub folders_reused: Vec<String>,
    pub failures: Vec<VaultPushFailure>,
}

impl VaultPushApplyResponse {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            updated: 0,
            skipped: 0,
            excluded: 0,
            missing_in_vault: 0,
            failed: 0,
            folders_created: Vec::new(),
            folders_reused: Vec::new(),
            failures: Vec::new(),
        }
    }
}

/// Raw `/api/sync` payload preserving opaque encrypted cipher JSON verbatim so
/// secret fields are never decrypted or altered.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawSyncPayload {
    #[serde(alias = "Profile")]
    pub profile: SyncProfile,
    #[serde(default, alias = "Folders")]
    pub folders: Vec<SyncFolder>,
    #[serde(default, alias = "Ciphers")]
    pub ciphers: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncFolder {
    #[serde(alias = "Id")]
    pub id: String,
    #[serde(default, alias = "Name")]
    pub name: Option<String>,
}

/// Pre-encrypted update ready to be sent via `PUT /api/ciphers/{id}`.
/// Holds no decryption keys; all key material is zeroized before this struct leaves planning.
pub struct PreparedCipherUpdate {
    pub service_id: i64,
    pub service_name: String,
    pub cipher_id: String,
    pub encrypted_for: String,
    pub raw_cipher: Map<String, Value>,
    pub name_changed: bool,
    pub encrypted_name: Option<String>,
    pub folder_changed: bool,
    pub target_folder_name: String,
    pub target_folder_existed: bool,
}

/// Failure kind returned while planning a Vaultwarden push in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanPushError {
    /// Master password derivation or user key decryption failed.
    Auth(String),
    /// Non-auth metadata or encryption preparation error.
    Invalid(String),
}

/// Complete push plan returned after all symmetric keys have been dropped and zeroized.
pub struct PreparedPush {
    pub preview: VaultPushPreviewResponse,
    pub folder_name_to_id: HashMap<String, String>,
    /// `(plaintext_folder_name, encrypted_folder_name)` pairs to create via `POST /api/folders`.
    pub folders_to_create_encrypted: Vec<(String, String)>,
    pub updates: Vec<PreparedCipherUpdate>,
}

/// Look up a JSON object field accepting `camelCase` (standard) or `PascalCase` (legacy).
fn get_field<'a>(obj: &'a Map<String, Value>, camel: &str, pascal: &str) -> Option<&'a Value> {
    obj.get(camel).or_else(|| obj.get(pascal))
}

fn get_nonempty_str<'a>(obj: &'a Map<String, Value>, camel: &str, pascal: &str) -> Option<&'a str> {
    get_field(obj, camel, pascal)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Build a Vaultwarden `PUT /api/ciphers/{id}` request payload from a raw `/api/sync` cipher object.
///
/// Encrypted secret fields (`login`, `card`, `notes`, `fields`, `identity`, `secureNote`,
/// `sshKey`, `bankAccount`, `driversLicense`, `passport`, `passwordHistory`, `key`) are copied
/// verbatim without decryption or modification. Only `folderId` and/or `name` are replaced when
/// explicitly requested. `encryptedFor` is populated from the cipher or the acting user's profile
/// ID as required by Vaultwarden 1.37+ (`CipherData.encrypted_for`).
pub fn build_cipher_update_payload(
    raw_cipher: &Map<String, Value>,
    folder_update: Option<Option<&str>>,
    name_update: Option<&str>,
    encrypted_for: &str,
) -> Result<Value, String> {
    let cipher_type = get_field(raw_cipher, "type", "Type")
        .and_then(Value::as_i64)
        .ok_or_else(|| "missing cipher type".to_owned())?;

    let is_blob = get_field(raw_cipher, "data", "Data").is_some_and(Value::is_string);
    if is_blob && name_update.is_some() {
        return Err("cannot update name on blob-encrypted cipher".to_owned());
    }

    let trimmed_arg = encrypted_for.trim();
    let resolved_encrypted_for = if trimmed_arg.is_empty() {
        get_nonempty_str(raw_cipher, "encryptedFor", "EncryptedFor")
            .ok_or_else(|| "missing encryptedFor user id".to_owned())?
    } else {
        trimmed_arg
    };

    let mut out = Map::new();
    out.insert("type".to_owned(), Value::from(cipher_type));
    out.insert(
        "encryptedFor".to_owned(),
        Value::String(resolved_encrypted_for.to_owned()),
    );

    let folder_val = match folder_update {
        Some(Some(id)) => Value::String(id.to_owned()),
        Some(None) => Value::Null,
        None => get_nonempty_str(raw_cipher, "folderId", "FolderId")
            .map_or(Value::Null, |id| Value::String(id.to_owned())),
    };
    out.insert("folderId".to_owned(), folder_val);

    if let Some(enc_name) = name_update {
        out.insert("name".to_owned(), Value::String(enc_name.to_owned()));
    } else if let Some(existing_name) = get_field(raw_cipher, "name", "Name") {
        out.insert("name".to_owned(), existing_name.clone());
    }

    let org_val = get_nonempty_str(raw_cipher, "organizationId", "OrganizationId")
        .map_or(Value::Null, |id| Value::String(id.to_owned()));
    out.insert("organizationId".to_owned(), org_val);

    // Copy all opaque encrypted secret fields and cipher metadata verbatim.
    for (camel, pascal) in [
        ("key", "Key"),
        ("notes", "Notes"),
        ("fields", "Fields"),
        ("login", "Login"),
        ("secureNote", "SecureNote"),
        ("card", "Card"),
        ("identity", "Identity"),
        ("sshKey", "SshKey"),
        ("bankAccount", "BankAccount"),
        ("driversLicense", "DriversLicense"),
        ("passport", "Passport"),
        ("favorite", "Favorite"),
        ("reprompt", "Reprompt"),
        ("passwordHistory", "PasswordHistory"),
    ] {
        if let Some(value) = get_field(raw_cipher, camel, pascal) {
            out.insert(camel.to_owned(), value.clone());
        }
    }

    for (camel, pascal) in [
        ("archivedDate", "ArchivedDate"),
        ("encryptedByKeyId", "EncryptedByKeyId"),
    ] {
        if let Some(value) = get_field(raw_cipher, camel, pascal)
            && !value.is_null()
        {
            out.insert(camel.to_owned(), value.clone());
        }
    }

    // Only forward `data` when it is a v2 encrypted blob string (never the legacy v1 object).
    if is_blob && let Some(blob) = get_field(raw_cipher, "data", "Data") {
        out.insert("data".to_owned(), blob.clone());
    }

    // Pass revisionDate as lastKnownRevisionDate for optimistic concurrency protection.
    if let Some(rev) = get_nonempty_str(raw_cipher, "revisionDate", "RevisionDate") {
        out.insert(
            "lastKnownRevisionDate".to_owned(),
            Value::String(rev.to_owned()),
        );
    }

    Ok(Value::Object(out))
}

fn decrypt_folders(
    folders: &[SyncFolder],
    user_key: &SymmetricKey,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut id_to_name = HashMap::new();
    let mut name_to_id = HashMap::new();
    for folder in folders {
        let id = folder.id.trim();
        let Some(enc_name) = folder.name.as_deref() else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let Ok(bytes) = decrypt_cipher_string(enc_name, user_key) else {
            continue;
        };
        let Ok(name_raw) = String::from_utf8(bytes) else {
            continue;
        };
        let name = name_raw.trim().to_owned();
        if name.is_empty() {
            continue;
        }
        id_to_name.insert(id.to_owned(), name.clone());
        name_to_id.entry(name).or_insert_with(|| id.to_owned());
    }
    (id_to_name, name_to_id)
}

fn index_live_ciphers(ciphers: &[Value]) -> HashMap<String, &Map<String, Value>> {
    let mut map = HashMap::new();
    for value in ciphers {
        let Some(obj) = value.as_object() else {
            continue;
        };
        if get_field(obj, "deletedDate", "DeletedDate").is_some_and(|v| !v.is_null()) {
            continue;
        }
        let cipher_type = get_field(obj, "type", "Type").and_then(Value::as_i64);
        if cipher_type != Some(1) && cipher_type != Some(3) {
            continue;
        }
        let Some(id) = get_nonempty_str(obj, "id", "Id") else {
            continue;
        };
        map.insert(id.to_owned(), obj);
    }
    map
}

fn unlock_user_key(
    profile: &SyncProfile,
    fallback_key: Option<&str>,
    master_password: &str,
    kdf: KdfConfig,
) -> Result<SymmetricKey, String> {
    let mut master_key = derive_master_key(master_password, &profile.email, kdf)?;
    let stretched = stretch_master_key(&master_key);
    master_key.zeroize();

    let encrypted_user_key = profile
        .key
        .as_deref()
        .or(fallback_key)
        .ok_or_else(|| "missing user symmetric key in sync profile".to_owned())?;
    let mut raw_user_key = decrypt_cipher_string(encrypted_user_key, &stretched)?;
    let user_key = SymmetricKey::from_bytes(&raw_user_key)?;
    raw_user_key.zeroize();
    Ok(user_key)
}

struct PlanContext<'a> {
    user_key: &'a SymmetricKey,
    org_keys: &'a HashMap<String, SymmetricKey>,
    folder_id_to_name: &'a HashMap<String, String>,
    folder_name_to_id: &'a HashMap<String, String>,
    profile_user_id: Option<&'a str>,
    options: &'a VaultPushOptions,
    prepare_encrypted_writes: bool,
}

impl PlanContext<'_> {
    fn resolve_cipher_key(&self, raw: &Map<String, Value>) -> Option<SymmetricKey> {
        let base_key = match get_nonempty_str(raw, "organizationId", "OrganizationId") {
            Some(org_id) => self.org_keys.get(org_id)?,
            None => self.user_key,
        };
        match get_nonempty_str(raw, "key", "Key") {
            Some(enc_key) => {
                let mut raw_key = decrypt_cipher_string(enc_key, base_key).ok()?;
                let sym = SymmetricKey::from_bytes(&raw_key).ok();
                raw_key.zeroize();
                sym
            }
            None => Some(base_key.clone()),
        }
    }

    fn evaluate(
        &self,
        target: &VaultPushTarget,
        raw: &Map<String, Value>,
    ) -> Result<Option<(VaultPushPreviewItem, Option<PreparedCipherUpdate>)>, String> {
        let Some(active_key) = self.resolve_cipher_key(raw) else {
            return Ok(None);
        };

        let is_blob = get_field(raw, "data", "Data").is_some_and(Value::is_string);
        let current_name = if let Some(enc_name) = get_nonempty_str(raw, "name", "Name") {
            let Ok(name_bytes) = decrypt_cipher_string(enc_name, &active_key) else {
                return Ok(None);
            };
            let Ok(name_raw) = String::from_utf8(name_bytes) else {
                return Ok(None);
            };
            name_raw
        } else if is_blob {
            String::new()
        } else {
            return Ok(None);
        };

        let current_folder = get_nonempty_str(raw, "folderId", "FolderId")
            .and_then(|fid| self.folder_id_to_name.get(fid).cloned());
        let category_folder = target.category.label();
        let target_folder_exists = self.folder_name_to_id.contains_key(category_folder);

        let skip_by_other =
            self.options.folder_protection.skip_other && target.category == Category::Other;
        let skip_by_existing =
            self.options.folder_protection.preserve_existing && current_folder.is_some();
        let should_assign_folder =
            self.options.update_folder && !skip_by_other && !skip_by_existing;

        let name_changed =
            self.options.update_name && !is_blob && current_name != target.service_name;
        let folder_changed =
            should_assign_folder && current_folder.as_deref() != Some(category_folder);
        let status = if self.options.exclude_cipher_ids.contains(&target.cipher_id) {
            VaultPushItemStatus::Excluded
        } else if name_changed || folder_changed {
            VaultPushItemStatus::Update
        } else {
            VaultPushItemStatus::Unchanged
        };

        let target_name = if self.options.update_name && !is_blob {
            target.service_name.clone()
        } else {
            current_name.clone()
        };
        let target_folder = if should_assign_folder {
            Some(category_folder.to_owned())
        } else {
            current_folder.clone()
        };

        let update = if status == VaultPushItemStatus::Update && self.prepare_encrypted_writes {
            let encrypted_for = self
                .profile_user_id
                .or_else(|| get_nonempty_str(raw, "encryptedFor", "EncryptedFor"))
                .ok_or_else(|| "missing user id for encryptedFor".to_owned())?
                .to_owned();
            let encrypted_name = if name_changed {
                Some(encrypt_type2_random(
                    target.service_name.as_bytes(),
                    &active_key,
                )?)
            } else {
                None
            };
            Some(PreparedCipherUpdate {
                service_id: target.service_id,
                service_name: target.service_name.clone(),
                cipher_id: target.cipher_id.clone(),
                encrypted_for,
                raw_cipher: raw.clone(),
                name_changed,
                encrypted_name,
                folder_changed,
                target_folder_name: category_folder.to_owned(),
                target_folder_existed: target_folder_exists,
            })
        } else {
            None
        };

        Ok(Some((
            VaultPushPreviewItem {
                service_id: target.service_id,
                service_name: target.service_name.clone(),
                category: target.category,
                cipher_id: target.cipher_id.clone(),
                current_name,
                target_name,
                name_changed,
                current_folder,
                target_folder,
                target_folder_exists,
                folder_changed,
                status,
            },
            update,
        )))
    }
}

fn sort_preview_items(items: &mut [VaultPushPreviewItem]) {
    items.sort_by(|a, b| {
        let rank = |status: VaultPushItemStatus| match status {
            VaultPushItemStatus::Update => 0,
            VaultPushItemStatus::Excluded => 1,
            VaultPushItemStatus::Unchanged => 2,
        };
        rank(a.status)
            .cmp(&rank(b.status))
            .then_with(|| {
                a.service_name
                    .to_lowercase()
                    .cmp(&b.service_name.to_lowercase())
            })
            .then_with(|| a.service_id.cmp(&b.service_id))
            .then_with(|| a.cipher_id.cmp(&b.cipher_id))
    });
}

/// Derive vault keys in memory, plan folder/name updates for confirmed targets,
/// pre-encrypt new folder names and updated cipher names (when `prepare_encrypted_writes` is true),
/// and zeroize all key material before returning.
pub fn plan_push(
    payload: &RawSyncPayload,
    fallback_key: Option<&str>,
    master_password: &str,
    kdf: KdfConfig,
    targets: &[VaultPushTarget],
    options: &VaultPushOptions,
    prepare_encrypted_writes: bool,
) -> Result<PreparedPush, PlanPushError> {
    let user_key = unlock_user_key(&payload.profile, fallback_key, master_password, kdf)
        .map_err(PlanPushError::Auth)?;
    let org_keys = decrypt_org_keys(&payload.profile, &user_key);
    let (folder_id_to_name, folder_name_to_id) = decrypt_folders(&payload.folders, &user_key);
    let cipher_map = index_live_ciphers(&payload.ciphers);

    let profile_user_id = payload
        .profile
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let ctx = PlanContext {
        user_key: &user_key,
        org_keys: &org_keys,
        folder_id_to_name: &folder_id_to_name,
        folder_name_to_id: &folder_name_to_id,
        profile_user_id,
        options,
        prepare_encrypted_writes,
    };

    let mut items = Vec::new();
    let mut updates = Vec::new();
    let mut folders_to_create = BTreeSet::new();
    let mut folders_existing = BTreeSet::new();
    let mut to_update = 0;
    let mut unchanged = 0;
    let mut excluded = 0;
    let mut missing_in_vault = 0;

    for target in targets {
        let Some(&raw) = cipher_map.get(&target.cipher_id) else {
            missing_in_vault += 1;
            continue;
        };
        let Some((item, update)) = ctx.evaluate(target, raw).map_err(PlanPushError::Invalid)?
        else {
            missing_in_vault += 1;
            continue;
        };

        match item.status {
            VaultPushItemStatus::Update => {
                to_update += 1;
                if item.folder_changed
                    && let Some(folder_name) = &item.target_folder
                {
                    if item.target_folder_exists {
                        folders_existing.insert(folder_name.clone());
                    } else {
                        folders_to_create.insert(folder_name.clone());
                    }
                }
            }
            VaultPushItemStatus::Excluded => excluded += 1,
            VaultPushItemStatus::Unchanged => unchanged += 1,
        }
        items.push(item);
        if let Some(upd) = update {
            updates.push(upd);
        }
    }

    sort_preview_items(&mut items);

    let mut folders_to_create_encrypted = Vec::new();
    if prepare_encrypted_writes {
        for folder_name in &folders_to_create {
            let enc = encrypt_type2_random(folder_name.as_bytes(), &user_key)
                .map_err(PlanPushError::Invalid)?;
            folders_to_create_encrypted.push((folder_name.clone(), enc));
        }
    }

    Ok(PreparedPush {
        preview: VaultPushPreviewResponse {
            items,
            folders_to_create: folders_to_create.into_iter().collect(),
            folders_existing: folders_existing.into_iter().collect(),
            to_update,
            unchanged,
            excluded,
            missing_in_vault,
        },
        folder_name_to_id,
        folders_to_create_encrypted,
        updates,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vaultwarden::encrypt_type2;
    use serde_json::json;

    fn test_keys() -> (SymmetricKey, KdfConfig, String) {
        let kdf = KdfConfig::Pbkdf2Sha256 { iterations: 1000 };
        let master = derive_master_key("pw", "u@example.com", kdf).expect("derive");
        let stretched = stretch_master_key(&master);
        let user_key = SymmetricKey {
            enc: [0x11; 32],
            mac: Some([0x22; 32]),
        };
        let mut raw = Vec::with_capacity(64);
        raw.extend_from_slice(&user_key.enc);
        raw.extend_from_slice(&user_key.mac.expect("mac"));
        let enc_user_key = encrypt_type2(&raw, &[0x01; 16], &stretched);
        (user_key, kdf, enc_user_key)
    }

    fn enc(key: &SymmetricKey, text: &str) -> String {
        encrypt_type2(text.as_bytes(), &[0x05; 16], key)
    }

    fn sample_payload_and_targets() -> (
        SymmetricKey,
        SymmetricKey,
        KdfConfig,
        RawSyncPayload,
        Vec<VaultPushTarget>,
    ) {
        let (user_key, kdf, enc_user_key) = test_keys();
        let per_cipher_key = SymmetricKey {
            enc: [0x77; 32],
            mac: Some([0x88; 32]),
        };
        let mut per_raw = Vec::with_capacity(64);
        per_raw.extend_from_slice(&per_cipher_key.enc);
        per_raw.extend_from_slice(&per_cipher_key.mac.expect("mac"));
        let enc_per_key = encrypt_type2(&per_raw, &[0x06; 16], &user_key);

        let payload = RawSyncPayload {
            profile: SyncProfile {
                id: Some("user-uuid-test".into()),
                email: "u@example.com".into(),
                key: Some(enc_user_key),
                private_key: None,
                organizations: vec![],
                kdf: None,
                kdf_iterations: None,
                kdf_memory: None,
                kdf_parallelism: None,
            },
            folders: vec![SyncFolder {
                id: "folder-bank".into(),
                name: Some(enc(&user_key, "銀行")),
            }],
            ciphers: vec![
                json!({
                    "id": "c-bank",
                    "type": 1,
                    "folderId": null,
                    "name": enc(&user_key, "example-bank.co.jp"),
                    "login": {"username": "2.u", "password": "2.p"}
                }),
                json!({
                    "id": "c-card",
                    "type": 3,
                    "folderId": null,
                    "key": enc_per_key,
                    "name": enc(&per_cipher_key, "Old Card"),
                    "card": {"number": "2.cardnum"}
                }),
                json!({
                    "id": "c-same",
                    "type": 1,
                    "folderId": "folder-bank",
                    "name": enc(&user_key, "同じ銀行"),
                    "login": {"username": "2.u2"}
                }),
                json!({
                    "id": "c-excluded",
                    "type": 1,
                    "folderId": null,
                    "name": enc(&user_key, "excluded-sec"),
                    "login": {}
                }),
            ],
        };
        let targets = vec![
            VaultPushTarget {
                service_id: 1,
                service_name: "サンプル銀行".into(),
                category: Category::Bank,
                cipher_id: "c-bank".into(),
            },
            VaultPushTarget {
                service_id: 2,
                service_name: "サンプルカード".into(),
                category: Category::CreditCard,
                cipher_id: "c-card".into(),
            },
            VaultPushTarget {
                service_id: 3,
                service_name: "同じ銀行".into(),
                category: Category::Bank,
                cipher_id: "c-same".into(),
            },
            VaultPushTarget {
                service_id: 4,
                service_name: "除外証券".into(),
                category: Category::Securities,
                cipher_id: "c-excluded".into(),
            },
            VaultPushTarget {
                service_id: 5,
                service_name: "消えたサービス".into(),
                category: Category::Web,
                cipher_id: "c-missing".into(),
            },
        ];
        (user_key, per_cipher_key, kdf, payload, targets)
    }

    #[test]
    fn build_cipher_update_payload_preserves_all_secret_ciphertexts_and_drops_legacy_data_object() {
        let raw_val = json!({
            "id": "cipher-1",
            "organizationId": null,
            "folderId": "old-folder",
            "type": 1,
            "name": "2.old-name",
            "notes": "2.secret-notes",
            "favorite": true,
            "reprompt": 1,
            "key": "2.per-cipher-key",
            "revisionDate": "2026-12-09T01:02:03.000Z",
            "login": {
                "username": "2.secret-user",
                "password": "2.secret-pass",
                "totp": "2.secret-totp",
                "uris": [{"uri": "2.secret-uri", "match": null}]
            },
            "fields": [{"name": "2.pin", "value": "2.1234", "type": 1}],
            "passwordHistory": [{"password": "2.old-pass", "lastUsedDate": "2026-01-01T00:00:00Z"}],
            "data": {"name": "2.old-name", "notes": "2.secret-notes"},
            "object": "cipherDetails"
        });
        let raw = raw_val.as_object().expect("object");
        let built = build_cipher_update_payload(
            raw,
            Some(Some("new-folder")),
            Some("2.new-name"),
            "user-uuid-1",
        )
        .expect("payload built");

        assert_eq!(
            built["encryptedFor"], "user-uuid-1",
            "encryptedFor populated"
        );
        assert_eq!(built["folderId"], "new-folder", "folderId updated");
        assert_eq!(built["name"], "2.new-name", "name updated");
        assert_eq!(built["notes"], raw_val["notes"], "notes preserved verbatim");
        assert_eq!(built["login"], raw_val["login"], "login preserved verbatim");
        assert_eq!(
            built["fields"], raw_val["fields"],
            "fields preserved verbatim"
        );
        assert_eq!(
            built["passwordHistory"], raw_val["passwordHistory"],
            "passwordHistory preserved verbatim"
        );
        assert_eq!(built["favorite"], true, "favorite preserved");
        assert_eq!(built["reprompt"], 1, "reprompt preserved");
        assert_eq!(built["key"], "2.per-cipher-key", "per-cipher key preserved");
        assert_eq!(
            built["lastKnownRevisionDate"], "2026-12-09T01:02:03.000Z",
            "revisionDate mapped to lastKnownRevisionDate"
        );
        assert!(
            built.get("data").is_none(),
            "legacy v1 data object must not be sent"
        );
        assert!(
            built.get("object").is_none(),
            "server-only object tag must not be sent"
        );
    }

    #[test]
    fn plan_push_detects_new_existing_unchanged_excluded_and_per_cipher_key() {
        let (user_key, per_cipher_key, kdf, payload, targets) = sample_payload_and_targets();
        let mut exclude = HashSet::new();
        exclude.insert("c-excluded".to_owned());
        let opts = VaultPushOptions {
            update_name: true,
            update_folder: true,
            folder_protection: FolderProtection::default(),
            exclude_cipher_ids: exclude,
        };

        let planned = plan_push(&payload, None, "pw", kdf, &targets, &opts, true).expect("plan");
        assert_eq!(planned.preview.to_update, 2, "two items to update");
        assert_eq!(planned.preview.unchanged, 1, "one unchanged");
        assert_eq!(planned.preview.excluded, 1, "one excluded");
        assert_eq!(planned.preview.missing_in_vault, 1, "one missing in vault");
        assert_eq!(
            planned.preview.folders_to_create,
            vec!["クレジットカード"],
            "excluded Securities folder must not be created"
        );
        assert_eq!(
            planned.preview.folders_existing,
            vec!["銀行"],
            "existing Bank folder reused"
        );
        assert_eq!(
            planned.folders_to_create_encrypted.len(),
            1,
            "one encrypted folder prepared"
        );
        let dec_folder = String::from_utf8(
            decrypt_cipher_string(&planned.folders_to_create_encrypted[0].1, &user_key)
                .expect("decrypt folder"),
        )
        .expect("utf8");
        assert_eq!(
            dec_folder, "クレジットカード",
            "folder ciphertext round-trips"
        );

        let card_upd = planned
            .updates
            .iter()
            .find(|u| u.cipher_id == "c-card")
            .expect("card update");
        let card_enc_name = card_upd.encrypted_name.as_deref().expect("enc name");
        let dec_card_name = String::from_utf8(
            decrypt_cipher_string(card_enc_name, &per_cipher_key).expect("decrypt with cipher key"),
        )
        .expect("utf8");
        assert_eq!(dec_card_name, "サンプルカード", "card name round-trips");
        assert!(
            decrypt_cipher_string(card_enc_name, &user_key).is_err(),
            "per-cipher-key item must not be encrypted with user_key"
        );
        assert_eq!(card_upd.encrypted_for, "user-uuid-test");
    }

    #[test]
    fn build_cipher_update_payload_prefers_acting_user_encrypted_for_and_handles_fallbacks() {
        let org_cipher = json!({
            "id": "cipher-org",
            "organizationId": "org-1",
            "type": 1,
            "name": "2.old",
            "encryptedFor": "previous-member-uuid"
        });
        let built = build_cipher_update_payload(
            org_cipher.as_object().expect("obj"),
            None,
            None,
            "acting-user-uuid",
        )
        .expect("acting user overrides stale encryptedFor");
        assert_eq!(built["encryptedFor"], "acting-user-uuid");

        let pascal_fallback = json!({
            "Id": "cipher-2",
            "Type": 1,
            "Name": "2.old",
            "EncryptedFor": "pascal-owner-uuid"
        });
        let built_fallback = build_cipher_update_payload(
            pascal_fallback.as_object().expect("obj"),
            None,
            None,
            "   ",
        )
        .expect("falls back to PascalCase EncryptedFor when acting user is blank");
        assert_eq!(built_fallback["encryptedFor"], "pascal-owner-uuid");

        let without = json!({
            "id": "cipher-3",
            "type": 1,
            "name": "2.old"
        });
        let err = build_cipher_update_payload(without.as_object().expect("obj"), None, None, "   ")
            .expect_err("empty encryptedFor must be rejected");
        assert!(err.contains("encryptedFor"));

        let (user_key, kdf, enc_user_key) = test_keys();
        let pascal_payload: RawSyncPayload = serde_json::from_value(json!({
            "Profile": {
                "Id": "pascal-profile-uuid",
                "Email": "u@example.com",
                "Key": enc_user_key,
                "Organizations": []
            },
            "Folders": [],
            "Ciphers": [{
                "Id": "c-pascal",
                "Type": 1,
                "Name": enc(&user_key, "old.example"),
                "Login": {}
            }]
        }))
        .expect("PascalCase payload deserializes");
        let target = vec![VaultPushTarget {
            service_id: 1,
            service_name: "新サービス".into(),
            category: Category::Web,
            cipher_id: "c-pascal".into(),
        }];
        let opts = VaultPushOptions {
            update_name: true,
            update_folder: false,
            ..VaultPushOptions::default()
        };
        let planned = plan_push(&pascal_payload, None, "pw", kdf, &target, &opts, true)
            .expect("PascalCase Profile.Id populates encrypted_for");
        assert_eq!(planned.updates[0].encrypted_for, "pascal-profile-uuid");

        let mut no_id_payload = pascal_payload;
        no_id_payload.profile.id = None;
        let err = plan_push(&no_id_payload, None, "pw", kdf, &target, &opts, true)
            .err()
            .expect("missing profile id errors when preparing writes");
        assert!(
            matches!(err, PlanPushError::Invalid(_)),
            "missing profile id must be PlanPushError::Invalid, not Auth: {err:?}"
        );
    }

    fn protection_payload_and_targets() -> (KdfConfig, RawSyncPayload, Vec<VaultPushTarget>) {
        let (user_key, kdf, enc_user_key) = test_keys();
        let payload = RawSyncPayload {
            profile: SyncProfile {
                id: Some("user-uuid-protect".into()),
                email: "u@example.com".into(),
                key: Some(enc_user_key),
                private_key: None,
                organizations: vec![],
                kdf: None,
                kdf_iterations: None,
                kdf_memory: None,
                kdf_parallelism: None,
            },
            folders: vec![SyncFolder {
                id: "folder-custom".into(),
                name: Some(enc(&user_key, "独自フォルダ")),
            }],
            ciphers: vec![
                json!({
                    "id": "c-other-same-name",
                    "type": 1,
                    "folderId": null,
                    "name": enc(&user_key, "未分類サービス"),
                    "login": {}
                }),
                json!({
                    "id": "c-other-rename",
                    "type": 1,
                    "folderId": null,
                    "name": enc(&user_key, "old-other.example"),
                    "login": {}
                }),
                json!({
                    "id": "c-existing-same-name",
                    "type": 1,
                    "folderId": "folder-custom",
                    "name": enc(&user_key, "既存フォルダ銀行"),
                    "login": {}
                }),
                json!({
                    "id": "c-existing-rename",
                    "type": 1,
                    "folderId": "folder-custom",
                    "name": enc(&user_key, "old-custom-bank"),
                    "login": {}
                }),
                json!({
                    "id": "c-unassigned-card",
                    "type": 3,
                    "folderId": null,
                    "name": enc(&user_key, "新カード"),
                    "card": {}
                }),
            ],
        };
        let targets = vec![
            VaultPushTarget {
                service_id: 1,
                service_name: "未分類サービス".into(),
                category: Category::Other,
                cipher_id: "c-other-same-name".into(),
            },
            VaultPushTarget {
                service_id: 2,
                service_name: "リネームその他".into(),
                category: Category::Other,
                cipher_id: "c-other-rename".into(),
            },
            VaultPushTarget {
                service_id: 3,
                service_name: "既存フォルダ銀行".into(),
                category: Category::Bank,
                cipher_id: "c-existing-same-name".into(),
            },
            VaultPushTarget {
                service_id: 4,
                service_name: "既存フォルダ銀行2".into(),
                category: Category::Bank,
                cipher_id: "c-existing-rename".into(),
            },
            VaultPushTarget {
                service_id: 5,
                service_name: "新カード".into(),
                category: Category::CreditCard,
                cipher_id: "c-unassigned-card".into(),
            },
        ];
        (kdf, payload, targets)
    }

    #[test]
    fn plan_push_respects_skip_other_folder_and_preserve_existing_folder() {
        let (kdf, payload, targets) = protection_payload_and_targets();

        // Default options: skip_other_folder=true, preserve_existing_folder=true.
        let protected = plan_push(
            &payload,
            None,
            "pw",
            kdf,
            &targets,
            &VaultPushOptions::default(),
            true,
        )
        .expect("protected plan");
        assert_eq!(protected.preview.to_update, 3);
        assert_eq!(protected.preview.unchanged, 2);
        assert_eq!(
            protected.preview.folders_to_create,
            vec!["クレジットカード"],
            "must not create その他 or 銀行 when protected"
        );
        assert!(protected.preview.folders_existing.is_empty());

        let other_rename = protected
            .preview
            .items
            .iter()
            .find(|i| i.cipher_id == "c-other-rename")
            .expect("other rename item");
        assert!(other_rename.name_changed);
        assert!(!other_rename.folder_changed);
        assert_eq!(other_rename.target_folder, None);
        assert_eq!(other_rename.status, VaultPushItemStatus::Update);

        let existing_rename = protected
            .preview
            .items
            .iter()
            .find(|i| i.cipher_id == "c-existing-rename")
            .expect("existing rename item");
        assert!(existing_rename.name_changed);
        assert!(!existing_rename.folder_changed);
        assert_eq!(
            existing_rename.target_folder.as_deref(),
            Some("独自フォルダ")
        );

        // Both protections disabled: all 5 items change folders.
        let unprotected = plan_push(
            &payload,
            None,
            "pw",
            kdf,
            &targets,
            &VaultPushOptions {
                folder_protection: FolderProtection {
                    skip_other: false,
                    preserve_existing: false,
                },
                ..VaultPushOptions::default()
            },
            true,
        )
        .expect("unprotected plan");
        assert_eq!(unprotected.preview.to_update, 5);
        assert_eq!(unprotected.preview.unchanged, 0);
        assert_eq!(
            unprotected.preview.folders_to_create,
            vec!["その他", "クレジットカード", "銀行"]
        );
    }

    #[test]
    fn abort_heuristics_distinguish_systemic_from_item_errors() {
        assert!(should_abort_push_after_cipher_error(0, Some(401)));
        assert!(should_abort_push_after_cipher_error(2, Some(401)));
        assert!(should_abort_push_after_cipher_error(0, Some(403)));
        assert!(!should_abort_push_after_cipher_error(1, Some(403)));
        assert!(should_abort_push_after_cipher_error(0, Some(422)));
        assert!(!should_abort_push_after_cipher_error(1, Some(422)));
        assert!(!should_abort_push_after_cipher_error(0, Some(500)));
        assert!(!should_abort_push_after_cipher_error(0, None));

        assert!(should_abort_push_after_folder_error(Some(401)));
        assert!(should_abort_push_after_folder_error(Some(403)));
        assert!(!should_abort_push_after_folder_error(Some(500)));
        assert!(!should_abort_push_after_folder_error(None));
    }
}
