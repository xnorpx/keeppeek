use super::state_store::{
    Error, ExpiredEntry, Invalid, MAX_ENTRIES_PER_NAMESPACE, MAX_KEY_CHARS, MAX_NAMESPACE_CHARS,
    MAX_NAMESPACES, MAX_SCHEMA_CHARS, MAX_TOTAL_VALUE_BYTES, MAX_VALUE_BYTES, StoredEntry,
    authorize_read, authorize_write, check_expected, ttl_expiry_ms, validate_key,
    validate_namespace, validate_schema,
};
use prost::Message as _;
use prost_types::Duration;
use std::collections::HashMap;
use std::path::Path;

const SCHEMA_VERSION: i64 = 1;
// Authenticated owners are UUIDs or the local-administrator marker.
const MAX_RESTORED_OWNER_BYTES: usize = 256;

#[derive(Clone, Copy, Debug)]
struct NamespaceMeta {
    revision: u64,
    entries: u32,
    leases: u32,
}

enum StagedState {
    Unchanged,
    Single {
        namespace: String,
        meta: NamespaceMeta,
        stored_bytes: u64,
    },
    All {
        namespaces: HashMap<String, NamespaceMeta>,
        stored_bytes: u64,
    },
}

pub struct DurableStore {
    connection: turso::Connection,
    stored_bytes: u64,
    max_total_value_bytes: u64,
    namespaces: HashMap<String, NamespaceMeta>,
}

#[derive(Clone, Debug)]
pub struct NamespaceExport {
    pub namespace: String,
    pub revision: u64,
    pub entries: Vec<StoredEntry>,
}

impl DurableStore {
    pub fn open(path: &Path, now_ms: u64) -> anyhow::Result<Self> {
        Self::open_with_quota(path, now_ms, MAX_TOTAL_VALUE_BYTES)
    }

    #[cfg(test)]
    pub(super) fn open_with_max_total_value_bytes(
        path: &Path,
        now_ms: u64,
        max_total_value_bytes: u64,
    ) -> anyhow::Result<Self> {
        Self::open_with_quota(path, now_ms, max_total_value_bytes)
    }

