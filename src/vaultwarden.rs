//! Vaultwarden API client and in-memory decryption (PBKDF2 / Argon2id + AES-256-CBC-HMAC + RSA-OAEP).
//!
//! Master passwords, derived keys, access tokens, usernames, passwords, TOTP seeds, notes,
//! custom fields, and full URL paths/queries are never persisted or logged.
use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    time::Duration,
};

use aes::Aes256;
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use cbc::{
    Decryptor, Encryptor,
    cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7},
};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use rsa::{Oaep, PrivateKey, pkcs8::DecodePrivateKey};
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::{
    Error,
    db::VaultPushTarget,
    service::origin_of,
    vaultwarden_push::{
        PlanPushError, PreparedPush, RawSyncPayload, VaultPushApplyResponse, VaultPushFailure,
        VaultPushOptions, VaultPushPreviewResponse, build_cipher_update_payload, plan_push,
    },
};

pub const DEFAULT_PUBLIC_URL: &str = "https://vault.sis.jp";

/// Non-secret metadata extracted from a Vaultwarden / Bitwarden Login or Card item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultItemInput {
    pub cipher_id: String,
    pub name: String,
    /// Deduplicated `scheme://host[:port]` origins only.
    pub uris: Vec<String>,
}

/// Vaultwarden runtime configuration from environment variables.
#[derive(Clone)]
pub struct Config {
    pub api_url: Option<String>,
    pub public_url: String,
    pub client_id: Option<String>,
    client_secret: Option<String>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("api_url", &self.api_url)
            .field("public_url", &self.public_url)
            .field("client_id", &self.client_id)
            .field("client_secret_set", &self.client_secret.is_some())
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_url: None,
            public_url: DEFAULT_PUBLIC_URL.to_owned(),
            client_id: None,
            client_secret: None,
        }
    }
}

impl Config {
    #[must_use]
    pub fn from_env() -> Self {
        let env_opt = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let api_url = env_opt("VAULTWARDEN_URL").map(|u| u.trim_end_matches('/').to_owned());
        let public_url = env_opt("VAULTWARDEN_PUBLIC_URL").map_or_else(
            || DEFAULT_PUBLIC_URL.to_owned(),
            |u| u.trim_end_matches('/').to_owned(),
        );
        let client_id = env_opt("VAULTWARDEN_CLIENT_ID");
        let client_secret = env_opt("VAULTWARDEN_CLIENT_SECRET");
        Self {
            api_url,
            public_url,
            client_id,
            client_secret,
        }
    }

    #[must_use]
    pub fn new(
        api_url: Option<String>,
        public_url: Option<String>,
        client_id: Option<String>,
        client_secret: Option<String>,
    ) -> Self {
        Self {
            api_url: api_url
                .map(|u| u.trim().trim_end_matches('/').to_owned())
                .filter(|u| !u.is_empty()),
            public_url: public_url
                .map(|u| u.trim().trim_end_matches('/').to_owned())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| DEFAULT_PUBLIC_URL.to_owned()),
            client_id: client_id
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            client_secret: client_secret
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
        }
    }

    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.api_url.is_some() && self.client_id.is_some() && self.client_secret.is_some()
    }

    #[must_use]
    pub fn item_url(&self, cipher_id: &str) -> String {
        format!("{}/#/vault?itemId={cipher_id}", self.public_url)
    }
}

/// KDF parameters returned by Vaultwarden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KdfConfig {
    Pbkdf2Sha256 {
        iterations: u32,
    },
    Argon2id {
        iterations: u32,
        memory_mib: u32,
        parallelism: u32,
    },
}

impl KdfConfig {
    pub fn from_params(
        kdf: Option<u8>,
        iterations: Option<u32>,
        memory_mib: Option<u32>,
        parallelism: Option<u32>,
    ) -> Result<Self, String> {
        match kdf.unwrap_or(0) {
            0 => {
                let iterations = iterations.unwrap_or(600_000);
                if iterations == 0 {
                    return Err("PBKDF2 iterations must be > 0".into());
                }
                Ok(Self::Pbkdf2Sha256 { iterations })
            }
            1 => {
                let iterations = iterations.unwrap_or(3);
                let memory_mib = memory_mib.unwrap_or(64);
                let parallelism = parallelism.unwrap_or(4);
                if iterations == 0 || memory_mib == 0 || parallelism == 0 {
                    return Err("Argon2id parameters must be > 0".into());
                }
                Ok(Self::Argon2id {
                    iterations,
                    memory_mib,
                    parallelism,
                })
            }
            other => Err(format!("unsupported KDF type: {other}")),
        }
    }
}

/// 64-byte Bitwarden symmetric key (32-byte encryption key + optional 32-byte MAC key).
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SymmetricKey {
    pub enc: [u8; 32],
    pub mac: Option<[u8; 32]>,
}

impl SymmetricKey {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        match bytes.len() {
            64 => {
                let mut enc = [0u8; 32];
                let mut mac = [0u8; 32];
                enc.copy_from_slice(&bytes[..32]);
                mac.copy_from_slice(&bytes[32..64]);
                Ok(Self {
                    enc,
                    mac: Some(mac),
                })
            }
            32 => {
                let mut enc = [0u8; 32];
                enc.copy_from_slice(bytes);
                Ok(Self { enc, mac: None })
            }
            len => Err(format!("unexpected symmetric key length: {len}")),
        }
    }
}

