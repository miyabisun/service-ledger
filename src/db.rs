//! The ledger database: one `SQLite` file in WAL mode, so `VACUUM INTO` can copy it while the server runs.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Mutex, MutexGuard},
};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;

use crate::{
    Error,
    bitwarden::{self, Candidate},
    service::{
        AddressStatus, Category, CategoryGroup, ChangeMethod, Fields, Patch, Service,
        VaultItemSummary, VaultLink, VaultLinkFilter, VaultLinkSource, VaultLinkStatus,
        like_pattern, same_service,
    },
    vault_match::{MatchStrength, classify_match, is_non_service_vault_item},
    vaultwarden::{DEFAULT_PUBLIC_URL, VaultItemInput},
};

const SCHEMA_VERSION: i64 = 3;
const COLUMNS: &str = "id, name, website_url, address_change_url, change_method, \
    address_status, category, source, note, created_at, updated_at";
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";
pub const IMPORT_SOURCE: &str = "Bitwarden";

const CATEGORY_CHECK: &str = "category IN ('bank', 'securities', 'credit_card', 'payment', \
    'insurance', 'utility', 'government', 'shopping', 'dev', 'web', 'other')";
const ADD_CATEGORY_DDL: &str = "
    ALTER TABLE services ADD COLUMN category TEXT NOT NULL DEFAULT 'other'
        CHECK (category IN ('bank', 'securities', 'credit_card', 'payment', \
            'insurance', 'utility', 'government', 'shopping', 'dev', 'web', 'other'));
    CREATE INDEX services_category ON services (category);
";

const VAULT_TABLES_DDL: &str = "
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
";

#[derive(Default)]
pub struct Filter {
    pub query: Option<String>,
    pub address_status: Option<AddressStatus>,
    pub change_method: Option<ChangeMethod>,
    pub category: Option<Category>,
    pub category_group: Option<CategoryGroup>,
    pub vault_link: Option<VaultLinkFilter>,
}

#[derive(Default)]
pub struct VaultItemsFilter<'a> {
    pub query: Option<&'a str>,
    pub unlinked_only: bool,
    pub exclude_non_services: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VaultItemsList {
    pub items: Vec<VaultItemSummary>,
    pub total_count: usize,
    pub non_service_count: usize,
    pub excluded_non_service_count: usize,
}

#[derive(Serialize)]
pub struct SearchResult {
    pub services: Vec<Service>,
    /// Matches per address status for the same query, method and category, ignoring the status filter.
    pub counts: BTreeMap<&'static str, i64>,
    /// Matches per category for the same query, method and status, ignoring the category filter.
    pub category_counts: BTreeMap<&'static str, i64>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ImportResult {
    pub created: usize,
    pub duplicates: usize,
    pub skipped: usize,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct SyncSummary {
    pub items: usize,
    pub removed: usize,
    pub confirmed: usize,
    pub suggested: usize,
    pub synced_at: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VaultCacheStatus {
    pub item_count: usize,
    pub confirmed_link_count: usize,
    pub suggested_link_count: usize,
    pub unlinked_service_count: usize,
    pub unlinked_item_count: usize,
    pub last_synced_at: Option<String>,
}

/// One confirmed service-to-Vaultwarden cipher link targeted for folder/name push.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultPushTarget {
    pub service_id: i64,
    pub service_name: String,
    pub category: Category,
    pub cipher_id: String,
}

pub struct Store {
    // ponytail: one serialized connection; a pool only if measured contention warrants it.
    connection: Mutex<Connection>,
    public_url: String,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, Error> {
        Self::open_with_public_url(path, DEFAULT_PUBLIC_URL)
    }

    pub fn open_with_public_url(path: &Path, public_url: &str) -> Result<Self, Error> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        // Personal data: create the file private before SQLite opens it (WAL/SHM inherit the mode).
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path)?;