    fn open_with_quota(
        path: &Path,
        now_ms: u64,
        max_total_value_bytes: u64,
    ) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let path = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("state-store path is not valid UTF-8"))?;
        let database = pollster::block_on(turso::Builder::new_local(path).build())?;
        let connection = database.connect()?;
        pollster::block_on(connection.execute_batch(
            "PRAGMA cache_size = -16384;
             PRAGMA temp_store = MEMORY;",
        ))?;
        #[cfg(test)]
        // ponytail: NORMAL keeps WAL frames durable across reopens without per-commit disk flushes.
        pollster::block_on(connection.execute_batch("PRAGMA synchronous = NORMAL;"))?;
        pollster::block_on(initialize_schema(&connection))?;
        pollster::block_on(validate_restored_store(&connection, max_total_value_bytes))?;
        pollster::block_on(purge_expired(&connection, now_ms))?;
        pollster::block_on(truncate_write_ahead_log(&connection))?;
        let stored_bytes = pollster::block_on(stored_value_bytes(&connection))?;
        let namespaces = pollster::block_on(load_namespace_meta(&connection))?;
        Ok(Self {
            connection,
            stored_bytes,
            max_total_value_bytes,
            namespaces,
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "put mirrors the wire, auth, and time-injection inputs one-to-one"
    )]
    pub fn put(
        &mut self,
        namespace: &str,
        key: &str,
        schema: &str,
        value: Option<prost_types::Struct>,
        expected_revision: Option<u64>,
        ttl: Option<Duration>,
        owner_id: &str,
        writer_admin: bool,
        now_ms: u64,
    ) -> Result<StoredEntry, Error> {
        let layout = validate_namespace(namespace)?;
        validate_key(key)?;
        validate_schema(schema)?;
        let value = value.ok_or(Error::Invalid(Invalid::ValueMissing))?;
        if value.encoded_len() > MAX_VALUE_BYTES {
            return Err(Error::Invalid(Invalid::ValueTooLarge));
        }
        let expires_ms = ttl
            .as_ref()
            .map(|ttl| ttl_expiry_ms(ttl, now_ms))
            .transpose()?;
        authorize_write(&layout, owner_id, writer_admin)?;
        super::state_store_schema::validate_value(schema, &value)?;
        let encoded = value.encode_to_vec();
        if encoded.len() > MAX_VALUE_BYTES {
            return Err(Error::Invalid(Invalid::ValueTooLarge));
        }
        let value_bytes =
            u64::try_from(encoded.len()).map_err(|_| Error::Invalid(Invalid::ValueTooLarge))?;
        pollster::block_on(self.put_transaction(
            namespace,
            key,
            schema,
            &value,
            &encoded,
            value_bytes,
            expected_revision,
            expires_ms,
            owner_id,
            now_ms,
        ))
        .map_err(storage_error)
    }

    pub fn get(
        &mut self,
        namespace: &str,
        key: &str,
        owner_id: &str,
        reader_admin: bool,
        now_ms: u64,
    ) -> Result<StoredEntry, Error> {
        let layout = validate_namespace(namespace)?;
        authorize_read(&layout, owner_id, reader_admin)?;
        validate_key(key)?;
        pollster::block_on(self.get_transaction(namespace, key, now_ms)).map_err(storage_error)
    }

    pub fn delete(
        &mut self,
        namespace: &str,
        key: &str,
        expected_revision: Option<u64>,
        owner_id: &str,
        writer_admin: bool,
        now_ms: u64,
    ) -> Result<u64, Error> {
        let layout = validate_namespace(namespace)?;
        validate_key(key)?;
        authorize_write(&layout, owner_id, writer_admin)?;
        pollster::block_on(self.delete_transaction(namespace, key, expected_revision, now_ms))
            .map_err(storage_error)
    }

    pub const fn stored_bytes(&self) -> u64 {
        self.stored_bytes
    }

    pub fn export(&self, now_ms: u64) -> Result<Vec<NamespaceExport>, Error> {
        pollster::block_on(self.export_all(now_ms)).map_err(storage_error)
    }

    pub(super) fn expire_due(&mut self, now_ms: u64) -> Result<Vec<ExpiredEntry>, Error> {
        pollster::block_on(self.expire_due_transaction(now_ms)).map_err(storage_error)
    }

    pub(super) fn expire_keys(
        &mut self,
        namespace: &str,
        keys: &[String],
        now_ms: u64,
    ) -> Result<Vec<ExpiredEntry>, Error> {
        pollster::block_on(self.expire_keys_transaction(namespace, keys, now_ms))
            .map_err(storage_error)
    }

    async fn export_all(&self, now_ms: u64) -> Result<Vec<NamespaceExport>, TransactionError> {
        let mut namespaces = Vec::new();
        let mut namespace_rows = self
            .connection
            .query(
                "SELECT namespace, revision FROM namespaces ORDER BY namespace",
                (),
            )
            .await?;
        while let Some(row) = namespace_rows.next().await? {
            namespaces.push((row.get::<String>(0)?, to_u64(row.get::<i64>(1)?)?));
        }
        let mut exports = Vec::new();
        for (namespace, revision) in namespaces {
            let mut keys = Vec::new();
            let mut key_rows = self
                .connection
                .query(
                    "SELECT key FROM entries WHERE namespace = ?1 ORDER BY key",
                    turso::params![namespace.as_str()],
                )
                .await?;
            while let Some(row) = key_rows.next().await? {
                keys.push(row.get::<String>(0)?);
            }
            let mut entries = Vec::new();
            for key in keys {
                let Some(entry) = self.read_entry(&namespace, &key).await? else {
                    continue;
                };
                if entry
                    .expires_ms
                    .is_some_and(|expires_ms| expires_ms <= now_ms)
                {
                    continue;
                }
                entries.push(entry);
            }
            exports.push(NamespaceExport {
                namespace,
                revision,
                entries,
            });
        }
        Ok(exports)
    }

    async fn expire_due_transaction(
        &mut self,
        now_ms: u64,
    ) -> Result<Vec<ExpiredEntry>, TransactionError> {
        exec_cached(&self.connection, "BEGIN IMMEDIATE", ()).await?;
        let mut staged_namespaces = self.namespaces.clone();
        let result = async {
            let mut due = Vec::new();
            for (namespace, meta) in &staged_namespaces {
                if meta.leases == 0 {
                    continue;
                }
                for key in self.expired_keys(namespace, now_ms).await? {
                    due.push((namespace.clone(), key));
                }
            }
            due.sort_unstable();
            let mut expired = Vec::new();
            let mut freed_bytes = 0u64;
            for (namespace, key) in due {
                let meta = staged_namespaces
                    .get_mut(&namespace)
                    .expect("namespace must exist for expired key");
                let Some((entry, freed)) = self.expire_one(&namespace, &key, now_ms, meta).await?
                else {
                    continue;
                };
                freed_bytes = freed_bytes.saturating_add(freed);
                expired.push(entry);
            }
            Ok((
                expired,
                StagedState::All {
                    namespaces: staged_namespaces,
                    stored_bytes: self.stored_bytes.saturating_sub(freed_bytes),
                },
            ))
        }
        .await;
        self.finish_transaction(result).await
    }

    async fn expire_keys_transaction(
        &mut self,
        namespace: &str,
        keys: &[String],
        now_ms: u64,
    ) -> Result<Vec<ExpiredEntry>, TransactionError> {
        exec_cached(&self.connection, "BEGIN IMMEDIATE", ()).await?;
        let current_meta = self.namespaces.get(namespace).copied();
        let result = async {
            let Some(mut meta) = current_meta else {
                return Ok((Vec::new(), StagedState::Unchanged));
            };
            let mut sorted: Vec<&str> = keys.iter().map(String::as_str).collect();
            sorted.sort_unstable();
            let mut expired = Vec::new();
            let mut freed_bytes = 0u64;
            for key in sorted {
                let Some((entry, freed)) =
                    self.expire_one(namespace, key, now_ms, &mut meta).await?
                else {
                    continue;
                };
                freed_bytes = freed_bytes.saturating_add(freed);
                expired.push(entry);
            }
            Ok((
                expired,
                StagedState::Single {
                    namespace: namespace.to_owned(),
                    meta,
                    stored_bytes: self.stored_bytes.saturating_sub(freed_bytes),
                },
            ))
        }
        .await;
        self.finish_transaction(result).await
    }

    async fn expire_one(
        &self,
        namespace: &str,
        key: &str,
        now_ms: u64,
        meta: &mut NamespaceMeta,
    ) -> Result<Option<(ExpiredEntry, u64)>, TransactionError> {
        let Some(entry) = self.read_entry(namespace, key).await? else {
            return Ok(None);
        };
        let freed_bytes = encoded_bytes(&entry.value)?;
        exec_cached(
            &self.connection,
            "DELETE FROM entries WHERE namespace = ?1 AND key = ?2",
            turso::params![namespace, key],
        )
        .await?;
        meta.entries = meta.entries.checked_sub(1).expect("entry count underflow");
        if entry.expires_ms.is_some() {
            meta.leases = meta.leases.checked_sub(1).expect("lease count underflow");
        }
        debug_assert!(meta.leases <= meta.entries);
        let revision = self.advance_namespace_revision(namespace, meta, 1).await?;
        Ok(Some((
            ExpiredEntry {
                namespace: namespace.to_owned(),
                key: key.to_owned(),
                revision,
                schema: entry.schema,
                value: entry.value,
                owner_id: entry.owner_id,
                expires_ms: entry.expires_ms.unwrap_or(now_ms),
            },
            freed_bytes,
        )))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "transaction inputs mirror the validated put request one-to-one"
    )]
    async fn put_transaction(
        &mut self,
        namespace: &str,
        key: &str,
        schema: &str,
        value: &prost_types::Struct,
        encoded_value: &[u8],
        value_bytes: u64,
        expected_revision: Option<u64>,
        expires_ms: Option<u64>,
        owner_id: &str,
        now_ms: u64,
    ) -> Result<StoredEntry, TransactionError> {
        exec_cached(&self.connection, "BEGIN IMMEDIATE", ()).await?;
        let max_total_value_bytes = self.max_total_value_bytes;
        let namespace_count = self.namespaces.len();
        let mut meta = self.namespaces.get(namespace).copied();
        let result = async {
            let (live, mut freed_bytes) = self
                .live_entry_meta(namespace, key, now_ms, &mut meta)
                .await?;
            check_expected(expected_revision, live.map(|(revision, _, _)| revision))?;
            let old_bytes = live.map_or(0, |(_, bytes, _)| bytes);
            let reclaimed = self
                .prepare_namespace_for_put(namespace, live, namespace_count, now_ms, &mut meta)
                .await?;
            freed_bytes = freed_bytes.saturating_add(reclaimed);
            let active_meta = meta.as_mut().expect("put prepares namespace metadata");
            let total_bytes = self
                .stored_bytes
                .saturating_add(value_bytes)
                .saturating_sub(old_bytes)
                .saturating_sub(freed_bytes);
            if total_bytes > max_total_value_bytes {
                return Err(Error::Invalid(Invalid::StoreFull).into());
            }
            #[cfg(test)]
            if super::state_store::commit_fault::take(
                super::state_store::commit_fault::Path::Durable,
                namespace,
                key,
            ) {
                return Err(TransactionError::Storage(
                    "injected commit failure".to_owned(),
                ));
            }
            let revision = self
                .insert_entry(
                    namespace,
                    key,
                    schema,
                    encoded_value,
                    expires_ms,
                    owner_id,
                    now_ms,
                    active_meta,
                )
                .await?;
            Ok((
                StoredEntry {
                    namespace: namespace.to_owned(),
                    key: key.to_owned(),
                    schema: schema.to_owned(),
                    value: value.clone(),
                    revision,
                    updated_ms: now_ms,
                    expires_ms,
                    owner_id: owner_id.to_owned(),
                },
                StagedState::Single {
                    namespace: namespace.to_owned(),
                    meta: *active_meta,
                    stored_bytes: total_bytes,
                },
            ))
        }
        .await;
        self.finish_transaction(result).await
    }

    async fn prepare_namespace_for_put(
        &self,
        namespace: &str,
        live: Option<(u64, u64, bool)>,
        namespace_count: usize,
        now_ms: u64,
        meta: &mut Option<NamespaceMeta>,
    ) -> Result<u64, TransactionError> {
        match meta {
            Some(existing) => {
                if let Some((_, _, had_lease)) = live {
                    existing.entries = existing
                        .entries
                        .checked_sub(1)
                        .expect("entry count underflow");
                    if had_lease {
                        existing.leases = existing
                            .leases
                            .checked_sub(1)
                            .expect("lease count underflow");
                    }
                    Ok(0)
                } else {
                    let reclaimed = self.reclaim_namespace(namespace, now_ms, existing).await?;
                    if existing.entries as usize >= MAX_ENTRIES_PER_NAMESPACE {
                        return Err(Error::Invalid(Invalid::NamespaceFull).into());
                    }
                    Ok(reclaimed)
                }
            }
            None => {
                if namespace_count >= MAX_NAMESPACES {
                    return Err(Error::Invalid(Invalid::StoreFull).into());
                }
                exec_cached(
                    &self.connection,
                    "INSERT INTO namespaces(namespace, revision) VALUES(?1, 0)",
                    turso::params![namespace],
                )
                .await?;
                *meta = Some(NamespaceMeta {
                    revision: 0,
                    entries: 0,
                    leases: 0,
                });
                Ok(0)
            }
        }
    }

    async fn get_transaction(
        &mut self,
        namespace: &str,
        key: &str,
        now_ms: u64,
    ) -> Result<StoredEntry, TransactionError> {
        exec_cached(&self.connection, "BEGIN IMMEDIATE", ()).await?;
        let mut meta = self.namespaces.get(namespace).copied();
        let result = async {
            let (live, _) = self
                .live_entry_meta(namespace, key, now_ms, &mut meta)
                .await?;
            if live.is_none() {
                return Err(Error::NotFound.into());
            }
            let entry = self
                .read_entry(namespace, key)
                .await?
                .ok_or(Error::NotFound)
                .map_err(TransactionError::from)?;
            Ok((entry, StagedState::Unchanged))
        }
        .await;
        self.finish_transaction(result).await
    }

    async fn delete_transaction(
        &mut self,
        namespace: &str,
        key: &str,
        expected_revision: Option<u64>,
        now_ms: u64,
    ) -> Result<u64, TransactionError> {
        exec_cached(&self.connection, "BEGIN IMMEDIATE", ()).await?;
        let mut meta = self.namespaces.get(namespace).copied();
        let result = async {
            let (live, freed_bytes) = self
                .live_entry_meta(namespace, key, now_ms, &mut meta)
                .await?;
            let current = live.map(|(revision, _, _)| revision);
            check_expected(expected_revision, current)?;
            let (_, removed_bytes, had_lease) = live.ok_or(Error::NotFound)?;
            #[cfg(test)]
            if super::state_store::commit_fault::take(
                super::state_store::commit_fault::Path::Durable,
                namespace,
                key,
            ) {
                return Err(TransactionError::Storage(
                    "injected commit failure".to_owned(),
                ));
            }
            exec_cached(
                &self.connection,
                "DELETE FROM entries WHERE namespace = ?1 AND key = ?2",
                turso::params![namespace, key],
            )
            .await?;
            let active_meta = meta.as_mut().expect("namespace must exist for live entry");
            active_meta.entries = active_meta
                .entries
                .checked_sub(1)
                .expect("entry count underflow");
            if had_lease {
                active_meta.leases = active_meta
                    .leases
                    .checked_sub(1)
                    .expect("lease count underflow");
            }
            debug_assert!(active_meta.leases <= active_meta.entries);
            let revision = self
                .advance_namespace_revision(namespace, active_meta, 1)
                .await?;
            let total_bytes = self
                .stored_bytes
                .saturating_sub(freed_bytes)
                .saturating_sub(removed_bytes);
            Ok((
                revision,
                StagedState::Single {
                    namespace: namespace.to_owned(),
                    meta: *active_meta,
                    stored_bytes: total_bytes,
                },
            ))
        }
        .await;
        self.finish_transaction(result).await
    }

    async fn finish_transaction<T>(
        &mut self,
        result: Result<(T, StagedState), TransactionError>,
    ) -> Result<T, TransactionError> {
        match result {
            Ok((value, staged)) => {
                if let Err(error) = exec_cached(&self.connection, "COMMIT", ()).await {
                    let _ = exec_cached(&self.connection, "ROLLBACK", ()).await;
                    return Err(TransactionError::Storage(error.to_string()));
                }
                match staged {
                    StagedState::Unchanged => {}
                    StagedState::Single {
                        namespace,
                        meta,
                        stored_bytes,
                    } => {
                        self.stored_bytes = stored_bytes;
                        self.namespaces.insert(namespace, meta);
                    }
                    StagedState::All {
                        namespaces,
                        stored_bytes,
                    } => {
                        self.stored_bytes = stored_bytes;
                        self.namespaces = namespaces;
                    }
                }
                Ok(value)
            }
            Err(error) => {
                let _ = exec_cached(&self.connection, "ROLLBACK", ()).await;
                Err(error)
            }
        }
    }

    async fn live_entry_meta(
        &self,
        namespace: &str,
        key: &str,
        now_ms: u64,
        meta: &mut Option<NamespaceMeta>,
    ) -> Result<(Option<(u64, u64, bool)>, u64), TransactionError> {
        let Some(active_meta) = meta.as_mut() else {
            return Ok((None, 0));
        };
        let mut rows = query_cached(
            &self.connection,
            "SELECT revision, LENGTH(value), expires_ms FROM entries WHERE namespace = ?1 AND key = ?2",
            turso::params![namespace, key],
        )
        .await?;
        let Some(row) = rows.next().await? else {
            return Ok((None, 0));
        };
        let revision = to_u64(row.get::<i64>(0)?)?;
        let bytes = to_u64(row.get::<i64>(1)?)?;
        let expires_ms = row.get::<Option<i64>>(2)?.map(to_u64).transpose()?;
        drop(rows);
        if expires_ms.is_some_and(|due_ms| due_ms <= now_ms) {
            exec_cached(
                &self.connection,
                "DELETE FROM entries WHERE namespace = ?1 AND key = ?2",
                turso::params![namespace, key],
            )
            .await?;
            active_meta.entries = active_meta
                .entries
                .checked_sub(1)
                .expect("entry count underflow");
            active_meta.leases = active_meta
                .leases
                .checked_sub(1)
                .expect("lease count underflow");
            debug_assert!(active_meta.leases <= active_meta.entries);
            self.advance_namespace_revision(namespace, active_meta, 1)
                .await?;
            return Ok((None, bytes));
        }
        Ok((Some((revision, bytes, expires_ms.is_some())), 0))
    }

    async fn reclaim_namespace(
        &self,
        namespace: &str,
        now_ms: u64,
        meta: &mut NamespaceMeta,
    ) -> Result<u64, TransactionError> {
        if meta.leases == 0 {
            return Ok(0);
        }
        let cutoff = to_i64(now_ms)?;
        let mut rows = query_cached(
            &self.connection,
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(value)), 0) FROM entries
             WHERE namespace = ?1 AND expires_ms IS NOT NULL AND expires_ms <= ?2",
            turso::params![namespace, cutoff],
        )
        .await?;
        let row = rows
            .next()
            .await?
            .expect("aggregate query always returns one row");
        let expired_count = to_u64(row.get::<i64>(0)?)?;
        let freed_bytes = to_u64(row.get::<i64>(1)?)?;
        drop(rows);
        if expired_count > 0 {
            exec_cached(
                &self.connection,
                "DELETE FROM entries
                 WHERE namespace = ?1 AND expires_ms IS NOT NULL AND expires_ms <= ?2",
                turso::params![namespace, cutoff],
            )
            .await?;
            let removed = u32::try_from(expired_count).expect("expired count fits u32");
            meta.entries = meta
                .entries
                .checked_sub(removed)
                .expect("entry count underflow");
            meta.leases = meta
                .leases
                .checked_sub(removed)
                .expect("lease count underflow");
            debug_assert!(meta.leases <= meta.entries);
            self.advance_namespace_revision(namespace, meta, expired_count)
                .await?;
        }
        Ok(freed_bytes)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "insert inputs mirror the validated put request one-to-one"
    )]
    async fn insert_entry(
        &self,
        namespace: &str,
        key: &str,
        schema: &str,
        encoded_value: &[u8],
        expires_ms: Option<u64>,
        owner_id: &str,
        now_ms: u64,
        meta: &mut NamespaceMeta,
    ) -> Result<u64, TransactionError> {
        let revision = self.advance_namespace_revision(namespace, meta, 1).await?;
        exec_cached(
            &self.connection,
            "INSERT OR REPLACE INTO entries(namespace, key, schema, value, revision, updated_ms, expires_ms, owner_id)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            turso::params![
                namespace,
                key,
                schema,
                encoded_value,
                to_i64(revision)?,
                to_i64(now_ms)?,
                expires_ms.map(to_i64).transpose()?,
                owner_id
            ],
        )
        .await?;
        meta.entries = meta.entries.checked_add(1).expect("entry count overflow");
        if expires_ms.is_some() {
            meta.leases = meta.leases.checked_add(1).expect("lease count overflow");
        }
        debug_assert!(meta.leases <= meta.entries);
        Ok(revision)
    }

    async fn advance_namespace_revision(
        &self,
        namespace: &str,
        meta: &mut NamespaceMeta,
        delta: u64,
    ) -> Result<u64, TransactionError> {
        let revision = meta
            .revision
            .checked_add(delta)
            .expect("namespace revision overflow");
        exec_cached(
            &self.connection,
            "UPDATE namespaces SET revision = ?1 WHERE namespace = ?2",
            turso::params![to_i64(revision)?, namespace],
        )
        .await?;
        meta.revision = revision;
        Ok(revision)
    }

    async fn expired_keys(
        &self,
        namespace: &str,
        now_ms: u64,
    ) -> Result<Vec<String>, TransactionError> {
        let mut rows = query_cached(
            &self.connection,
            "SELECT key FROM entries WHERE namespace = ?1 AND expires_ms IS NOT NULL AND expires_ms <= ?2",
            turso::params![namespace, to_i64(now_ms)?],
        )
        .await?;
        let mut keys = Vec::new();
        while let Some(row) = rows.next().await? {
            keys.push(row.get::<String>(0)?);
        }
        Ok(keys)
    }

    async fn read_entry(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<Option<StoredEntry>, TransactionError> {
        let mut rows = query_cached(
            &self.connection,
            "SELECT schema, value, revision, updated_ms, expires_ms, owner_id
             FROM entries WHERE namespace = ?1 AND key = ?2",
            turso::params![namespace, key],
        )
        .await?;
        if let Some(row) = rows.next().await? {
            let bytes = row.get::<Vec<u8>>(1)?;
            let value = prost_types::Struct::decode(bytes.as_slice()).map_err(|error| {
                TransactionError::Storage(format!("stored state value is corrupt: {error}"))
            })?;
            Ok(Some(StoredEntry {
                namespace: namespace.to_owned(),
                key: key.to_owned(),
                schema: row.get::<String>(0)?,
                value,
                revision: to_u64(row.get::<i64>(2)?)?,
                updated_ms: to_u64(row.get::<i64>(3)?)?,
                expires_ms: row.get::<Option<i64>>(4)?.map(to_u64).transpose()?,
                owner_id: row.get::<String>(5)?,
            }))
        } else {
            Ok(None)
        }
    }
}