/// Derive the 32-byte master key from master password and user email.
pub fn derive_master_key(password: &str, email: &str, kdf: KdfConfig) -> Result<[u8; 32], String> {
    let email_lower = email.trim().to_lowercase();
    let mut key = [0u8; 32];
    match kdf {
        KdfConfig::Pbkdf2Sha256 { iterations } => {
            pbkdf2::pbkdf2_hmac::<Sha256>(
                password.as_bytes(),
                email_lower.as_bytes(),
                iterations,
                &mut key,
            );
        }
        KdfConfig::Argon2id {
            iterations,
            memory_mib,
            parallelism,
        } => {
            let salt = Sha256::digest(email_lower.as_bytes());
            let m_cost = memory_mib
                .checked_mul(1024)
                .ok_or_else(|| "Argon2id memory overflow".to_owned())?;
            let params = Params::new(m_cost, iterations, parallelism, Some(32))
                .map_err(|e| format!("invalid Argon2id params: {e}"))?;
            let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
            argon2
                .hash_password_into(password.as_bytes(), &salt, &mut key)
                .map_err(|e| format!("Argon2id derivation failed: {e}"))?;
        }
    }
    Ok(key)
}

/// Stretch a 32-byte master key into 32-byte enc + 32-byte mac keys via HKDF-Expand-SHA256.
#[must_use]
pub fn stretch_master_key(master_key: &[u8; 32]) -> SymmetricKey {
    let hk = Hkdf::<Sha256>::from_prk(master_key).expect("32-byte PRK is valid for SHA-256");
    let mut enc = [0u8; 32];
    let mut mac = [0u8; 32];
    hk.expand(b"enc", &mut enc)
        .expect("32-byte HKDF output is valid");
    hk.expand(b"mac", &mut mac)
        .expect("32-byte HKDF output is valid");
    SymmetricKey {
        enc,
        mac: Some(mac),
    }
}

/// Decrypt a Bitwarden symmetric `CipherString` (`0.iv|ct` or `2.iv|ct|mac`).
pub fn decrypt_cipher_string(cipher_str: &str, key: &SymmetricKey) -> Result<Vec<u8>, String> {
    let (kind, rest) = cipher_str
        .split_once('.')
        .ok_or_else(|| "malformed cipher string".to_owned())?;
    let parts: Vec<&str> = rest.split('|').collect();
    match kind {
        "2" => {
            if parts.len() != 3 {
                return Err("type 2 cipher string requires iv|ct|mac".into());
            }
            let mac_key = key
                .mac
                .as_ref()
                .ok_or_else(|| "MAC key required for type 2 cipher string".to_owned())?;
            let iv = B64
                .decode(parts[0])
                .map_err(|_| "invalid base64 IV".to_owned())?;
            let ct = B64
                .decode(parts[1])
                .map_err(|_| "invalid base64 ciphertext".to_owned())?;
            let expected_mac = B64
                .decode(parts[2])
                .map_err(|_| "invalid base64 MAC".to_owned())?;

            let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(mac_key)
                .map_err(|_| "HMAC key init failed".to_owned())?;
            mac.update(&iv);
            mac.update(&ct);
            mac.verify_slice(&expected_mac)
                .map_err(|_| "MAC verification failed".to_owned())?;

            aes_cbc_decrypt(&key.enc, &iv, &ct)
        }
        "0" => {
            if parts.len() != 2 {
                return Err("type 0 cipher string requires iv|ct".into());
            }
            let iv = B64
                .decode(parts[0])
                .map_err(|_| "invalid base64 IV".to_owned())?;
            let ct = B64
                .decode(parts[1])
                .map_err(|_| "invalid base64 ciphertext".to_owned())?;
            aes_cbc_decrypt(&key.enc, &iv, &ct)
        }
        other => Err(format!("unsupported symmetric cipher type: {other}")),
    }
}

fn aes_cbc_decrypt(enc_key: &[u8; 32], iv: &[u8], ct: &[u8]) -> Result<Vec<u8>, String> {
    let iv_arr: &[u8; 16] = iv
        .try_into()
        .map_err(|_| "IV must be 16 bytes".to_owned())?;
    let decryptor = Decryptor::<Aes256>::new(enc_key.into(), iv_arr.into());
    decryptor
        .decrypt_padded_vec::<Pkcs7>(ct)
        .map_err(|_| "AES-CBC decryption failed".to_owned())
}

/// Encrypt bytes into a type-2 (`AesCbc256_HmacSha256_B64`) `CipherString`.
/// Exposed for integration tests and mock Vaultwarden servers.
#[must_use]
pub fn encrypt_type2(plaintext: &[u8], iv: &[u8; 16], key: &SymmetricKey) -> String {
    let encryptor = Encryptor::<Aes256>::new((&key.enc).into(), iv.into());
    let ct = encryptor.encrypt_padded_vec::<Pkcs7>(plaintext);
    let mac_key = key
        .mac
        .as_ref()
        .expect("type 2 encryption requires a MAC key");
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(mac_key).expect("HMAC accepts 32-byte key");
    mac.update(iv);
    mac.update(&ct);
    let tag = mac.finalize().into_bytes();
    format!(
        "2.{}|{}|{}",
        B64.encode(iv),
        B64.encode(&ct),
        B64.encode(tag)
    )
}

