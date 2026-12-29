//! Minimal in-process SQLite-compatible database wrapper over `turso_core`.
//!
//! Preserves the `turso` 0.8.4 Rust API surface used by KeepPeek without
//! pulling `turso_sdk_kit`, `turso_sync_sdk_kit`, `turso_sync_engine`, or
//! bindgen toolchains.

mod async_api;
mod batch;
mod connection;
mod error;
pub mod params;
mod rows;
pub mod transaction;
mod value;

use std::fmt;
use std::sync::Arc;

#[doc(inline)]
pub use batch::{BatchResult, BatchStatement, IntoBatchStatement};
#[doc(inline)]
pub use connection::{Connection, Statement};
#[doc(inline)]
pub use error::{Error, Result};
#[doc(inline)]
pub use params::{IntoParams, params_from_iter};
#[doc(inline)]
pub use rows::{Column, Row, Rows};
pub use turso_core as core;
#[doc(inline)]
pub use value::{Value, ValueRef, ValueType};

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Builds a local [`Database`] backed by `turso_core`.
pub struct Builder {
    path: String,
    read_only: bool,
    opts: turso_core::DatabaseOpts,
    io: Option<Arc<dyn turso_core::IO>>,
}

impl Builder {
    /// Creates a builder for the local database at `path` or `":memory:"`.
    #[must_use]
    pub fn new_local(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            read_only: false,
            opts: turso_core::DatabaseOpts::new(),
            io: None,
        }
    }

    /// Opens the database without write access when `read_only` is `true`.
    #[must_use]
    pub const fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Kept for compatibility. Triggers are always enabled in `turso_core`.
    #[must_use]
    pub const fn experimental_triggers(self, _enabled: bool) -> Self {
        self
    }

    /// Kept for compatibility. Strict tables are always enabled in `turso_core`.
    #[must_use]
    pub const fn experimental_strict(self, _enabled: bool) -> Self {
        self
    }

    /// Enables or disables `ATTACH` support.
    #[must_use]
    pub const fn experimental_attach(mut self, enabled: bool) -> Self {
        self.opts.enable_attach = enabled;
        self
    }

    /// Enables or disables experimental custom types.
    #[must_use]
    pub const fn experimental_custom_types(mut self, enabled: bool) -> Self {
        self.opts.enable_custom_types = enabled;
        self
    }

    /// Enables or disables generated columns.
    #[must_use]
    pub const fn experimental_generated_columns(mut self, enabled: bool) -> Self {
        self.opts.enable_generated_columns = enabled;
        self
    }

    /// Enables or disables custom index methods.
    #[must_use]
    pub const fn experimental_index_method(mut self, enabled: bool) -> Self {
        self.opts.enable_index_method = enabled;
        self
    }

    /// Enables or disables materialized views.
    #[must_use]
    pub const fn experimental_materialized_views(mut self, enabled: bool) -> Self {
        self.opts.enable_views = enabled;
        self
    }

    /// Enables or disables `VACUUM`.
    #[must_use]
    pub const fn experimental_vacuum(mut self, enabled: bool) -> Self {
        self.opts.enable_vacuum = enabled;
        self
    }

    /// Enables or disables multiprocess WAL coordination.
    #[must_use]
    pub const fn experimental_multiprocess_wal(mut self, enabled: bool) -> Self {
        self.opts.enable_multiprocess_wal = enabled;
        self
    }

    /// Enables or disables `WITHOUT ROWID` tables.
    #[must_use]
    pub const fn experimental_without_rowid(mut self, enabled: bool) -> Self {
        self.opts.enable_without_rowid = enabled;
        self
    }

    /// Enables or disables experimental MVCC passive checkpoints.
    #[must_use]
    pub const fn experimental_mvcc_passive_checkpoint(mut self, enabled: bool) -> Self {
        self.opts.enable_experimental_mvcc_passive_checkpoint = enabled;
        self
    }

    /// Supplies a custom `turso_core::IO` backend.
    #[must_use]
    pub fn with_io_impl(mut self, io: Arc<dyn turso_core::IO>) -> Self {
        self.io = Some(io);
        self
    }

    pub(crate) fn build_sync(self) -> Result<Database> {
        let io = match self.io {
            Some(io) => io,
            None => open_default_io(&self.path)?,
        };
        let mut open_flags = if self.read_only {
            turso_core::OpenFlags::ReadOnly
        } else {
            turso_core::OpenFlags::default()
        };
        if self.opts.enable_multiprocess_wal {
            open_flags |= turso_core::OpenFlags::NoLock;
        }
        let options = turso_core::OpenOptions::new(Arc::new(turso_core::SqliteDialect))
            .flags(open_flags)
            .db_opts(self.opts);
        let db = turso_core::Database::open(io, &self.path, options)?;
        Ok(Database { inner: db })
    }
}