enum TransactionError {
    Domain(Error),
    Storage(String),
}

impl From<Error> for TransactionError {
    fn from(error: Error) -> Self {
        Self::Domain(error)
    }
}

impl From<turso::Error> for TransactionError {
    fn from(error: turso::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

fn storage_error(error: TransactionError) -> Error {
    match error {
        TransactionError::Domain(error) => error,
        TransactionError::Storage(message) => Error::Storage(message),
    }
}

fn to_i64(value: u64) -> Result<i64, TransactionError> {
    i64::try_from(value).map_err(|_| {
        TransactionError::Storage(format!("state-store integer {value} overflows i64"))
    })
}

fn to_u64(value: i64) -> Result<u64, TransactionError> {
    u64::try_from(value)
        .map_err(|_| TransactionError::Storage(format!("state-store integer {value} is negative")))
}

async fn exec_cached(
    connection: &turso::Connection,
    sql: &'static str,
    params: impl turso::IntoParams,
) -> turso::Result<u64> {
    connection.prepare_cached(sql).await?.execute(params).await
}

async fn query_cached(
    connection: &turso::Connection,
    sql: &'static str,
    params: impl turso::IntoParams,
) -> turso::Result<turso::Rows> {
    connection.prepare_cached(sql).await?.query(params).await
}

fn encoded_bytes(value: &prost_types::Struct) -> Result<u64, Error> {
    u64::try_from(value.encoded_len()).map_err(|_| Error::Invalid(Invalid::ValueTooLarge))
}

async fn initialize_schema(connection: &turso::Connection) -> anyhow::Result<()> {
    let version = schema_version(connection).await?;
    if version > SCHEMA_VERSION {
        anyhow::bail!("unsupported state-store schema version {version}");
    }
    if version == 0 {
        connection.execute_batch("BEGIN IMMEDIATE").await?;
        let created = connection
            .execute_batch(
                "CREATE TABLE namespaces(
                    namespace TEXT PRIMARY KEY,
                    revision INTEGER NOT NULL
                );
                CREATE TABLE entries(
                    namespace TEXT NOT NULL,
                    key TEXT NOT NULL,
                    schema TEXT NOT NULL,
                    value BLOB NOT NULL,
                    revision INTEGER NOT NULL,
                    updated_ms INTEGER NOT NULL,
                    expires_ms INTEGER,
                    owner_id TEXT NOT NULL,
                    PRIMARY KEY(namespace, key)
                );
                CREATE INDEX entries_namespace_expires_ms
                    ON entries(namespace, expires_ms)
                    WHERE expires_ms IS NOT NULL;
                PRAGMA user_version = 1;",
            )
            .await;
        if let Err(error) = created {
            let _ = connection.execute_batch("ROLLBACK").await;
            return Err(error.into());
        }
        if let Err(error) = connection.execute_batch("COMMIT").await {
            let _ = connection.execute_batch("ROLLBACK").await;
            return Err(error.into());
        }
        return Ok(());
    }
    let mut rows = connection
        .query("SELECT 1 FROM namespaces LIMIT 1", ())
        .await
        .map_err(|error| anyhow::anyhow!("state-store schema is unrecognized: {error}"))?;
    let _ = rows.next().await?;
    drop(rows);
    connection
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS entries_namespace_expires_ms
                ON entries(namespace, expires_ms)
                WHERE expires_ms IS NOT NULL;",
        )
        .await?;
    Ok(())
}