/// Encrypt bytes into a type-2 (`AesCbc256_HmacSha256_B64`) `CipherString` using a fresh OS random IV.
pub fn encrypt_type2_random(plaintext: &[u8], key: &SymmetricKey) -> Result<String, String> {
    if key.mac.is_none() {
        return Err("MAC key required for type 2 encryption".to_owned());
    }
    let mut iv = [0u8; 16];
    getrandom::fill(&mut iv).map_err(|_| "failed to generate random IV".to_owned())?;
    let cipher_str = encrypt_type2(plaintext, &iv, key);
    iv.zeroize();
    Ok(cipher_str)
}

/// Decrypt a Bitwarden RSA `CipherString` (`3.ct` OAEP-SHA256 or `4.ct` OAEP-SHA1).
pub fn decrypt_rsa_cipher_string(
    cipher_str: &str,
    private_key: &PrivateKey,
) -> Result<Vec<u8>, String> {
    let (kind, rest) = cipher_str
        .split_once('.')
        .ok_or_else(|| "malformed RSA cipher string".to_owned())?;
    let ct_b64 = rest.split('|').next().unwrap_or_default();
    let ct = B64
        .decode(ct_b64)
        .map_err(|_| "invalid base64 RSA ciphertext".to_owned())?;
    match kind {
        "4" | "6" => private_key
            .decrypt(Oaep::<Sha1>::new(), &ct)
            .map_err(|_| "RSA-OAEP-SHA1 decryption failed".to_owned()),
        "3" | "5" => private_key
            .decrypt(Oaep::<Sha256>::new(), &ct)
            .map_err(|_| "RSA-OAEP-SHA256 decryption failed".to_owned()),
        other => Err(format!("unsupported RSA cipher type: {other}")),
    }
}

/// Deserialized subset of Vaultwarden `POST /identity/connect/token` response.
#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default, alias = "Kdf")]
    pub kdf: Option<u8>,
    #[serde(
        default,
        rename = "kdfIterations",
        alias = "KdfIterations",
        alias = "kdf_iterations"
    )]
    pub kdf_iterations: Option<u32>,
    #[serde(
        default,
        rename = "kdfMemory",
        alias = "KdfMemory",
        alias = "kdf_memory"
    )]
    pub kdf_memory: Option<u32>,
    #[serde(
        default,
        rename = "kdfParallelism",
        alias = "KdfParallelism",
        alias = "kdf_parallelism"
    )]
    pub kdf_parallelism: Option<u32>,
    #[serde(default, alias = "Key")]
    pub key: Option<String>,
}