        let connection = Connection::open(path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.execute_batch("PRAGMA foreign_keys = ON;")?;
        let mode: String = connection.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            tracing::error!(%mode, "SQLite refused WAL mode");
            return Err(Error::Unavailable);
        }
        let version: i64 = connection.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => connection.execute_batch(&format!(
                "BEGIN;
                CREATE TABLE services (
                    id INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    website_url TEXT,
                    address_change_url TEXT,
                    change_method TEXT NOT NULL
                        CHECK (change_method IN ('bulk', 'member_page', 'phone_or_paper', 'unknown')),
                    address_status TEXT NOT NULL
                        CHECK (address_status IN ('old', 'changed', 'unknown')),
                    category TEXT NOT NULL DEFAULT 'other'
                        CHECK ({CATEGORY_CHECK}),
                    source TEXT NOT NULL,
                    note TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX services_address_status ON services (address_status);
                CREATE INDEX services_category ON services (category);
                {VAULT_TABLES_DDL}
                PRAGMA user_version = {SCHEMA_VERSION};
                COMMIT;"
            ))?,
            1 => connection.execute_batch(&format!(
                "BEGIN;
                {VAULT_TABLES_DDL}
                {ADD_CATEGORY_DDL}
                PRAGMA user_version = {SCHEMA_VERSION};
                COMMIT;"
            ))?,
            2 => connection.execute_batch(&format!(
                "BEGIN;
                {ADD_CATEGORY_DDL}
                PRAGMA user_version = {SCHEMA_VERSION};
                COMMIT;"
            ))?,
            SCHEMA_VERSION => {}
            other => {
                tracing::error!(version = other, "database schema is newer than this server");
                return Err(Error::Unavailable);
            }
        }
        Ok(Self {
            connection: Mutex::new(connection),
            public_url: public_url.trim_end_matches('/').to_owned(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // ponytail: substring LIKE is a full scan, well under a millisecond for thousands of
    // services; switch to an FTS5 trigram index if the ledger reaches ~100k rows.
    pub fn search(&self, filter: &Filter) -> Result<SearchResult, Error> {
        let pattern = filter
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(like_pattern);
        let method = filter.change_method.map(ChangeMethod::as_str);
        let vault_link = filter.vault_link.map(VaultLinkFilter::as_str);
        let status = filter.address_status.map(AddressStatus::as_str);
        let category = filter.category.map(Category::as_str);
        let category_group = filter.category_group.map(CategoryGroup::as_str);
        let matches = "(?1 IS NULL OR name LIKE ?1 ESCAPE '\\' OR website_url LIKE ?1 ESCAPE '\\' \
            OR address_change_url LIKE ?1 ESCAPE '\\' OR source LIKE ?1 ESCAPE '\\' \
            OR note LIKE ?1 ESCAPE '\\') \
            AND (?2 IS NULL OR change_method = ?2) \
            AND (?3 IS NULL \
                OR (?3 = 'confirmed' AND EXISTS (SELECT 1 FROM service_vault_links l WHERE l.service_id = services.id AND l.status = 'confirmed')) \
                OR (?3 = 'suggested' AND EXISTS (SELECT 1 FROM service_vault_links l WHERE l.service_id = services.id AND l.status = 'suggested')) \
                OR (?3 = 'unlinked' AND NOT EXISTS (SELECT 1 FROM service_vault_links l WHERE l.service_id = services.id AND l.status IN ('confirmed', 'suggested'))))";
        let group_clause = "AND (?6 IS NULL OR (?6 = 'essential' AND category IN \
            ('bank', 'securities', 'credit_card', 'payment', 'insurance', 'utility', 'government')))";
        let connection = self.lock();
        let mut services = connection
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM services WHERE {matches} \
                 AND (?4 IS NULL OR address_status = ?4) \
                 AND (?5 IS NULL OR category = ?5) \
                 {group_clause} \
                 ORDER BY name COLLATE NOCASE, id"
            ))?
            .query_map(
                params![
                    pattern,
                    method,
                    vault_link,
                    status,
                    category,
                    category_group
                ],
                service,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        attach_vault_links(&connection, &self.public_url, &mut services)?;
        let mut counts: BTreeMap<&'static str, i64> = [
            AddressStatus::Old,
            AddressStatus::Changed,
            AddressStatus::Unknown,
        ]
        .into_iter()
        .map(|s| (s.as_str(), 0))
        .collect();
        let mut statement = connection.prepare_cached(&format!(
            "SELECT address_status, count(*) FROM services WHERE {matches} \
             AND (?4 IS NULL OR category = ?4) \
             AND (?5 IS NULL OR (?5 = 'essential' AND category IN \
                 ('bank', 'securities', 'credit_card', 'payment', 'insurance', 'utility', 'government'))) \
             GROUP BY address_status"
        ))?;
        let mut rows = statement.query(params![
            pattern,
            method,
            vault_link,
            category,
            category_group
        ])?;
        while let Some(row) = rows.next()? {
            let status = AddressStatus::parse(&row.get::<_, String>(0)?).unwrap_or_default();
            counts.insert(status.as_str(), row.get(1)?);
        }
        let mut category_counts: BTreeMap<&'static str, i64> =
            Category::ALL.into_iter().map(|c| (c.as_str(), 0)).collect();
        let mut cat_statement = connection.prepare_cached(&format!(
            "SELECT category, count(*) FROM services WHERE {matches} \
             AND (?4 IS NULL OR address_status = ?4) GROUP BY category"
        ))?;
        let mut cat_rows = cat_statement.query(params![pattern, method, vault_link, status])?;
        while let Some(row) = cat_rows.next()? {
            let cat = Category::parse(&row.get::<_, String>(0)?).unwrap_or_default();
            category_counts.insert(cat.as_str(), row.get(1)?);
        }
        Ok(SearchResult {
            services,
            counts,
            category_counts,
        })
    }

    pub fn get(&self, id: i64) -> Result<Service, Error> {
        get_with_links(&self.lock(), &self.public_url, id)
    }

    pub fn create(&self, fields: &Fields) -> Result<Service, Error> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        if let Some(existing) = duplicate(&tx, fields, None)? {
            return Err(Error::Duplicate(existing));
        }
        let id = insert(&tx, fields)?;
        recompute_links_for_service(&tx, id, &fields.name, fields.website_url.as_deref())?;
        let created = get_with_links(&tx, &self.public_url, id)?;
        tx.commit()?;
        Ok(created)
    }