fn open_default_io(path: &str) -> Result<Arc<dyn turso_core::IO>> {
    if path == ":memory:" {
        return Ok(Arc::new(turso_core::MemoryIO::new()));
    }
    Ok(Arc::new(turso_core::PlatformIO::new()?))
}

/// Handle to an opened `turso_core` database.
#[derive(Clone)]
pub struct Database {
    inner: Arc<turso_core::Database>,
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database").finish()
    }
}

impl Database {
    /// Opens a new [`Connection`] to this database.
    ///
    /// # Errors
    ///
    /// Returns an error when `turso_core` fails to initialize the connection.
    pub fn connect(&self) -> Result<Connection> {
        let conn = self.inner.connect()?;
        Ok(Connection::create(conn))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::{DropBehavior, TransactionBehavior};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_db_path(label: &str) -> std::path::PathBuf {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        std::env::temp_dir().join(format!("keeppeek-turso-{label}-{pid}-{id}.db"))
    }

    fn cleanup_db_files(path: &std::path::Path) {
        let _ = std::fs::remove_file(path);
        let text = path.to_string_lossy();
        let _ = std::fs::remove_file(format!("{text}-wal"));
        let _ = std::fs::remove_file(format!("{text}-shm"));
    }

    #[test]
    fn types_are_send_and_sync() {
        const fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Database>();
        assert_send_sync::<Connection>();
        assert_send_sync::<Statement>();
        assert_send_sync::<Rows>();
    }

    #[test]
    fn memory_crud_params_json_and_time_work() -> Result<()> {
        let db = Builder::new_local(":memory:")
            .experimental_generated_columns(true)
            .build_sync()?;
        let conn = db.connect()?;
        conn.execute_batch_sync(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY,
                payload TEXT NOT NULL,
                tag TEXT GENERATED ALWAYS AS (json_extract(payload, '$.tag')) VIRTUAL,
                created_ms INTEGER NOT NULL
            );",
        )?;

        let changed = conn.execute_sync(
            "INSERT INTO items (id, payload, created_ms)
             VALUES (?1, ?2, CAST(unixepoch('subsec') * 1000 AS INTEGER))",
            params![1_i64, r#"{"tag":"cam-1"}"#],
        )?;
        assert_eq!(changed, 1);
        assert_eq!(conn.last_insert_rowid(), 1);

        let stmt = conn.prepare_cached_sync(
            "SELECT id, tag, json_valid(payload), created_ms FROM items WHERE id = :id",
        )?;
        let row = stmt.query_row_sync(named_params! { ":id": 1_i64 })?;
        assert_eq!(row.get::<i64>(0)?, 1);
        assert_eq!(row.get::<String>(1)?, "cam-1");
        assert_eq!(row.get::<i64>(2)?, 1);
        assert!(row.get::<i64>(3)? > 0);
        Ok(())
    }

    #[test]
    fn constraint_and_no_rows_errors_preserve_variants() -> Result<()> {
        let db = Builder::new_local(":memory:").build_sync()?;
        let conn = db.connect()?;
        conn.execute_sync("CREATE TABLE uniq (id INTEGER PRIMARY KEY)", ())?;
        conn.execute_sync("INSERT INTO uniq (id) VALUES (?1)", [1_i64])?;

        let dup = conn.execute_sync("INSERT INTO uniq (id) VALUES (?1)", [1_i64]);
        assert!(matches!(dup, Err(Error::Constraint(_))));

        let stmt = conn.prepare_sync("SELECT id FROM uniq WHERE id = ?1")?;
        let missing = stmt.query_row_sync([999_i64]);
        assert!(matches!(missing, Err(Error::QueryReturnedNoRows)));
        Ok(())
    }

    #[test]
    fn persistence_and_dangling_transaction_rollback_work() -> Result<()> {
        let path = unique_db_path("persist");
        let path_str = path.to_str().expect("temp path must be valid UTF-8");

        {
            let db = Builder::new_local(path_str)
                .experimental_vacuum(true)
                .build_sync()?;
            let conn = db.connect()?;
            conn.execute_sync("CREATE TABLE t (v INTEGER NOT NULL)", ())?;

            {
                let tx = conn.transaction_with_behavior_sync(TransactionBehavior::Immediate)?;
                tx.execute_sync("INSERT INTO t (v) VALUES (?1)", [10_i64])?;
            }

            {
                let tx = conn.transaction_sync()?;
                tx.execute_sync("INSERT INTO t (v) VALUES (?1)", [20_i64])?;
                tx.commit_sync()?;
            }

            {
                let mut tx = conn.transaction_sync()?;
                tx.execute_sync("INSERT INTO t (v) VALUES (?1)", [30_i64])?;
                tx.set_drop_behavior(DropBehavior::Commit);
            }

            // Trigger dangling-transaction resolution on the next connection access.
            let mut rows = conn.query_sync("SELECT SUM(v) FROM t", ())?;
            let row = rows.next_sync()?.expect("sum row must exist");
            assert_eq!(row.get::<i64>(0)?, 50);
            drop(rows);

            conn.cacheflush()?;
        }

        {
            let db = Builder::new_local(path_str).build_sync()?;
            let conn = db.connect()?;
            let stmt = conn.prepare_sync("SELECT SUM(v) FROM t")?;
            let row = stmt.query_row_sync(())?;
            assert_eq!(row.get::<i64>(0)?, 50);
        }

        cleanup_db_files(&path);
        Ok(())
    }

    #[test]
    fn transactional_batch_rolls_back_on_error() -> Result<()> {
        let db = Builder::new_local(":memory:").build_sync()?;
        let conn = db.connect()?;
        conn.execute_sync("CREATE TABLE t (id INTEGER PRIMARY KEY)", ())?;

        let err = conn
            .transactional_batch_sync(
                [
                    ("INSERT INTO t (id) VALUES (?1)", (1_i64,)),
                    ("INSERT INTO t (id) VALUES (?1)", (1_i64,)),
                ],
                TransactionBehavior::Immediate,
            )
            .unwrap_err();
        assert!(matches!(err, Error::BatchStatementFailed { index: 1, .. }));

        let mut rows = conn.query_sync("SELECT COUNT(*) FROM t", ())?;
        let row = rows.next_sync()?.expect("count row must exist");
        assert_eq!(row.get::<i64>(0)?, 0);
        Ok(())
    }

    #[test]
    fn dangling_tx_rolls_back_before_prepare_cached_and_cloned_connection() -> Result<()> {
        let db = Builder::new_local(":memory:").build_sync()?;
        let conn = db.connect()?;
        let sibling = conn.clone();
        conn.execute_sync("CREATE TABLE t (v INTEGER NOT NULL)", ())?;

        {
            let tx = conn.transaction_with_behavior_sync(TransactionBehavior::Immediate)?;
            tx.execute_sync("INSERT INTO t (v) VALUES (?1)", [1_i64])?;
        }

        // Subsequent prepare_cached + execute on a cloned handle must roll back the dangling tx
        // first so the new write persists independently in autocommit mode.
        let insert = sibling.prepare_cached_sync("INSERT INTO t (v) VALUES (?1)")?;
        insert.execute_sync([2_i64])?;

        {
            let tx = conn.transaction_with_behavior_sync(TransactionBehavior::Immediate)?;
            tx.execute_sync("INSERT INTO t (v) VALUES (?1)", [3_i64])?;
        }

        // Running the cached statement directly must also resolve the second dangling tx.
        let mut rows = insert.query_sync([4_i64])?;
        while rows.next_sync()?.is_some() {}
        drop(rows);

        let mut rows = conn.query_sync("SELECT v FROM t ORDER BY v", ())?;
        let mut values = Vec::new();
        while let Some(row) = rows.next_sync()? {
            values.push(row.get::<i64>(0)?);
        }
        assert_eq!(values, vec![2, 4]);
        drop(rows);

        // If `turso_core` is already back in autocommit when a dangling transaction drops,
        // the next connection operation must clear `dangling_tx` instead of failing on ROLLBACK.
        {
            let tx = conn.transaction_with_behavior_sync(TransactionBehavior::Immediate)?;
            tx.execute_sync("INSERT INTO t (v) VALUES (?1)", [5_i64])?;
            tx.execute_sync("ROLLBACK", ())?;
        }
        assert!(conn.is_autocommit()?);
        let mut rows = conn.query_sync("SELECT COUNT(*) FROM t", ())?;
        let row = rows.next_sync()?.expect("count row must exist");
        assert_eq!(row.get::<i64>(0)?, 2);
        Ok(())
    }
}