/// Deserialized minimal subset of Vaultwarden `GET /api/sync` response.
/// Secret fields (username, password, totp, notes, fields, card) are intentionally omitted.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPayload {
    #[serde(alias = "Profile")]
    pub profile: SyncProfile,
    #[serde(default, alias = "Ciphers")]
    pub ciphers: Vec<SyncCipher>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProfile {
    #[serde(default, alias = "Id")]
    pub id: Option<String>,
    #[serde(alias = "Email")]
    pub email: String,
    #[serde(default, alias = "Key")]
    pub key: Option<String>,
    #[serde(default, alias = "PrivateKey")]
    pub private_key: Option<String>,
    #[serde(default, alias = "Organizations")]
    pub organizations: Vec<SyncOrganization>,
    #[serde(default, alias = "Kdf")]
    pub kdf: Option<u8>,
    #[serde(default, alias = "KdfIterations")]
    pub kdf_iterations: Option<u32>,
    #[serde(default, alias = "KdfMemory")]
    pub kdf_memory: Option<u32>,
    #[serde(default, alias = "KdfParallelism")]
    pub kdf_parallelism: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOrganization {
    #[serde(alias = "Id")]
    pub id: String,
    #[serde(default, alias = "Key")]
    pub key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCipher {
    #[serde(alias = "Id")]
    pub id: String,
    #[serde(rename = "type", alias = "Type")]
    pub cipher_type: u8,
    #[serde(default, alias = "Name")]
    pub name: Option<String>,
    #[serde(default, alias = "Key")]
    pub key: Option<String>,
    #[serde(default, alias = "OrganizationId")]
    pub organization_id: Option<String>,
    #[serde(default, alias = "DeletedDate")]
    pub deleted_date: Option<String>,
    #[serde(default, alias = "Login")]
    pub login: Option<SyncLogin>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncLogin {
    #[serde(default, alias = "Uris")]
    pub uris: Option<Vec<SyncUri>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncUri {
    #[serde(default, alias = "Uri")]
    pub uri: Option<String>,
}

/// Decrypt a `/api/sync` payload in memory and extract ONLY `(cipher_id, name, origin uris)`
/// for non-deleted Login (1) and Card (3) items.
pub fn decrypt_sync_payload(
    payload: &SyncPayload,
    fallback_key: Option<&str>,
    master_password: &str,
    kdf: KdfConfig,
) -> Result<Vec<VaultItemInput>, String> {
    let mut master_key = derive_master_key(master_password, &payload.profile.email, kdf)?;
    let stretched = stretch_master_key(&master_key);
    master_key.zeroize();

    let encrypted_user_key = payload
        .profile
        .key
        .as_deref()
        .or(fallback_key)
        .ok_or_else(|| "missing user symmetric key in sync profile".to_owned())?;
    let mut raw_user_key = decrypt_cipher_string(encrypted_user_key, &stretched)?;
    let user_key = SymmetricKey::from_bytes(&raw_user_key)?;
    raw_user_key.zeroize();

    let org_keys = decrypt_org_keys(&payload.profile, &user_key);

    let mut items = Vec::new();
    for cipher in &payload.ciphers {
        if cipher.deleted_date.is_some() {
            continue;
        }
        if cipher.cipher_type != 1 && cipher.cipher_type != 3 {
            continue;
        }
        let cipher_id = cipher.id.trim();
        if cipher_id.is_empty() {
            continue;
        }
        let Some(base_key) = (match cipher.organization_id.as_deref() {
            Some(org_id) => org_keys.get(org_id),
            None => Some(&user_key),
        }) else {
            continue;
        };

        let per_cipher_key = match cipher.key.as_deref() {
            Some(enc_k) => {
                let Ok(mut raw) = decrypt_cipher_string(enc_k, base_key) else {
                    continue;
                };
                let key = SymmetricKey::from_bytes(&raw).ok();
                raw.zeroize();
                match key {
                    Some(k) => Some(k),
                    None => continue,
                }
            }
            None => None,
        };
        let active_key = per_cipher_key.as_ref().unwrap_or(base_key);

        let Some(enc_name) = cipher.name.as_deref() else {
            continue;
        };
        let Ok(name_bytes) = decrypt_cipher_string(enc_name, active_key) else {
            continue;
        };
        let Ok(name_raw) = String::from_utf8(name_bytes) else {
            continue;
        };
        let name = name_raw.trim().to_owned();
        if name.is_empty() {
            continue;
        }

        let mut uris = Vec::new();
        if let Some(login) = &cipher.login
            && let Some(raw_uris) = &login.uris
        {
            for entry in raw_uris {
                let Some(enc_uri) = entry.uri.as_deref() else {
                    continue;
                };
                if let Ok(mut uri_bytes) = decrypt_cipher_string(enc_uri, active_key) {
                    if let Ok(uri_str) = std::str::from_utf8(&uri_bytes)
                        && let Some(origin) = origin_of(uri_str.trim())
                        && !uris.contains(&origin)
                    {
                        uris.push(origin);
                    }
                    uri_bytes.zeroize();
                }
            }
        }

        items.push(VaultItemInput {
            cipher_id: cipher_id.to_owned(),
            name,
            uris,
        });
    }

    Ok(items)
}

pub(crate) fn decrypt_org_keys(
    profile: &SyncProfile,
    user_key: &SymmetricKey,
) -> HashMap<String, SymmetricKey> {
    let mut map = HashMap::new();
    let Some(enc_priv) = profile.private_key.as_deref() else {
        return map;
    };
    if profile.organizations.is_empty() {
        return map;
    }
    let Ok(mut priv_der) = decrypt_cipher_string(enc_priv, user_key) else {
        return map;
    };
    let Ok(private_key) = PrivateKey::from_pkcs8_der(&priv_der) else {
        priv_der.zeroize();
        return map;
    };
    priv_der.zeroize();

    for org in &profile.organizations {
        let Some(enc_org_key) = org.key.as_deref() else {
            continue;
        };
        if let Ok(mut raw) = decrypt_rsa_cipher_string(enc_org_key, &private_key) {
            if let Ok(sym) = SymmetricKey::from_bytes(&raw) {
                map.insert(org.id.clone(), sym);
            }
            raw.zeroize();
        }
    }
    map
}

/// Vaultwarden HTTP API client.
#[derive(Clone)]
pub struct Client {
    config: Config,
    http: reqwest::Client,
}

impl Client {
    #[must_use]
    pub fn new(config: Config) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("reqwest client builds");
        Self { config, http }
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    async fn fetch_token(&self) -> Result<(String, TokenResponse), Error> {
        let (Some(api_url), Some(client_id), Some(client_secret)) = (
            self.config.api_url.as_deref(),
            self.config.client_id.as_deref(),
            self.config.client_secret.as_deref(),
        ) else {
            return Err(Error::VaultwardenNotConfigured);
        };

        let url = format!("{api_url}/identity/connect/token");
        let response = self
            .http
            .post(&url)
            .form(&[
                ("grant_type", "client_credentials"),
                ("scope", "api"),
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("device_identifier", "service-ledger"),
                ("device_name", "service-ledger"),
                ("device_type", "8"),
            ])
            .send()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "Vaultwarden token request failed");
                Error::VaultwardenError("Vaultwarden サーバーへ接続できませんでした".to_owned())
            })?;

        let status = response.status();
        if status.as_u16() == 400 || status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(Error::VaultwardenAuth(
                "Vaultwarden API キーの認証に失敗しました".to_owned(),
            ));
        }
        if !status.is_success() {
            tracing::error!(%status, "Vaultwarden token endpoint returned error");
            return Err(Error::VaultwardenError(format!(
                "Vaultwarden 認証サーバーがエラーを返しました (HTTP {status})"
            )));
        }

        let token: TokenResponse = response.json().await.map_err(|e| {
            tracing::error!(error = %e, "failed to parse Vaultwarden token response");
            Error::VaultwardenError("Vaultwarden の認証応答を解釈できませんでした".to_owned())
        })?;
        Ok((api_url.to_owned(), token))
    }

    /// Fetch `/api/sync` and decrypt only `(cipher_id, name, origin uris)` in memory.
    pub async fn sync(&self, mut master_password: String) -> Result<Vec<VaultItemInput>, Error> {
        let result = self.sync_inner(&master_password).await;
        master_password.zeroize();
        result
    }

    async fn sync_inner(&self, master_password: &str) -> Result<Vec<VaultItemInput>, Error> {
        let (api_url, token) = self.fetch_token().await?;
        let url = format!("{api_url}/api/sync");
        let response = self
            .http
            .get(&url)
            .bearer_auth(&token.access_token)
            .send()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "Vaultwarden sync request failed");
                Error::VaultwardenError(
                    "Vaultwarden から同期データを取得できませんでした".to_owned(),
                )
            })?;

        let status = response.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(Error::VaultwardenAuth(
                "Vaultwarden API トークンが拒否されました".to_owned(),
            ));
        }
        if !status.is_success() {
            tracing::error!(%status, "Vaultwarden sync endpoint returned error");
            return Err(Error::VaultwardenError(format!(
                "Vaultwarden の同期取得に失敗しました (HTTP {status})"
            )));
        }

        let payload: SyncPayload = response.json().await.map_err(|e| {
            tracing::error!(error = %e, "failed to parse Vaultwarden sync response");
            Error::VaultwardenError("Vaultwarden の同期データを解釈できませんでした".to_owned())
        })?;

        let kdf = KdfConfig::from_params(
            token.kdf.or(payload.profile.kdf),
            token.kdf_iterations.or(payload.profile.kdf_iterations),
            token.kdf_memory.or(payload.profile.kdf_memory),
            token.kdf_parallelism.or(payload.profile.kdf_parallelism),
        )
        .map_err(|e| {
            tracing::error!(error = %e, "unsupported Vaultwarden KDF config");
            Error::VaultwardenError("未対応の KDF 設定です".to_owned())
        })?;

        // Run CPU-intensive KDF on a blocking thread so the Tokio runtime stays responsive.
        let password_owned = master_password.to_owned();
        let fallback_key = token.key.clone();
        tokio::task::spawn_blocking(move || {
            let mut pw = password_owned;
            let res = decrypt_sync_payload(&payload, fallback_key.as_deref(), &pw, kdf);
            pw.zeroize();
            res
        })
        .await
        .map_err(|_| Error::VaultwardenError("復号処理が中断されました".to_owned()))?
        .map_err(|_| {
            Error::VaultwardenAuth(
                "マスターパスワードが正しくないか、Vault の復号に失敗しました".to_owned(),
            )
        })
    }

    /// Move ciphers to Vaultwarden trash via `PUT /api/ciphers/{id}/delete` (`SoftSingle`).
    /// 404 is treated as idempotent success. Any auth/network error aborts immediately.
    pub async fn soft_delete_ciphers(&self, cipher_ids: &[String]) -> Result<(), Error> {
        if cipher_ids.is_empty() {
            return Ok(());
        }
        let (api_url, token) = self.fetch_token().await?;
        for cipher_id in cipher_ids {
            let url = format!("{api_url}/api/ciphers/{cipher_id}/delete");
            let response = self
                .http
                .put(&url)
                .bearer_auth(&token.access_token)
                .send()
                .await
                .map_err(|e| {
                    tracing::error!(error = %e, cipher_id = %cipher_id, "Vaultwarden soft delete failed");
                    Error::VaultwardenError(
                        "Vaultwarden のゴミ箱移動で通信エラーが発生しました".to_owned(),
                    )
                })?;

            let status = response.status();
            if status.is_success() || status.as_u16() == 404 {
                continue;
            }
            if status.as_u16() == 401 || status.as_u16() == 403 {
                return Err(Error::VaultwardenAuth(
                    "Vaultwarden の認証に失敗したため削除を中止しました".to_owned(),
                ));
            }
            tracing::error!(%status, cipher_id = %cipher_id, "Vaultwarden soft delete returned error");
            return Err(Error::VaultwardenError(format!(
                "Vaultwarden のゴミ箱移動に失敗しました (HTTP {status})"
            )));
        }
        Ok(())
    }

    async fn fetch_raw_sync(
        &self,
    ) -> Result<(String, TokenResponse, RawSyncPayload, KdfConfig), Error> {
        let (api_url, token) = self.fetch_token().await?;
        let url = format!("{api_url}/api/sync");
        let response = self
            .http
            .get(&url)
            .bearer_auth(&token.access_token)
            .send()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "Vaultwarden sync request failed");
                Error::VaultwardenError(
                    "Vaultwarden から同期データを取得できませんでした".to_owned(),
                )
            })?;

        let status = response.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(Error::VaultwardenAuth(
                "Vaultwarden API トークンが拒否されました".to_owned(),
            ));
        }
        if !status.is_success() {
            tracing::error!(%status, "Vaultwarden sync endpoint returned error");
            return Err(Error::VaultwardenError(format!(
                "Vaultwarden の同期取得に失敗しました (HTTP {status})"
            )));
        }

        let payload: RawSyncPayload = response.json().await.map_err(|e| {
            tracing::error!(error = %e, "failed to parse Vaultwarden raw sync response");
            Error::VaultwardenError("Vaultwarden の同期データを解釈できませんでした".to_owned())
        })?;

        let kdf = KdfConfig::from_params(
            token.kdf.or(payload.profile.kdf),
            token.kdf_iterations.or(payload.profile.kdf_iterations),
            token.kdf_memory.or(payload.profile.kdf_memory),
            token.kdf_parallelism.or(payload.profile.kdf_parallelism),
        )
        .map_err(|e| {
            tracing::error!(error = %e, "unsupported Vaultwarden KDF config");
            Error::VaultwardenError("未対応の KDF 設定です".to_owned())
        })?;

        Ok((api_url, token, payload, kdf))
    }

    async fn prepare_push(
        &self,
        master_password: &str,
        targets: Vec<VaultPushTarget>,
        options: VaultPushOptions,
        prepare_encrypted_writes: bool,
    ) -> Result<(String, TokenResponse, PreparedPush), Error> {
        let (api_url, token, payload, kdf) = self.fetch_raw_sync().await?;
        let password_owned = master_password.to_owned();
        let fallback_key = token.key.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            let mut pw = password_owned;
            let res = plan_push(
                &payload,
                fallback_key.as_deref(),
                &pw,
                kdf,
                &targets,
                &options,
                prepare_encrypted_writes,
            );
            pw.zeroize();
            res
        })
        .await
        .map_err(|_| Error::VaultwardenError("復号処理が中断されました".to_owned()))?
        .map_err(|err| match err {
            PlanPushError::Auth(_) => Error::VaultwardenAuth(
                "マスターパスワードが正しくないか、Vault の復号に失敗しました".to_owned(),
            ),
            PlanPushError::Invalid(reason) => {
                tracing::error!(reason = %reason, "failed to prepare Vaultwarden push plan");
                Error::VaultwardenError(
                    "Vaultwarden の同期データから更新情報を構築できませんでした".to_owned(),
                )
            }
        })?;
        Ok((api_url, token, prepared))
    }

    /// Preview (dry-run) folder and Japanese service name updates without mutating Vaultwarden.
    pub async fn preview_push(
        &self,
        mut master_password: String,
        targets: Vec<VaultPushTarget>,
        options: VaultPushOptions,
    ) -> Result<VaultPushPreviewResponse, Error> {
        if !self.config.is_configured() {
            master_password.zeroize();
            return Err(Error::VaultwardenNotConfigured);
        }
        if targets.is_empty() {
            master_password.zeroize();
            return Ok(VaultPushPreviewResponse::empty());
        }
        let result = self
            .prepare_push(&master_password, targets, options, false)
            .await
            .map(|(_, _, prepared)| prepared.preview);
        master_password.zeroize();
        result
    }

    /// Apply folder and Japanese service name updates to Vaultwarden, returning the summary
    /// and the list of `(cipher_id, new_name)` pairs successfully renamed for local cache update.
    pub async fn apply_push(
        &self,
        mut master_password: String,
        targets: Vec<VaultPushTarget>,
        options: VaultPushOptions,
    ) -> Result<(VaultPushApplyResponse, Vec<(String, String)>), Error> {
        if !self.config.is_configured() {
            master_password.zeroize();
            return Err(Error::VaultwardenNotConfigured);
        }
        if targets.is_empty() {
            master_password.zeroize();
            return Ok((VaultPushApplyResponse::empty(), Vec::new()));
        }
        let result = self
            .apply_push_inner(&master_password, targets, options)
            .await;
        master_password.zeroize();
        result
    }

    async fn apply_push_inner(
        &self,
        master_password: &str,
        targets: Vec<VaultPushTarget>,
        options: VaultPushOptions,
    ) -> Result<(VaultPushApplyResponse, Vec<(String, String)>), Error> {
        let (api_url, token, prepared) = self
            .prepare_push(master_password, targets, options, true)
            .await?;

        let mut folder_name_to_id = prepared.folder_name_to_id;
        let mut folders_created = Vec::new();
        let mut failed_folders: HashMap<String, String> = HashMap::new();

        for (folder_name, encrypted_name) in prepared.folders_to_create_encrypted {
            match self
                .create_folder(&api_url, &token.access_token, &encrypted_name)
                .await
            {
                Ok(id) => {
                    folder_name_to_id.insert(folder_name.clone(), id);
                    folders_created.push(folder_name);
                }
                Err(message) => {
                    failed_folders.insert(folder_name, message);
                }
            }
        }

        let mut updated = 0;
        let mut folders_reused = BTreeSet::new();
        let mut failures = Vec::new();
        let mut renamed_items = Vec::new();

        for item in prepared.updates {
            let folder_update = if item.folder_changed {
                if let Some(fid) = folder_name_to_id.get(&item.target_folder_name) {
                    Some(Some(fid.as_str()))
                } else {
                    let error = failed_folders
                        .get(&item.target_folder_name)
                        .cloned()
                        .unwrap_or_else(|| "フォルダの作成に失敗しました".to_owned());
                    failures.push(VaultPushFailure {
                        service_id: item.service_id,
                        service_name: item.service_name,
                        cipher_id: item.cipher_id,
                        error,
                    });
                    continue;
                }
            } else {
                None
            };

            let Ok(body) = build_cipher_update_payload(
                &item.raw_cipher,
                folder_update,
                item.encrypted_name.as_deref(),
                &item.encrypted_for,
            ) else {
                failures.push(VaultPushFailure {
                    service_id: item.service_id,
                    service_name: item.service_name,
                    cipher_id: item.cipher_id,
                    error: "更新リクエストの構築に失敗しました".to_owned(),
                });
                continue;
            };

            match self
                .put_cipher(&api_url, &token.access_token, &item.cipher_id, &body)
                .await
            {
                Ok(()) => {
                    updated += 1;
                    if item.folder_changed && item.target_folder_existed {
                        folders_reused.insert(item.target_folder_name);
                    }
                    if item.name_changed {
                        renamed_items.push((item.cipher_id, item.service_name));
                    }
                }
                Err(error) => {
                    failures.push(VaultPushFailure {
                        service_id: item.service_id,
                        service_name: item.service_name,
                        cipher_id: item.cipher_id,
                        error,
                    });
                }
            }
        }

        let summary = VaultPushApplyResponse {
            updated,
            skipped: prepared.preview.unchanged,
            excluded: prepared.preview.excluded,
            missing_in_vault: prepared.preview.missing_in_vault,
            failed: failures.len(),
            folders_created,
            folders_reused: folders_reused.into_iter().collect(),
            failures,
        };
        Ok((summary, renamed_items))
    }

    async fn create_folder(
        &self,
        api_url: &str,
        access_token: &str,
        encrypted_name: &str,
    ) -> Result<String, String> {
        #[derive(Deserialize)]
        struct CreatedFolder {
            #[serde(alias = "Id")]
            id: String,
        }
        let url = format!("{api_url}/api/folders");
        let response = self
            .http
            .post(&url)
            .bearer_auth(access_token)
            .json(&json!({ "name": encrypted_name }))
            .send()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "Vaultwarden folder creation request failed");
                "フォルダ作成で Vaultwarden との通信に失敗しました".to_owned()
            })?;

        let status = response.status();
        if !status.is_success() {
            tracing::error!(%status, "Vaultwarden folder creation returned error");
            return Err(format!("フォルダの作成に失敗しました (HTTP {status})"));
        }
        let created: CreatedFolder = response.json().await.map_err(|e| {
            tracing::error!(error = %e, "failed to parse Vaultwarden created folder response");
            "フォルダ作成応答を解釈できませんでした".to_owned()
        })?;
        let id = created.id.trim();
        if id.is_empty() {
            return Err("フォルダ作成応答に ID が含まれていません".to_owned());
        }
        Ok(id.to_owned())
    }

    async fn put_cipher(
        &self,
        api_url: &str,
        access_token: &str,
        cipher_id: &str,
        body: &Value,
    ) -> Result<(), String> {
        let url = format!("{api_url}/api/ciphers/{cipher_id}");
        let response = self
            .http
            .put(&url)
            .bearer_auth(access_token)
            .json(body)
            .send()
            .await
            .map_err(|e| {
                tracing::error!(error = %e, cipher_id = %cipher_id, "Vaultwarden cipher update failed");
                "Vaultwarden との通信に失敗しました".to_owned()
            })?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        tracing::error!(%status, cipher_id = %cipher_id, "Vaultwarden cipher update returned error");
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(format!(
                "このアイテムを更新する権限がありません (HTTP {status})"
            ));
        }
        Err(format!("アイテムの更新に失敗しました (HTTP {status})"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs8::EncodePrivateKey;

    fn make_org_fixtures(
        user_key: &SymmetricKey,
        ciphers: &mut Vec<SyncCipher>,
    ) -> (Option<String>, Vec<SyncOrganization>) {
        let mut rng = rand::rng();
        let priv_key = PrivateKey::new(&mut rng, 2048).unwrap();
        let pub_key = priv_key.to_public_key();
        let der = priv_key.to_pkcs8_der().unwrap();
        let enc_priv = encrypt_type2(der.as_bytes(), &[0x08; 16], user_key);

        let org_key = SymmetricKey {
            enc: [0x33; 32],
            mac: Some([0x44; 32]),
        };
        let mut org_raw = Vec::with_capacity(64);
        org_raw.extend_from_slice(&org_key.enc);
        org_raw.extend_from_slice(&org_key.mac.unwrap());
        let enc_org = pub_key
            .encrypt(&mut rng, Oaep::<Sha1>::new(), &org_raw)
            .unwrap();
        let org_cipher_str = format!("4.{}", B64.encode(enc_org));

        ciphers.push(SyncCipher {
            id: "cipher-org-1".into(),
            cipher_type: 1,
            name: Some(encrypt_type2(b"Org Billing", &[0x09; 16], &org_key)),
            key: None,
            organization_id: Some("org-1".into()),
            deleted_date: None,
            login: Some(SyncLogin {
                uris: Some(vec![SyncUri {
                    uri: Some(encrypt_type2(
                        b"https://billing.example.org/invoices",
                        &[0x0a; 16],
                        &org_key,
                    )),
                }]),
            }),
        });

        (
            Some(enc_priv),
            vec![SyncOrganization {
                id: "org-1".into(),
                key: Some(org_cipher_str),
            }],
        )
    }

    fn make_sync_payload(
        email: &str,
        password: &str,
        kdf: KdfConfig,
        with_org: bool,
    ) -> SyncPayload {
        let master = derive_master_key(password, email, kdf).unwrap();
        let stretched = stretch_master_key(&master);
        let user_key = SymmetricKey {
            enc: [0x11; 32],
            mac: Some([0x22; 32]),
        };
        let mut user_key_raw = Vec::with_capacity(64);
        user_key_raw.extend_from_slice(&user_key.enc);
        user_key_raw.extend_from_slice(&user_key.mac.unwrap());
        let enc_user_key = encrypt_type2(&user_key_raw, &[0x01; 16], &stretched);

        let mut ciphers = vec![
            SyncCipher {
                id: "cipher-login-1".into(),
                cipher_type: 1,
                name: Some(encrypt_type2(b"Example Mobile", &[0x02; 16], &user_key)),
                key: None,
                organization_id: None,
                deleted_date: None,
                login: Some(SyncLogin {
                    uris: Some(vec![
                        SyncUri {
                            uri: Some(encrypt_type2(
                                b"https://www.example.com/login?token=secret",
                                &[0x03; 16],
                                &user_key,
                            )),
                        },
                        SyncUri {
                            uri: Some(encrypt_type2(
                                b"androidapp://com.example.mobile",
                                &[0x04; 16],
                                &user_key,
                            )),
                        },
                    ]),
                }),
            },
            SyncCipher {
                id: "cipher-deleted".into(),
                cipher_type: 1,
                name: Some(encrypt_type2(b"Deleted Service", &[0x05; 16], &user_key)),
                key: None,
                organization_id: None,
                deleted_date: Some("2026-12-01T00:00:00Z".into()),
                login: None,
            },
            SyncCipher {
                id: "cipher-note".into(),
                cipher_type: 2,
                name: Some(encrypt_type2(b"Secret Note", &[0x06; 16], &user_key)),
                key: None,
                organization_id: None,
                deleted_date: None,
                login: None,
            },
            SyncCipher {
                id: "cipher-card".into(),
                cipher_type: 3,
                name: Some(encrypt_type2(b"Example Card", &[0x07; 16], &user_key)),
                key: None,
                organization_id: None,
                deleted_date: None,
                login: None,
            },
        ];

        let (private_key_enc, organizations) = if with_org {
            make_org_fixtures(&user_key, &mut ciphers)
        } else {
            (None, vec![])
        };

        SyncPayload {
            profile: SyncProfile {
                id: Some("test-user-id".into()),
                email: email.into(),
                key: Some(enc_user_key),
                private_key: private_key_enc,
                organizations,
                kdf: None,
                kdf_iterations: None,
                kdf_memory: None,
                kdf_parallelism: None,
            },
            ciphers,
        }
    }

    #[test]
    fn decrypts_pbkdf2_and_filters_deleted_and_notes() {
        let kdf = KdfConfig::Pbkdf2Sha256 { iterations: 1000 };
        let payload = make_sync_payload("user@example.com", "correct-horse", kdf, false);
        let items = decrypt_sync_payload(&payload, None, "correct-horse", kdf).unwrap();
        assert_eq!(
            items,
            vec![
                VaultItemInput {
                    cipher_id: "cipher-login-1".into(),
                    name: "Example Mobile".into(),
                    uris: vec!["https://www.example.com".into()],
                },
                VaultItemInput {
                    cipher_id: "cipher-card".into(),
                    name: "Example Card".into(),
                    uris: vec![],
                },
            ]
        );
        assert!(decrypt_sync_payload(&payload, None, "wrong-password", kdf).is_err());
    }

    #[test]
    fn decrypts_argon2id_and_organization_ciphers() {
        let kdf = KdfConfig::Argon2id {
            iterations: 1,
            memory_mib: 16,
            parallelism: 1,
        };
        let payload = make_sync_payload("User@Example.com", "battery-staple", kdf, true);
        let items = decrypt_sync_payload(&payload, None, "battery-staple", kdf).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[2].cipher_id, "cipher-org-1");
        assert_eq!(items[2].name, "Org Billing");
        assert_eq!(items[2].uris, vec!["https://billing.example.org"]);
    }
}