async fn schema_version(connection: &turso::Connection) -> anyhow::Result<i64> {
    let mut rows = connection.query("PRAGMA user_version", ()).await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("state-store version query returned no rows"))?;
    Ok(row.get::<i64>(0)?)
}

async fn purge_expired(connection: &turso::Connection, now_ms: u64) -> anyhow::Result<()> {
    let cutoff = to_i64(now_ms).map_err(|error| match error {
        TransactionError::Storage(message) => anyhow::anyhow!("{message}"),
        TransactionError::Domain(_) => anyhow::anyhow!("state-store clock is out of range"),
    })?;
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let purged: Result<(), anyhow::Error> = async {
        let mut rows = connection
            .query(
                "SELECT namespace, COUNT(*) FROM entries
                 WHERE expires_ms IS NOT NULL AND expires_ms <= ?1
                 GROUP BY namespace",
                turso::params![cutoff],
            )
            .await?;
        let mut expired = Vec::new();
        while let Some(row) = rows.next().await? {
            expired.push((row.get::<String>(0)?, row.get::<i64>(1)?));
        }
        drop(rows);
        let mut bumps = Vec::new();
        for (namespace, count) in expired {
            let mut current = connection
                .query(
                    "SELECT revision FROM namespaces WHERE namespace = ?1",
                    turso::params![namespace.as_str()],
                )
                .await?;
            let row = current
                .next()
                .await?
                .ok_or_else(|| anyhow::anyhow!("state-store namespace is missing"))?;
            let revision = row.get::<i64>(0)?;
            drop(current);
            let count = u64::try_from(count)
                .map_err(|_| anyhow::anyhow!("state-store expired count is out of range"))?;
            let next = to_u64(revision)
                .map_err(|_| anyhow::anyhow!("state-store revision is corrupt"))?
                .checked_add(count)
                .ok_or_else(|| anyhow::anyhow!("state-store revision overflows u64"))?;
            bumps.push((
                namespace,
                to_i64(next).map_err(|_| {
                    anyhow::anyhow!("state-store revision exceeds the persisted range")
                })?,
            ));
        }
        connection
            .execute(
                "DELETE FROM entries WHERE expires_ms IS NOT NULL AND expires_ms <= ?1",
                turso::params![cutoff],
            )
            .await?;
        for (namespace, revision) in bumps {
            connection
                .execute(
                    "UPDATE namespaces SET revision = ?1 WHERE namespace = ?2",
                    turso::params![revision, namespace],
                )
                .await?;
        }
        Ok(())
    }
    .await;
    if let Err(error) = purged {
        let _ = connection.execute_batch("ROLLBACK").await;
        return Err(error);
    }
    if let Err(error) = connection.execute_batch("COMMIT").await {
        let _ = connection.execute_batch("ROLLBACK").await;
        return Err(error.into());
    }
    Ok(())
}

async fn truncate_write_ahead_log(connection: &turso::Connection) -> anyhow::Result<()> {
    let mut rows = connection
        .query("PRAGMA wal_checkpoint(TRUNCATE)", ())
        .await?;
    while rows.next().await?.is_some() {}
    Ok(())
}

async fn stored_value_bytes(connection: &turso::Connection) -> anyhow::Result<u64> {
    let mut rows = connection
        .query("SELECT COALESCE(SUM(LENGTH(value)), 0) FROM entries", ())
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("state-store size query returned no rows"))?;
    u64::try_from(row.get::<i64>(0)?).map_err(|error| anyhow::anyhow!("{error}"))
}

async fn load_namespace_meta(
    connection: &turso::Connection,
) -> anyhow::Result<HashMap<String, NamespaceMeta>> {
    let mut rows = connection
        .query(
            "SELECT n.namespace, n.revision, COUNT(e.key), COUNT(e.expires_ms)
             FROM namespaces AS n
             LEFT JOIN entries AS e ON e.namespace = n.namespace
             GROUP BY n.namespace, n.revision",
            (),
        )
        .await?;
    let mut namespaces = HashMap::new();
    while let Some(row) = rows.next().await? {
        namespaces.insert(
            row.get::<String>(0)?,
            NamespaceMeta {
                revision: u64::try_from(row.get::<i64>(1)?)?,
                entries: u32::try_from(row.get::<i64>(2)?)?,
                leases: u32::try_from(row.get::<i64>(3)?)?,
            },
        );
    }
    Ok(namespaces)
}