    pub fn update(&self, id: i64, patch: Patch) -> Result<Service, Error> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let current = get(&tx, id)?;
        let fields = patch.apply(&current.fields).map_err(Error::Invalid)?;
        if let Some(existing) = duplicate(&tx, &fields, Some(id))? {
            return Err(Error::Duplicate(existing));
        }
        tx.execute(
            &format!(
                "UPDATE services SET name = ?2, website_url = ?3, address_change_url = ?4, \
                 change_method = ?5, address_status = ?6, category = ?7, source = ?8, note = ?9, updated_at = {NOW} \
                 WHERE id = ?1"
            ),
            params![
                id,
                fields.name,
                fields.website_url,
                fields.address_change_url,
                fields.change_method.as_str(),
                fields.address_status.as_str(),
                fields.category.as_str(),
                fields.source,
                fields.note,
            ],
        )?;
        recompute_links_for_service(&tx, id, &fields.name, fields.website_url.as_deref())?;
        let updated = get_with_links(&tx, &self.public_url, id)?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn delete(&self, id: i64) -> Result<(), Error> {
        match self
            .lock()
            .execute("DELETE FROM services WHERE id = ?1", params![id])?
        {
            0 => Err(Error::NotFound),
            _ => Ok(()),
        }
    }

    /// Create every new service from a vault listing in one transaction, while also caching
    /// every entry that carries a `cipher_id` into `vault_items` and inferring links.
    pub fn import(&self, candidates: Vec<Candidate>) -> Result<ImportResult, Error> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let mut upserted_vault = false;
        for candidate in &candidates {
            if let Some(cipher_id) = candidate.cipher_id.as_deref() {
                upsert_vault_item(&tx, cipher_id, &candidate.name, &candidate.uris)?;
                upserted_vault = true;
            }
        }
        let existing = identities(&tx)?;
        let (create, duplicates) = bitwarden::plan(
            existing.iter().map(|(_, n, u)| (n.as_str(), u.as_deref())),
            candidates,
        );
        let mut result = ImportResult {
            created: 0,
            duplicates,
            skipped: 0,
        };
        for candidate in create {
            let fields = Fields {
                name: candidate.name,
                website_url: candidate.website_url,
                address_change_url: None,
                change_method: ChangeMethod::Unknown,
                address_status: AddressStatus::Unknown,
                category: Category::Other,
                source: IMPORT_SOURCE.into(),
                note: String::new(),
            }
            .validate();
            match fields {
                Ok(fields) => {
                    insert(&tx, &fields)?;
                    result.created += 1;
                }
                Err(_) => result.skipped += 1,
            }
        }
        if upserted_vault || result.created > 0 {
            recompute_all_links(&tx)?;
        }
        tx.commit()?;
        Ok(result)
    }

    /// Replace the cached `vault_items` set from a live Vaultwarden sync and re-infer links.
    pub fn sync_vault_items(&self, items: &[VaultItemInput]) -> Result<SyncSummary, Error> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;

        let incoming_ids: HashSet<&str> = items.iter().map(|i| i.cipher_id.as_str()).collect();
        let existing_ids: Vec<String> = tx
            .prepare_cached("SELECT cipher_id FROM vault_items")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;

        let mut removed = 0;
        for old_id in existing_ids {
            if !incoming_ids.contains(old_id.as_str()) {
                tx.execute(
                    "DELETE FROM vault_items WHERE cipher_id = ?1",
                    params![old_id],
                )?;
                removed += 1;
            }
        }

        for item in items {
            upsert_vault_item(&tx, &item.cipher_id, &item.name, &item.uris)?;
        }

        tx.execute(
            &format!(
                "INSERT INTO vault_sync_state (id, last_synced_at) VALUES (1, {NOW})
                 ON CONFLICT(id) DO UPDATE SET last_synced_at = {NOW}"
            ),
            [],
        )?;
        let synced_at: String = tx.query_row(
            "SELECT last_synced_at FROM vault_sync_state WHERE id = 1",
            [],
            |r| r.get(0),
        )?;

        recompute_all_links(&tx)?;

        let confirmed: i64 = tx.query_row(
            "SELECT count(*) FROM service_vault_links WHERE status = 'confirmed'",
            [],
            |r| r.get(0),
        )?;
        let suggested: i64 = tx.query_row(
            "SELECT count(*) FROM service_vault_links WHERE status = 'suggested'",
            [],
            |r| r.get(0),
        )?;

        tx.commit()?;
        Ok(SyncSummary {
            items: items.len(),
            removed,
            confirmed: usize::try_from(confirmed).unwrap_or(0),
            suggested: usize::try_from(suggested).unwrap_or(0),
            synced_at,
        })
    }

    pub fn vault_status(&self) -> Result<VaultCacheStatus, Error> {
        let connection = self.lock();
        let count: i64 =
            connection.query_row("SELECT count(*) FROM vault_items", [], |r| r.get(0))?;
        let confirmed_links: i64 = connection.query_row(
            "SELECT count(DISTINCT cipher_id) FROM service_vault_links WHERE status = 'confirmed'",
            [],
            |r| r.get(0),
        )?;
        let suggested_links: i64 = connection.query_row(
            "SELECT count(*) FROM service_vault_links WHERE status = 'suggested'",
            [],
            |r| r.get(0),
        )?;
        let unlinked_services: i64 = connection.query_row(
            "SELECT count(*) FROM services s
             WHERE NOT EXISTS (
                 SELECT 1 FROM service_vault_links l
                 WHERE l.service_id = s.id AND l.status IN ('confirmed', 'suggested')
             )",
            [],
            |r| r.get(0),
        )?;
        let unlinked_items: i64 = connection.query_row(
            "SELECT count(*) FROM vault_items v
             WHERE NOT EXISTS (
                 SELECT 1 FROM service_vault_links l
                 WHERE l.cipher_id = v.cipher_id AND l.status = 'confirmed'
             )",
            [],
            |r| r.get(0),
        )?;
        let last_synced_at: Option<String> = connection
            .query_row(
                "SELECT last_synced_at FROM vault_sync_state WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(VaultCacheStatus {
            item_count: usize::try_from(count).unwrap_or(0),
            confirmed_link_count: usize::try_from(confirmed_links).unwrap_or(0),
            suggested_link_count: usize::try_from(suggested_links).unwrap_or(0),
            unlinked_service_count: usize::try_from(unlinked_services).unwrap_or(0),
            unlinked_item_count: usize::try_from(unlinked_items).unwrap_or(0),
            last_synced_at,
        })
    }

    /// Return confirmed service-to-cipher links deduplicated by `cipher_id`
    /// (preferring manual links, then lower `service_id`) and sorted by service name.
    pub fn confirmed_push_targets(&self) -> Result<Vec<VaultPushTarget>, Error> {
        let connection = self.lock();
        let mut stmt = connection.prepare_cached(
            "SELECT l.cipher_id, s.id, s.name, s.category
             FROM service_vault_links l
             JOIN services s ON s.id = l.service_id
             WHERE l.status = 'confirmed'
             ORDER BY l.cipher_id, CASE l.source WHEN 'manual' THEN 0 ELSE 1 END, s.id",
        )?;
        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let cipher_id: String = row.get(0)?;
            if !seen.insert(cipher_id.clone()) {
                continue;
            }
            let service_id: i64 = row.get(1)?;
            let service_name: String = row.get(2)?;
            let category_str: String = row.get(3)?;
            let category = Category::parse(&category_str).unwrap_or_default();
            targets.push(VaultPushTarget {
                service_id,
                service_name,
                category,
                cipher_id,
            });
        }
        targets.sort_by(|a, b| {
            a.service_name
                .to_lowercase()
                .cmp(&b.service_name.to_lowercase())
                .then_with(|| a.service_id.cmp(&b.service_id))
                .then_with(|| a.cipher_id.cmp(&b.cipher_id))
        });
        Ok(targets)
    }

    /// Update cached display names in `vault_items` after successfully renaming ciphers in Vaultwarden.
    pub fn update_vault_item_names(&self, updates: &[(String, String)]) -> Result<(), Error> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        for (cipher_id, new_name) in updates {
            tx.execute(
                &format!(
                    "UPDATE vault_items SET name = ?2, updated_at = {NOW} WHERE cipher_id = ?1"
                ),
                params![cipher_id, new_name],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_vault_items(&self, query: Option<&str>) -> Result<Vec<VaultItemSummary>, Error> {
        Ok(self
            .list_vault_items_filtered(&VaultItemsFilter {
                query,
                unlinked_only: false,
                exclude_non_services: false,
            })?
            .items)
    }

    pub fn list_vault_items_filtered(
        &self,
        filter: &VaultItemsFilter<'_>,
    ) -> Result<VaultItemsList, Error> {
        let pattern = filter
            .query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(like_pattern);
        let unlinked_flag = i64::from(filter.unlinked_only);
        let connection = self.lock();
        let mut stmt = connection.prepare_cached(
            "SELECT cipher_id, name, uris_json FROM vault_items
             WHERE (?1 IS NULL OR name LIKE ?1 ESCAPE '\\' OR uris_json LIKE ?1 ESCAPE '\\')
               AND (?2 = 0 OR NOT EXISTS (
                   SELECT 1 FROM service_vault_links l
                   WHERE l.cipher_id = vault_items.cipher_id AND l.status = 'confirmed'
               ))
             ORDER BY name COLLATE NOCASE, cipher_id",
        )?;
        let rows = stmt
            .query_map(params![pattern, unlinked_flag], |row| {
                let cipher_id: String = row.get(0)?;
                let name: String = row.get(1)?;
                let uris_json: String = row.get(2)?;
                let uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
                let url = format!("{}/#/vault?itemId={cipher_id}", self.public_url);
                let is_non_service = is_non_service_vault_item(&name, &uris);
                Ok(VaultItemSummary {
                    cipher_id,
                    name,
                    uris,
                    url,
                    is_non_service,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let total_count = rows.len();
        let non_service_count = rows.iter().filter(|item| item.is_non_service).count();
        let (items, excluded_non_service_count) = if filter.exclude_non_services {
            let kept = rows
                .into_iter()
                .filter(|item| !item.is_non_service)
                .collect();
            (kept, non_service_count)
        } else {
            (rows, 0)
        };
        Ok(VaultItemsList {
            items,
            total_count,
            non_service_count,
            excluded_non_service_count,
        })
    }

    /// Confirm a suggested link or manually link a cached Vaultwarden item to a service.
    pub fn confirm_vault_link(&self, service_id: i64, cipher_id: &str) -> Result<Service, Error> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let _ = get(&tx, service_id)?;
        let item_exists: bool = tx
            .query_row(
                "SELECT 1 FROM vault_items WHERE cipher_id = ?1",
                params![cipher_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !item_exists {
            return Err(Error::NotFound);
        }
        tx.execute(
            &format!(
                "INSERT INTO service_vault_links (service_id, cipher_id, status, source, updated_at)
                 VALUES (?1, ?2, 'confirmed', 'manual', {NOW})
                 ON CONFLICT(service_id, cipher_id) DO UPDATE SET
                   status = 'confirmed', source = 'manual', updated_at = {NOW}"
            ),
            params![service_id, cipher_id],
        )?;
        let updated = get_with_links(&tx, &self.public_url, service_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Unlink or dismiss a Vaultwarden item from a service (recorded as manual rejection so
    /// subsequent syncs do not re-add it automatically).
    pub fn unlink_vault_link(&self, service_id: i64, cipher_id: &str) -> Result<Service, Error> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let _ = get(&tx, service_id)?;
        let item_exists: bool = tx
            .query_row(
                "SELECT 1 FROM vault_items WHERE cipher_id = ?1",
                params![cipher_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if item_exists {
            tx.execute(
                &format!(
                    "INSERT INTO service_vault_links (service_id, cipher_id, status, source, updated_at)
                     VALUES (?1, ?2, 'rejected', 'manual', {NOW})
                     ON CONFLICT(service_id, cipher_id) DO UPDATE SET
                       status = 'rejected', source = 'manual', updated_at = {NOW}"
                ),
                params![service_id, cipher_id],
            )?;
        }
        let updated = get_with_links(&tx, &self.public_url, service_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Return confirmed `cipher_id`s for a service (returns `NotFound` if service does not exist).
    pub fn confirmed_cipher_ids(&self, service_id: i64) -> Result<Vec<String>, Error> {
        let connection = self.lock();
        let _ = get(&connection, service_id)?;
        let ids = connection
            .prepare_cached(
                "SELECT cipher_id FROM service_vault_links
                 WHERE service_id = ?1 AND status = 'confirmed'
                 ORDER BY cipher_id",
            )?
            .query_map(params![service_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    /// Remove ciphers from local `vault_items` after Vaultwarden soft-deleted them.
    pub fn remove_vault_items(&self, cipher_ids: &[String]) -> Result<(), Error> {
        if cipher_ids.is_empty() {
            return Ok(());
        }
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        for cipher_id in cipher_ids {
            tx.execute(
                "DELETE FROM vault_items WHERE cipher_id = ?1",
                params![cipher_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn upsert_vault_item(
    connection: &Connection,
    cipher_id: &str,
    name: &str,
    uris: &[String],
) -> Result<(), Error> {
    let uris_json = serde_json::to_string(uris).unwrap_or_else(|_| "[]".to_owned());
    connection.execute(
        &format!(
            "INSERT INTO vault_items (cipher_id, name, uris_json, updated_at)
             VALUES (?1, ?2, ?3, {NOW})
             ON CONFLICT(cipher_id) DO UPDATE SET
               name = excluded.name,
               uris_json = excluded.uris_json,
               updated_at = {NOW}"
        ),
        params![cipher_id, name, uris_json],
    )?;
    Ok(())
}

struct CachedVaultItem {
    cipher_id: String,
    name: String,
    uris: Vec<String>,
}

fn load_vault_items(connection: &Connection) -> Result<Vec<CachedVaultItem>, Error> {
    let items = connection
        .prepare_cached("SELECT cipher_id, name, uris_json FROM vault_items")?
        .query_map([], |r| {
            let cipher_id: String = r.get(0)?;
            let name: String = r.get(1)?;
            let uris_json: String = r.get(2)?;
            let uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
            Ok(CachedVaultItem {
                cipher_id,
                name,
                uris,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

fn recompute_links_for_service_with_items(
    connection: &Connection,
    service_id: i64,
    service_name: &str,
    service_website_url: Option<&str>,
    vault_items: &[CachedVaultItem],
) -> Result<(), Error> {
    let manual_ciphers: HashSet<String> = connection
        .prepare_cached(
            "SELECT cipher_id FROM service_vault_links WHERE service_id = ?1 AND source = 'manual'",
        )?
        .query_map(params![service_id], |r| r.get(0))?
        .collect::<Result<HashSet<_>, _>>()?;

    connection.execute(
        "DELETE FROM service_vault_links WHERE service_id = ?1 AND source = 'auto'",
        params![service_id],
    )?;

    for item in vault_items {
        if manual_ciphers.contains(&item.cipher_id) {
            continue;
        }
        if let Some(strength) =
            classify_match(service_name, service_website_url, &item.name, &item.uris)
        {
            let status = match strength {
                MatchStrength::Confirmed => "confirmed",
                MatchStrength::Suggested => "suggested",
            };
            connection.execute(
                &format!(
                    "INSERT INTO service_vault_links (service_id, cipher_id, status, source, updated_at)
                     VALUES (?1, ?2, ?3, 'auto', {NOW})"
                ),
                params![service_id, item.cipher_id, status],
            )?;
        }
    }
    Ok(())
}

fn recompute_links_for_service(
    connection: &Connection,
    service_id: i64,
    service_name: &str,
    service_website_url: Option<&str>,
) -> Result<(), Error> {
    let vault_items = load_vault_items(connection)?;
    if vault_items.is_empty() {
        return Ok(());
    }
    recompute_links_for_service_with_items(
        connection,
        service_id,
        service_name,
        service_website_url,
        &vault_items,
    )
}

fn recompute_all_links(connection: &Connection) -> Result<(), Error> {
    let vault_items = load_vault_items(connection)?;
    let services = identities(connection)?;
    for (service_id, name, website_url) in services {
        recompute_links_for_service_with_items(
            connection,
            service_id,
            &name,
            website_url.as_deref(),
            &vault_items,
        )?;
    }
    Ok(())
}

fn attach_vault_links(
    connection: &Connection,
    public_url: &str,
    services: &mut [Service],
) -> Result<(), Error> {
    if services.is_empty() {
        return Ok(());
    }
    let mut by_service: HashMap<i64, Vec<VaultLink>> = HashMap::new();
    let mut stmt = connection.prepare_cached(
        "SELECT l.service_id, l.cipher_id, v.name, v.uris_json, l.status, l.source
         FROM service_vault_links l
         JOIN vault_items v ON v.cipher_id = l.cipher_id
         WHERE l.status IN ('confirmed', 'suggested')
         ORDER BY CASE l.status WHEN 'confirmed' THEN 0 ELSE 1 END, v.name COLLATE NOCASE, l.cipher_id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let service_id: i64 = row.get(0)?;
        let cipher_id: String = row.get(1)?;
        let name: String = row.get(2)?;
        let uris_json: String = row.get(3)?;
        let status_str: String = row.get(4)?;
        let source_str: String = row.get(5)?;
        let Some(status) = VaultLinkStatus::parse(&status_str) else {
            continue;
        };
        let Some(source) = VaultLinkSource::parse(&source_str) else {
            continue;
        };
        let uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
        let url = format!("{public_url}/#/vault?itemId={cipher_id}");
        by_service.entry(service_id).or_default().push(VaultLink {
            cipher_id,
            name,
            uris,
            status,
            source,
            url,
        });
    }
    for svc in services {
        if let Some(links) = by_service.remove(&svc.id) {
            svc.vault_links = links;
        }
    }
    Ok(())
}

fn service(row: &Row<'_>) -> rusqlite::Result<Service> {
    // CHECK constraints keep all enums to their known values.
    Ok(Service {
        id: row.get(0)?,
        fields: Fields {
            name: row.get(1)?,
            website_url: row.get(2)?,
            address_change_url: row.get(3)?,
            change_method: ChangeMethod::parse(&row.get::<_, String>(4)?).unwrap_or_default(),
            address_status: AddressStatus::parse(&row.get::<_, String>(5)?).unwrap_or_default(),
            category: Category::parse(&row.get::<_, String>(6)?).unwrap_or_default(),
            source: row.get(7)?,
            note: row.get(8)?,
        },
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        vault_links: Vec::new(),
    })
}

fn get(connection: &Connection, id: i64) -> Result<Service, Error> {
    connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM services WHERE id = ?1"),
            params![id],
            service,
        )
        .optional()?
        .ok_or(Error::NotFound)
}

fn get_with_links(connection: &Connection, public_url: &str, id: i64) -> Result<Service, Error> {
    let mut svc = get(connection, id)?;
    let mut slice = [svc];
    attach_vault_links(connection, public_url, &mut slice)?;
    svc = slice.into_iter().next().expect("single element");
    Ok(svc)
}

fn insert(connection: &Connection, fields: &Fields) -> Result<i64, Error> {
    connection.execute(
        &format!(
            "INSERT INTO services (name, website_url, address_change_url, change_method, \
             address_status, category, source, note, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, {NOW}, {NOW})"
        ),
        params![
            fields.name,
            fields.website_url,
            fields.address_change_url,
            fields.change_method.as_str(),
            fields.address_status.as_str(),
            fields.category.as_str(),
            fields.source,
            fields.note,
        ],
    )?;
    Ok(connection.last_insert_rowid())
}

type Identity = (i64, String, Option<String>);

fn identities(connection: &Connection) -> Result<Vec<Identity>, Error> {
    Ok(connection
        .prepare_cached("SELECT id, name, website_url FROM services ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?)
}

// ponytail: compares against every row; fine for a personal ledger of thousands.
fn duplicate(
    connection: &Connection,
    fields: &Fields,
    except: Option<i64>,
) -> Result<Option<i64>, Error> {
    Ok(identities(connection)?
        .into_iter()
        .filter(|(id, _, _)| Some(*id) != except)
        .find(|(_, name, url)| {
            same_service(
                &fields.name,
                fields.website_url.as_deref(),
                name,
                url.as_deref(),
            )
        })
        .map(|(id, _, _)| id))
}