async fn validate_restored_store(
    connection: &turso::Connection,
    max_total_value_bytes: u64,
) -> anyhow::Result<()> {
    validate_restored_bounds(connection, max_total_value_bytes).await?;
    let mut namespaces = connection
        .query("SELECT namespace FROM namespaces", ())
        .await?;
    while let Some(row) = namespaces.next().await? {
        validate_namespace(&row.get::<String>(0)?)
            .map_err(|error| anyhow::anyhow!("invalid restored namespace: {error:?}"))?;
    }
    let mut entries = connection
        .query("SELECT key, schema, value FROM entries", ())
        .await?;
    // ponytail: Startup validates one bounded document at a time; no second registry is needed.
    while let Some(row) = entries.next().await? {
        validate_key(&row.get::<String>(0)?)
            .map_err(|error| anyhow::anyhow!("invalid restored key: {error:?}"))?;
        let schema = row.get::<String>(1)?;
        let value = prost_types::Struct::decode(row.get::<Vec<u8>>(2)?.as_slice())?;
        super::state_store_schema::validate_value(&schema, &value)
            .map_err(|error| anyhow::anyhow!("invalid restored value: {error:?}"))?;
    }
    Ok(())
}

async fn validate_restored_bounds(
    connection: &turso::Connection,
    max_total_value_bytes: u64,
) -> anyhow::Result<()> {
    let mut rows = connection
        .query(
            "SELECT
            (SELECT COUNT(*) FROM namespaces),
            (SELECT COALESCE(MAX(n), 0) FROM
                (SELECT COUNT(*) AS n FROM entries GROUP BY namespace)),
            (SELECT COALESCE(SUM(LENGTH(value)), 0) FROM entries),
            (SELECT COUNT(*) FROM namespaces WHERE revision < 0
                OR LENGTH(CAST(namespace AS BLOB)) > ?1),
            (SELECT COUNT(*) FROM entries AS e LEFT JOIN namespaces AS n
                ON e.namespace = n.namespace WHERE n.namespace IS NULL
                OR LENGTH(value) > ?4 OR LENGTH(CAST(e.namespace AS BLOB)) > ?1
                OR LENGTH(CAST(key AS BLOB)) > ?2 OR LENGTH(CAST(schema AS BLOB)) > ?3
                OR LENGTH(CAST(owner_id AS BLOB)) > ?5
                OR e.revision < 1 OR e.revision > n.revision OR updated_ms < 0
                OR expires_ms < 0)",
            turso::params![
                MAX_NAMESPACE_CHARS as i64,
                MAX_KEY_CHARS as i64,
                MAX_SCHEMA_CHARS as i64,
                MAX_VALUE_BYTES as i64,
                MAX_RESTORED_OWNER_BYTES as i64
            ],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing restore bounds"))?;
    anyhow::ensure!(
        row.get::<i64>(0)? <= MAX_NAMESPACES as i64,
        "restored state exceeds namespace limit"
    );
    anyhow::ensure!(
        row.get::<i64>(1)? <= MAX_ENTRIES_PER_NAMESPACE as i64,
        "restored state exceeds entry limit"
    );
    anyhow::ensure!(
        row.get::<i64>(2)? <= i64::try_from(max_total_value_bytes)?,
        "restored state exceeds value byte limit"
    );
    anyhow::ensure!(
        row.get::<i64>(3)? == 0 && row.get::<i64>(4)? == 0,
        "restored state contains invalid metadata or oversized values"
    );
    Ok(())
}

#[cfg(test)]
#[path = "state_store_qualification.rs"]
mod qualification;

#[cfg(test)]
mod tests {
    use super::*;
    use prost_types::{Struct, Value, value::Kind};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "keeppeek-state-store-test-{}-{}",
                std::process::id(),
                id
            ));
            std::fs::create_dir_all(&path).expect("test temp dir must be created");
            Self { path }
        }

        fn db_path(&self) -> PathBuf {
            self.path.join("state.db")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    const NOW_MS: u64 = 1_787_000_000_000;

    fn expand_test_numbers(sql: &str) -> String {
        let mut sql = sql.to_owned();
        for count in [256, 1024] {
            let values = (1..=count)
                .map(|index| format!("({index})"))
                .collect::<Vec<_>>()
                .join(",");
            sql = sql.replace(&format!("@{count}@"), &format!("VALUES {values}"));
        }
        sql
    }

    #[test]
    fn restored_database_rejects_invalid_entries_and_bounds() {
        let template_dir = TempDir::new();
        {
            let mut template = DurableStore::open(&template_dir.db_path(), NOW_MS).unwrap();
            template
                .put(
                    "service/transcoder-a/",
                    "key",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "admin",
                    true,
                    NOW_MS,
                )
                .unwrap();
            pollster::block_on(truncate_write_ahead_log(&template.connection)).unwrap();
        }
        let mutations = [
            "UPDATE entries SET value = zeroblob(65537)",
            "UPDATE entries SET schema = 'unknown.schema'",
            "UPDATE entries SET value = X''",
            "UPDATE entries SET value = X'FF'",
            "UPDATE entries SET namespace = 'service/orphan/'",
            "UPDATE entries SET revision = 2",
            "WITH n(x) AS (@256@)
             INSERT INTO namespaces SELECT 'service/extra-' || x || '/', 0 FROM n",
            "WITH n(x) AS (@1024@)
             INSERT INTO entries SELECT namespace, 'extra-' || x, schema, value, revision,
             updated_ms, expires_ms, owner_id FROM entries CROSS JOIN n",
            "UPDATE entries SET value = zeroblob(65536);
             INSERT INTO namespaces VALUES('service/second/', 1);
             WITH n(x) AS (@1024@)
             INSERT INTO entries SELECT 'service/second/', 'extra-' || x, schema, value,
             revision, updated_ms, expires_ms, owner_id FROM entries CROSS JOIN n",
        ];
        for (index, mutation) in mutations.iter().enumerate() {
            let dir = TempDir::new();
            std::fs::copy(template_dir.db_path(), dir.db_path()).unwrap();
            let mutation = expand_test_numbers(mutation);
            {
                let database = pollster::block_on(
                    turso::Builder::new_local(dir.db_path().to_str().unwrap()).build(),
                )
                .unwrap();
                let connection = database.connect().unwrap();
                pollster::block_on(
                    connection
                        .execute_batch("PRAGMA cache_size = -16384; PRAGMA synchronous = NORMAL;"),
                )
                .unwrap();
                pollster::block_on(connection.execute_batch(&mutation)).unwrap();
            }
            let error = DurableStore::open(&dir.db_path(), NOW_MS)
                .err()
                .unwrap_or_else(|| panic!("restore accepted: {mutation}"));
            if index == mutations.len() - 1 {
                assert!(error.to_string().contains("value byte limit"), "{error}");
            }
        }
    }

    #[test]
    fn continuous_churn_reuses_disk_without_restart() {
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).unwrap();
        let mut sizes = Vec::new();
        for _ in 0..24 {
            for index in 0..256 {
                store
                    .put(
                        "service/churn/",
                        &format!("key-{index}"),
                        "keeppeek.media-intent.v1",
                        Some(max_size_value()),
                        None,
                        None,
                        "admin",
                        true,
                        NOW_MS,
                    )
                    .unwrap();
            }
            for index in 0..256 {
                store
                    .delete(
                        "service/churn/",
                        &format!("key-{index}"),
                        None,
                        "admin",
                        true,
                        NOW_MS,
                    )
                    .unwrap();
            }
            assert_eq!(store.stored_bytes(), 0);
            sizes.push(dir_bytes(&dir));
        }
        println!(
            "continuous churn bytes: {sizes:?}; files: {:?}",
            dir_breakdown(&dir)
        );
        assert!(
            sizes.iter().all(|bytes| *bytes <= 5 * 1_024 * 1_024),
            "continuous churn exceeds its disk budget: {sizes:?}"
        );
        assert!(
            sizes.windows(2).any(|pair| pair[1] < pair[0] / 2),
            "continuous churn must reclaim the WAL without restart: {sizes:?}"
        );
    }

    fn media_intent_value(role: &str) -> Struct {
        let mut fields = BTreeMap::from([
            (
                "role".to_owned(),
                Value {
                    kind: Some(Kind::StringValue(role.to_owned())),
                },
            ),
            (
                "source_id".to_owned(),
                Value {
                    kind: Some(Kind::StringValue("front-door".to_owned())),
                },
            ),
            (
                "media_kind".to_owned(),
                Value {
                    kind: Some(Kind::StringValue("video".to_owned())),
                },
            ),
            (
                "desired".to_owned(),
                Value {
                    kind: Some(Kind::BoolValue(true)),
                },
            ),
        ]);
        if role == "publish" {
            fields.insert(
                "recording_mode".to_owned(),
                Value {
                    kind: Some(Kind::StringValue("disabled".to_owned())),
                },
            );
        }
        Struct { fields }
    }

    fn duration_ms(millis: u64) -> Duration {
        Duration {
            seconds: (millis / 1_000) as i64,
            nanos: ((millis % 1_000) * 1_000_000) as i32,
        }
    }

    #[test]
    fn durable_put_get_roundtrip() {
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        let entry = store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("put must succeed");
        assert_eq!(entry.revision, 1);
        assert_eq!(entry.owner_id, "transcoder-a");
        let read = store
            .get(
                "service/transcoder-a/",
                "intents/front-door",
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("get must succeed");
        assert_eq!(read, entry);
    }

    #[test]
    fn injected_commit_failure_changes_nothing() {
        use super::super::state_store::{Error, commit_fault};
        const FAULT_KEY: &str = "intents/fault-door";
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        let first = store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("baseline put must succeed");
        assert_eq!(first.revision, 1);
        store
            .put(
                "service/transcoder-a/",
                "intents/fault-keep",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("delete target must exist");
        let bytes_before = store.stored_bytes();
        let _fault = commit_fault::arm(
            commit_fault::Path::Durable,
            "service/transcoder-a/",
            FAULT_KEY,
        );
        let Err(Error::Storage(_)) = store.put(
            "service/transcoder-a/",
            FAULT_KEY,
            "keeppeek.media-intent.v1",
            Some(media_intent_value("subscribe")),
            None,
            None,
            "transcoder-a",
            true,
            NOW_MS,
        ) else {
            panic!("an injected commit failure must surface as a storage error");
        };
        assert!(
            !commit_fault::take(
                commit_fault::Path::Durable,
                "service/transcoder-a/",
                FAULT_KEY,
            ),
            "the hook fires exactly once",
        );
        assert!(
            store
                .get(
                    "service/transcoder-a/",
                    FAULT_KEY,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .is_err(),
            "the failed mutation must leave no value behind",
        );
        let read = store
            .get(
                "service/transcoder-a/",
                "intents/front-door",
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("the committed entry must be untouched");
        assert_eq!(read, first);
        assert_eq!(store.stored_bytes(), bytes_before);
        let export = store.export(NOW_MS).expect("export must stay coherent");
        assert_eq!(export.len(), 1);
        assert_eq!(export[0].revision, 2);
        assert_eq!(export[0].entries.len(), 2);
        let _fault = commit_fault::arm(
            commit_fault::Path::Durable,
            "service/transcoder-a/",
            "intents/fault-keep",
        );
        let Err(Error::Storage(_)) = store.delete(
            "service/transcoder-a/",
            "intents/fault-keep",
            None,
            "transcoder-a",
            true,
            NOW_MS,
        ) else {
            panic!("an injected delete failure must surface as a storage error");
        };
        assert!(
            store
                .get(
                    "service/transcoder-a/",
                    "intents/fault-keep",
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .is_ok(),
            "the failed delete must leave the entry behind",
        );
        let second = store
            .put(
                "service/transcoder-a/",
                FAULT_KEY,
                "keeppeek.media-intent.v1",
                Some(media_intent_value("subscribe")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("writes must resume after the fault clears");
        assert_eq!(second.revision, 3);
    }

    fn max_size_value() -> Struct {
        let mut value = media_intent_value("publish");
        for name in ["source_id", "stream_id", "variant_id", "output_profile"] {
            value.fields.insert(
                name.to_owned(),
                Value {
                    kind: Some(Kind::StringValue("v".repeat(128))),
                },
            );
        }
        value
    }

    fn dir_bytes(dir: &TempDir) -> u64 {
        dir_breakdown(dir).iter().map(|(_, bytes)| bytes).sum()
    }

    fn dir_breakdown(dir: &TempDir) -> Vec<(String, u64)> {
        let mut files: Vec<(String, u64)> = std::fs::read_dir(&dir.path)
            .expect("test dir must list")
            .filter_map(Result::ok)
            .filter_map(|entry| {
                // Read live handle metadata so Windows NTFS reports unflushed WAL appends accurately.
                let metadata = std::fs::File::open(entry.path())
                    .and_then(|file| file.metadata())
                    .or_else(|_| entry.metadata())
                    .ok()?;
                metadata.is_file().then(|| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        metadata.len(),
                    )
                })
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn churn_holds_a_steady_disk_ceiling_and_reclaims_quota() {
        use super::super::state_store::{Error, Invalid};
        const CYCLES: u32 = 3;
        const ENTRIES: u32 = 1_024;
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        let empty_bytes = store.stored_bytes();
        assert_eq!(empty_bytes, 0);
        let mut full_sizes = Vec::new();
        let mut empty_sizes = Vec::new();
        for cycle in 0..CYCLES {
            let namespace = format!("service/churn-{cycle}/");
            for index in 0..ENTRIES {
                store
                    .put(
                        &namespace,
                        &format!("key-{index:04}"),
                        "keeppeek.media-intent.v1",
                        Some(max_size_value()),
                        None,
                        None,
                        "transcoder-a",
                        true,
                        NOW_MS,
                    )
                    .expect("churn fill must succeed");
            }
            assert!(store.stored_bytes() > empty_bytes);
            full_sizes.push(dir_bytes(&dir));
            println!("cycle {cycle} full: {:?}", dir_breakdown(&dir));
            for index in 0..ENTRIES {
                store
                    .delete(
                        &namespace,
                        &format!("key-{index:04}"),
                        None,
                        "transcoder-a",
                        true,
                        NOW_MS,
                    )
                    .expect("churn drain must succeed");
            }
            assert_eq!(
                store.stored_bytes(),
                empty_bytes,
                "deletes must return every quota byte"
            );
            drop(store);
            store =
                DurableStore::open(&dir.db_path(), NOW_MS).expect("reopen must recover mid-churn");
            empty_sizes.push(dir_bytes(&dir));
            println!("cycle {cycle} rest: {:?}", dir_breakdown(&dir));
            for (name, bytes) in dir_breakdown(&dir) {
                if name != "state.db" {
                    assert_eq!(
                        bytes, 0,
                        "reopen must truncate every sidecar, not just the log: {name}"
                    );
                }
            }
        }
        println!("churn full-cycle bytes: {full_sizes:?}");
        println!("churn empty-cycle bytes: {empty_sizes:?}");
        println!(
            "churn rest breakdown: {:?}",
            dir_breakdown(&dir)
                .iter()
                .map(|(name, bytes)| format!("{name}={bytes}"))
                .collect::<Vec<_>>()
        );
        for (cycle, size) in full_sizes.iter().enumerate() {
            assert!(
                *size <= full_sizes[0] * 11 / 10,
                "cycle {cycle} must not grow the disk ceiling: {size} vs {}",
                full_sizes[0]
            );
        }
        for (cycle, size) in empty_sizes.iter().enumerate() {
            assert!(
                *size <= empty_sizes[0] * 11 / 10,
                "rest cycle {cycle} must not accumulate sidecars: {size} vs {}",
                empty_sizes[0]
            );
        }
        assert!(
            full_sizes[CYCLES as usize - 1] <= full_sizes[1] * 11 / 10,
            "warmed cycles must reuse pages instead of growing: {full_sizes:?}"
        );
        for index in 0..ENTRIES {
            store
                .put(
                    "service/churn-0/",
                    &format!("key-{index:04}"),
                    "keeppeek.media-intent.v1",
                    Some(max_size_value()),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("reclaimed quota must accept a full refill");
        }
        let Err(Error::Invalid(Invalid::NamespaceFull)) = store.put(
            "service/churn-0/",
            "key-overflow",
            "keeppeek.media-intent.v1",
            Some(max_size_value()),
            None,
            None,
            "transcoder-a",
            true,
            NOW_MS,
        ) else {
            panic!("the 1,025th entry in a refilled namespace must be rejected");
        };
        let pre_lease_bytes = store.stored_bytes();
        for index in 0..50 {
            store
                .put(
                    "service/churn-1/",
                    &format!("lease-{index:02}"),
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    Some(duration_ms(3_600_000)),
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("expiry fill must succeed");
        }
        assert!(store.stored_bytes() > pre_lease_bytes);
        drop(store);
        store = DurableStore::open(&dir.db_path(), NOW_MS + 2 * 3_600_000)
            .expect("reopen must purge overdue leases");
        assert_eq!(
            store.stored_bytes(),
            pre_lease_bytes,
            "purged leases must return their quota bytes"
        );
        for namespace_id in 0..253 {
            store
                .put(
                    &format!("service/cap-{namespace_id}/"),
                    "key-0",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("namespace admission must succeed below the cap");
        }
        let Err(Error::Invalid(Invalid::StoreFull)) = store.put(
            "service/cap-overflow/",
            "key-0",
            "keeppeek.media-intent.v1",
            Some(media_intent_value("publish")),
            None,
            None,
            "transcoder-a",
            true,
            NOW_MS,
        ) else {
            panic!("the 257th namespace must be rejected");
        };
    }

    #[test]
    fn control_plane_latency_reports_budgets() {
        use super::super::state_store::Registry;
        use std::time::{Duration, Instant};
        const OPS: u32 = 200;
        const SNAPSHOTS: u32 = 50;
        let mut registry = Registry::default();
        let start = Instant::now();
        for index in 0..OPS {
            registry
                .put(
                    "service/latency-a/",
                    &format!("key-{index:03}"),
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("baseline put must succeed");
        }
        let baseline = start.elapsed();
        let start = Instant::now();
        for _ in 0..SNAPSHOTS {
            registry.snapshot("service/latency-a/", "", NOW_MS);
        }
        let snapshots = start.elapsed();
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        let start = Instant::now();
        for index in 0..OPS {
            store
                .put(
                    "service/latency-a/",
                    &format!("key-{index:03}"),
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("durable put must succeed");
        }
        let durable = start.elapsed();
        println!(
            "latency ops={OPS}: registry put/op = {:?}, snapshot/op = {:?}, durable put/op = {:?}",
            baseline.checked_div(OPS).unwrap_or_default(),
            snapshots.checked_div(SNAPSHOTS).unwrap_or_default(),
            durable.checked_div(OPS).unwrap_or_default(),
        );
        assert!(
            durable < Duration::from_secs(60),
            "the durable batch must complete without stalling"
        );
    }

    #[test]
    fn export_restores_revisions_and_skips_due_leases() {
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        let live = store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("live put must succeed");
        store
            .put(
                "service/transcoder-a/",
                "leases/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                Some(duration_ms(1_000)),
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("lease put must succeed");
        let exports = store.export(NOW_MS + 5_000).expect("export must succeed");
        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].namespace, "service/transcoder-a/");
        assert_eq!(exports[0].revision, 2);
        assert_eq!(exports[0].entries, vec![live]);
    }

    #[test]
    fn durable_competing_cas_writers_have_exactly_one_winner() {
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("seed write must succeed");
        let first = store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("subscribe")),
                Some(1),
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("first compare-and-set must succeed");
        assert_eq!(first.revision, 2);
        let error = store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                Some(1),
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect_err("stale compare-and-set must fail");
        assert_eq!(
            error,
            Error::Conflict {
                current_revision: 2
            }
        );
        let read = store
            .get(
                "service/transcoder-a/",
                "intents/front-door",
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("get must succeed");
        assert_eq!(read.revision, 2);
    }

    #[test]
    fn durable_create_only_delete_and_missing_paths() {
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                Some(0),
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("create-only write must succeed");
        let error = store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                Some(0),
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect_err("second create-only write must fail");
        assert_eq!(
            error,
            Error::Conflict {
                current_revision: 1
            }
        );
        let revision = store
            .delete(
                "service/transcoder-a/",
                "intents/front-door",
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("delete must succeed");
        assert_eq!(revision, 2);
        let error = store
            .delete(
                "service/transcoder-a/",
                "intents/front-door",
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect_err("second delete must fail");
        assert_eq!(error, Error::NotFound);
        let error = store
            .get(
                "service/transcoder-a/",
                "intents/front-door",
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect_err("deleted entries must read as not found");
        assert_eq!(error, Error::NotFound);
    }

    #[test]
    fn durable_restart_restores_entries_and_counters() {
        let dir = TempDir::new();
        let stored_before = {
            let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
            store
                .put(
                    "service/transcoder-a/",
                    "intents/front-door",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("put must succeed");
            store
                .put(
                    "user/viewer-a/",
                    "subscriptions/front-door",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("subscribe")),
                    None,
                    Some(duration_ms(60_000)),
                    "viewer-a",
                    false,
                    NOW_MS,
                )
                .expect("lease must succeed");
            store.stored_bytes()
        };
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("reopen must succeed");
        assert_eq!(
            store.stored_bytes(),
            stored_before,
            "byte counter must be recomputed on open"
        );
        let entry = store
            .get(
                "service/transcoder-a/",
                "intents/front-door",
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("entry must survive restart");
        assert_eq!(entry.revision, 1);
        assert_eq!(entry.owner_id, "transcoder-a");
        let lease = store
            .get(
                "user/viewer-a/",
                "subscriptions/front-door",
                "viewer-a",
                false,
                NOW_MS,
            )
            .expect("lease must survive restart");
        assert_eq!(lease.expires_ms, Some(NOW_MS + 60_000));
        let next = store
            .put(
                "service/transcoder-a/",
                "intents/back-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("post-restart write must succeed");
        assert_eq!(next.revision, 2);
    }

    #[test]
    fn durable_counter_survives_empty_namespace() {
        let dir = TempDir::new();
        {
            let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
            store
                .put(
                    "service/transcoder-a/",
                    "intents/front-door",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("put must succeed");
            store
                .delete(
                    "service/transcoder-a/",
                    "intents/front-door",
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("delete must succeed");
        }
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("reopen must succeed");
        let next = store
            .put(
                "service/transcoder-a/",
                "intents/back-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("post-restart write must succeed");
        assert_eq!(next.revision, 3);
    }

    #[test]
    fn durable_unknown_schema_version_is_unavailable() {
        let dir = TempDir::new();
        {
            let database = pollster::block_on(
                turso::Builder::new_local(dir.db_path().to_str().unwrap()).build(),
            )
            .expect("raw open must succeed");
            let connection = database.connect().expect("connect must succeed");
            pollster::block_on(connection.execute_batch("PRAGMA user_version = 999"))
                .expect("version bump must succeed");
        }
        let error = match DurableStore::open(&dir.db_path(), NOW_MS) {
            Ok(_) => panic!("future version must fail"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("unsupported"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn durable_namespace_bound_rejects_before_allocation() {
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        for index in 0..1_024 {
            store
                .put(
                    "service/transcoder-a/",
                    &format!("keys/k-{index:04}"),
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("fill write must succeed");
        }
        let error = store
            .put(
                "service/transcoder-a/",
                "keys/overflow",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect_err("1025th key must fail");
        assert_eq!(error, Error::Invalid(Invalid::NamespaceFull));
    }

    #[test]
    fn durable_expired_read_keeps_byte_accounting() {
        let dir = TempDir::new();
        let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
        store
            .put(
                "service/transcoder-a/",
                "intents/front-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                Some(duration_ms(1_000)),
                "transcoder-a",
                true,
                NOW_MS,
            )
            .expect("lease must succeed");
        let stored = store.stored_bytes();
        assert!(stored > 0, "seeded lease must occupy bytes");
        for now_ms in [NOW_MS + 1_000, NOW_MS + 2_000] {
            let error = store
                .get(
                    "service/transcoder-a/",
                    "intents/front-door",
                    "transcoder-a",
                    true,
                    now_ms,
                )
                .expect_err("expired lease must read as not found");
            assert_eq!(error, Error::NotFound);
            assert_eq!(
                store.stored_bytes(),
                stored,
                "rolled-back expiry must not move the byte counter"
            );
        }
        drop(store);
        let store = DurableStore::open(&dir.db_path(), NOW_MS).expect("reopen must succeed");
        assert_eq!(
            store.stored_bytes(),
            stored,
            "counter must match persisted rows after restart"
        );
    }

    #[test]
    fn durable_reopen_expires_overdue_leases() {
        let dir = TempDir::new();
        {
            let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
            store
                .put(
                    "service/transcoder-a/",
                    "intents/persistent",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("put must succeed");
            store
                .put(
                    "service/transcoder-a/",
                    "intents/short",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("subscribe")),
                    None,
                    Some(duration_ms(1_000)),
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("lease must succeed");
            store
                .put(
                    "service/transcoder-a/",
                    "intents/long",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("subscribe")),
                    None,
                    Some(duration_ms(60_000)),
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("lease must succeed");
        }
        let mut store =
            DurableStore::open(&dir.db_path(), NOW_MS + 5_000).expect("reopen must succeed");
        let expired = store
            .get(
                "service/transcoder-a/",
                "intents/short",
                "transcoder-a",
                true,
                NOW_MS + 5_000,
            )
            .expect_err("overdue lease must not survive restart");
        assert_eq!(expired, Error::NotFound);
        store
            .get(
                "service/transcoder-a/",
                "intents/persistent",
                "transcoder-a",
                true,
                NOW_MS + 5_000,
            )
            .expect("persistent entry must survive restart");
        store
            .get(
                "service/transcoder-a/",
                "intents/long",
                "transcoder-a",
                true,
                NOW_MS + 5_000,
            )
            .expect("live lease must survive restart");
        let next = store
            .put(
                "service/transcoder-a/",
                "intents/next",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS + 5_000,
            )
            .expect("put must succeed");
        assert_eq!(
            next.revision, 5,
            "startup purge bumps the counter like lazy expiry, so revisions stay monotonic"
        );
        for key in ["intents/persistent", "intents/long", "intents/next"] {
            store
                .delete(
                    "service/transcoder-a/",
                    key,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS + 5_000,
                )
                .expect("delete must succeed");
        }
        assert_eq!(
            store.stored_bytes(),
            0,
            "purged bytes must not linger in the counter"
        );
    }

    #[test]
    fn durable_reopen_with_all_expired_keeps_revision_monotonic() {
        let dir = TempDir::new();
        {
            let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
            for key in ["intents/a", "intents/b"] {
                store
                    .put(
                        "service/transcoder-a/",
                        key,
                        "keeppeek.media-intent.v1",
                        Some(media_intent_value("subscribe")),
                        None,
                        Some(duration_ms(1_000)),
                        "transcoder-a",
                        true,
                        NOW_MS,
                    )
                    .expect("lease must succeed");
            }
        }
        let mut store =
            DurableStore::open(&dir.db_path(), NOW_MS + 60_000).expect("reopen must succeed");
        assert_eq!(store.stored_bytes(), 0);
        let next = store
            .put(
                "service/transcoder-a/",
                "intents/next",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS + 60_000,
            )
            .expect("put must succeed");
        assert_eq!(
            next.revision, 5,
            "two purged leases must advance the counter by two"
        );
    }

    #[test]
    fn durable_reopen_counts_every_expired_entry_per_namespace() {
        let dir = TempDir::new();
        {
            let mut store = DurableStore::open(&dir.db_path(), NOW_MS).expect("open must succeed");
            for key in ["intents/a", "intents/b"] {
                store
                    .put(
                        "service/transcoder-a/",
                        key,
                        "keeppeek.media-intent.v1",
                        Some(media_intent_value("subscribe")),
                        None,
                        Some(duration_ms(1_000)),
                        "transcoder-a",
                        true,
                        NOW_MS,
                    )
                    .expect("lease must succeed");
            }
            store
                .put(
                    "service/transcoder-a/",
                    "intents/live",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("publish")),
                    None,
                    None,
                    "transcoder-a",
                    true,
                    NOW_MS,
                )
                .expect("put must succeed");
            store
                .put(
                    "user/viewer-a/",
                    "subscriptions/front-door",
                    "keeppeek.media-intent.v1",
                    Some(media_intent_value("subscribe")),
                    None,
                    Some(duration_ms(60_000)),
                    "viewer-a",
                    false,
                    NOW_MS,
                )
                .expect("lease must succeed");
        }
        let mut store =
            DurableStore::open(&dir.db_path(), NOW_MS + 5_000).expect("reopen must succeed");
        for key in ["intents/a", "intents/b"] {
            let expired = store
                .get(
                    "service/transcoder-a/",
                    key,
                    "transcoder-a",
                    true,
                    NOW_MS + 5_000,
                )
                .expect_err("overdue leases must not survive restart");
            assert_eq!(expired, Error::NotFound);
        }
        let service_next = store
            .put(
                "service/transcoder-a/",
                "intents/next",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("publish")),
                None,
                None,
                "transcoder-a",
                true,
                NOW_MS + 5_000,
            )
            .expect("put must succeed");
        assert_eq!(
            service_next.revision, 6,
            "two expired entries must advance the counter by two, like lazy expiry"
        );
        let user_next = store
            .put(
                "user/viewer-a/",
                "subscriptions/back-door",
                "keeppeek.media-intent.v1",
                Some(media_intent_value("subscribe")),
                None,
                None,
                "viewer-a",
                false,
                NOW_MS + 5_000,
            )
            .expect("put must succeed");
        assert_eq!(
            user_next.revision, 2,
            "namespaces without expired entries must keep their counter"
        );
    }

    #[test]
    fn durable_reopen_rolls_back_purge_on_revision_overflow() {
        let dir = TempDir::new();
        {
            let database = pollster::block_on(
                turso::Builder::new_local(dir.db_path().to_str().unwrap()).build(),
            )
            .expect("raw open must succeed");
            let connection = database.connect().expect("connect must succeed");
            pollster::block_on(initialize_schema(&connection)).expect("schema must initialize");
            let value = media_intent_value("subscribe");
            pollster::block_on(connection.execute(
                "INSERT INTO namespaces(namespace, revision) VALUES(?1, ?2)",
                turso::params!["service/transcoder-a/", i64::MAX],
            ))
            .expect("namespace must be seeded");
            pollster::block_on(connection.execute(
                "INSERT INTO entries(namespace, key, schema, value, revision, updated_ms, expires_ms, owner_id)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                turso::params![
                    "service/transcoder-a/",
                    "intents/doomed",
                    "keeppeek.media-intent.v1",
                    prost::Message::encode_to_vec(&value),
                    1i64,
                    NOW_MS as i64,
                    NOW_MS as i64,
                    "transcoder-a",
                ],
            ))
            .expect("expired entry must be seeded");
        }
        let failed = match DurableStore::open(&dir.db_path(), NOW_MS + 60_000) {
            Ok(_) => panic!("purge past the persisted range must fail"),
            Err(error) => error,
        };
        assert!(
            failed.to_string().contains("exceeds the persisted range"),
            "unexpected error: {failed}"
        );
        let database =
            pollster::block_on(turso::Builder::new_local(dir.db_path().to_str().unwrap()).build())
                .expect("raw open must succeed");
        let connection = database.connect().expect("connect must succeed");
        let mut rows = pollster::block_on(connection.query(
            "SELECT revision FROM namespaces WHERE namespace = 'service/transcoder-a/'",
            (),
        ))
        .expect("revision must be readable");
        let row = pollster::block_on(rows.next())
            .expect("row read must succeed")
            .expect("namespace must still exist");
        assert_eq!(row.get::<i64>(0).expect("revision must read"), i64::MAX);
        drop(rows);
        let mut rows = pollster::block_on(connection.query(
            "SELECT key FROM entries WHERE namespace = 'service/transcoder-a/'",
            (),
        ))
        .expect("entries must be readable");
        let row = pollster::block_on(rows.next())
            .expect("row read must succeed")
            .expect("expired row must survive the rolled-back purge");
        assert_eq!(
            row.get::<String>(0).expect("key must read"),
            "intents/doomed"
        );
    }

    #[test]
    fn durable_failed_schema_init_leaves_no_partial_tables() {
        let dir = TempDir::new();
        {
            let database = pollster::block_on(
                turso::Builder::new_local(dir.db_path().to_str().unwrap()).build(),
            )
            .expect("raw open must succeed");
            let connection = database.connect().expect("connect must succeed");
            pollster::block_on(connection.execute_batch("CREATE TABLE entries(id INTEGER)"))
                .expect("obstacle table must be created");
            assert!(
                pollster::block_on(initialize_schema(&connection)).is_err(),
                "conflicting table must fail init"
            );
            let mut rows = pollster::block_on(connection.query(
                "SELECT name FROM sqlite_master WHERE name = 'namespaces'",
                (),
            ))
            .expect("schema query must succeed");
            assert!(
                pollster::block_on(rows.next())
                    .expect("row read must succeed")
                    .is_none(),
                "failed init must not leave the namespaces table behind"
            );
            drop(rows);
            pollster::block_on(connection.execute_batch("DROP TABLE entries"))
                .expect("obstacle cleanup must succeed");
        }
        let store =
            DurableStore::open(&dir.db_path(), NOW_MS).expect("open after cleanup must succeed");
        assert_eq!(store.stored_bytes(), 0);
    }
}
