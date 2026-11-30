//! Maintains exact all-file and unowned-file bytes for O(1) legacy accounting.

use anyhow::{Context, Result, ensure};
use std::time::{Duration, Instant};

const UNOWNED_TRIGGERS_SQL: &str = "
DROP TRIGGER IF EXISTS recording_unowned_byte_total_insert;
CREATE TRIGGER recording_unowned_byte_total_insert
AFTER INSERT ON recording_files
WHEN NOT (
    EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND object_id=NEW.id AND state!='cancelled')
    OR EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND destination_path=replace(NEW.path,char(92),'/') COLLATE NOCASE AND state!='cancelled')
)
BEGIN
    UPDATE recording_unowned_byte_total SET total_bytes=CASE
        WHEN total_bytes IS NULL OR typeof(NEW.file_bytes)!='integer' OR NEW.file_bytes<0 THEN NULL
        WHEN total_bytes>9223372036854775807-NEW.file_bytes THEN NULL
        ELSE total_bytes+NEW.file_bytes END WHERE singleton=1;
END;

DROP TRIGGER IF EXISTS recording_unowned_byte_total_update_bytes;
CREATE TRIGGER recording_unowned_byte_total_update_bytes
AFTER UPDATE OF file_bytes ON recording_files
WHEN NEW.id IS OLD.id AND NEW.path IS OLD.path AND NOT (
    EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND object_id=NEW.id AND state!='cancelled')
    OR EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND destination_path=replace(NEW.path,char(92),'/') COLLATE NOCASE AND state!='cancelled')
)
BEGIN
    UPDATE recording_unowned_byte_total SET total_bytes=CASE
        WHEN total_bytes IS NULL OR typeof(NEW.file_bytes)!='integer' OR NEW.file_bytes<0
            OR typeof(OLD.file_bytes)!='integer' OR OLD.file_bytes<0 OR total_bytes<OLD.file_bytes THEN NULL
        WHEN total_bytes-OLD.file_bytes>9223372036854775807-NEW.file_bytes THEN NULL
        ELSE total_bytes-OLD.file_bytes+NEW.file_bytes END WHERE singleton=1;
END;

DROP TRIGGER IF EXISTS recording_unowned_byte_total_update_identity;
CREATE TRIGGER recording_unowned_byte_total_update_identity
AFTER UPDATE OF id, path ON recording_files
WHEN (NEW.id IS NOT OLD.id OR NEW.path IS NOT OLD.path) AND NOT (
    (EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND object_id=OLD.id AND state!='cancelled')
        OR EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND destination_path=replace(OLD.path,char(92),'/') COLLATE NOCASE AND state!='cancelled'))
    AND (EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND object_id=NEW.id AND state!='cancelled')
        OR EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND destination_path=replace(NEW.path,char(92),'/') COLLATE NOCASE AND state!='cancelled'))
)
BEGIN
    UPDATE recording_unowned_byte_total SET total_bytes=NULL WHERE singleton=1;
END;

DROP TRIGGER IF EXISTS recording_unowned_byte_total_delete;
CREATE TRIGGER recording_unowned_byte_total_delete
AFTER DELETE ON recording_files
WHEN NOT (
    EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND object_id=OLD.id AND state!='cancelled')
    OR EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND destination_path=replace(OLD.path,char(92),'/') COLLATE NOCASE AND state!='cancelled')
)
BEGIN
    UPDATE recording_unowned_byte_total SET total_bytes=CASE
        WHEN total_bytes IS NULL OR typeof(OLD.file_bytes)!='integer' OR OLD.file_bytes<0
            OR total_bytes<OLD.file_bytes THEN NULL
        ELSE total_bytes-OLD.file_bytes END WHERE singleton=1;
END;

DROP TRIGGER IF EXISTS recording_unowned_byte_total_alloc_insert;
CREATE TRIGGER recording_unowned_byte_total_alloc_insert
AFTER INSERT ON storage_volume_allocations
WHEN NEW.kind='recording' AND NEW.state!='cancelled' AND (
    EXISTS(SELECT 1 FROM recording_files WHERE id=NEW.object_id)
    OR EXISTS(SELECT 1 FROM recording_files WHERE replace(path,char(92),'/') COLLATE NOCASE=replace(NEW.destination_path,char(92),'/'))
)
BEGIN
    UPDATE recording_unowned_byte_total SET total_bytes=NULL WHERE singleton=1;
END;

DROP TRIGGER IF EXISTS recording_unowned_byte_total_alloc_cancel;
CREATE TRIGGER recording_unowned_byte_total_alloc_cancel
AFTER UPDATE OF state ON storage_volume_allocations
WHEN OLD.kind='recording' AND OLD.state!='cancelled' AND NEW.kind='recording' AND NEW.state='cancelled'
    AND NEW.object_id IS OLD.object_id AND NEW.destination_path IS OLD.destination_path
BEGIN
    UPDATE recording_unowned_byte_total SET total_bytes=CASE
        WHEN total_bytes IS NULL THEN NULL
        WHEN EXISTS(SELECT 1 FROM recording_files WHERE replace(path,char(92),'/') COLLATE NOCASE=replace(OLD.destination_path,char(92),'/') AND id IS NOT OLD.object_id) THEN NULL
        WHEN NOT EXISTS(SELECT 1 FROM recording_files WHERE id=OLD.object_id) THEN total_bytes
        WHEN EXISTS(SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND object_id=OLD.object_id AND state!='cancelled') THEN total_bytes
        WHEN EXISTS(SELECT 1 FROM storage_volume_allocations a JOIN recording_files r ON r.id=OLD.object_id WHERE a.kind='recording' AND a.state!='cancelled' AND a.destination_path=replace(r.path,char(92),'/') COLLATE NOCASE) THEN total_bytes
        WHEN typeof((SELECT file_bytes FROM recording_files WHERE id=OLD.object_id))!='integer'
            OR (SELECT file_bytes FROM recording_files WHERE id=OLD.object_id)<0 THEN NULL
        WHEN total_bytes>9223372036854775807-(SELECT file_bytes FROM recording_files WHERE id=OLD.object_id) THEN NULL
        ELSE total_bytes+(SELECT file_bytes FROM recording_files WHERE id=OLD.object_id)
    END WHERE singleton=1;
END;

DROP TRIGGER IF EXISTS recording_unowned_byte_total_alloc_rewrite;
CREATE TRIGGER recording_unowned_byte_total_alloc_rewrite
AFTER UPDATE OF kind, state, object_id, destination_path ON storage_volume_allocations
WHEN ((OLD.kind='recording' AND OLD.state!='cancelled')
        OR (NEW.kind='recording' AND NEW.state!='cancelled'))
    AND NOT (OLD.kind='recording' AND OLD.state!='cancelled'
        AND NEW.kind='recording' AND NEW.state='cancelled'
        AND NEW.object_id IS OLD.object_id AND NEW.destination_path IS OLD.destination_path)
    AND NOT (OLD.kind='recording' AND OLD.state!='cancelled'
        AND NEW.kind='recording' AND NEW.state!='cancelled'
        AND NEW.object_id IS OLD.object_id AND NEW.destination_path IS OLD.destination_path)
BEGIN
    UPDATE recording_unowned_byte_total SET total_bytes=NULL WHERE singleton=1;
END;

DROP TRIGGER IF EXISTS recording_unowned_byte_total_alloc_delete;
CREATE TRIGGER recording_unowned_byte_total_alloc_delete
AFTER DELETE ON storage_volume_allocations
WHEN OLD.kind='recording' AND OLD.state!='cancelled'
BEGIN
    UPDATE recording_unowned_byte_total SET total_bytes=NULL WHERE singleton=1;
END;
";

pub(super) enum UnownedTotal {
    Available(u64),
    Unavailable,
    Missing,
}

pub(super) async fn initialize(connection: &turso::Connection) -> Result<()> {
    ensure!(
        connection.is_autocommit()?,
        "recording byte initialization requires autocommit"
    );
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result: Result<()> = async {
        initialize_transaction(connection).await?;
        connection.execute_batch("COMMIT").await?;
        Ok(())
    }
    .await;
    if result.is_err() && !connection.is_autocommit()? {
        connection.execute_batch("ROLLBACK").await?;
    }
    result
}

async fn initialize_transaction(connection: &turso::Connection) -> Result<()> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS recording_legacy_byte_total (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                total_bytes INTEGER CHECK(total_bytes IS NULL OR (typeof(total_bytes)='integer' AND total_bytes>=0))
            );
            CREATE TABLE IF NOT EXISTS recording_unowned_byte_total (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                total_bytes INTEGER CHECK(total_bytes IS NULL OR (typeof(total_bytes)='integer' AND total_bytes>=0))
            );",
        )
        .await?;
    ensure_indexes(connection).await?;
    let legacy_total = initialize_legacy_total(connection).await?;
    initialize_unowned_total(connection, legacy_total).await?;
    install_triggers(connection).await
}

async fn ensure_indexes(connection: &turso::Connection) -> Result<()> {
    for (name, required) in [
        ("storage_active_recording_allocations", "object_id"),
        ("storage_active_recording_paths", "destination_path"),
    ] {
        let mut index_rows = connection
            .query(
                "SELECT sql FROM sqlite_schema WHERE type = 'index' AND name = ?1",
                [name],
            )
            .await?;
        let rebuild = index_rows
            .next()
            .await?
            .and_then(|row| row.get::<Option<String>>(0).transpose())
            .transpose()?
            .is_some_and(|sql| !sql.contains(required) || sql.contains("(kind"));
        drop(index_rows);
        if rebuild {
            connection
                .execute_batch(&format!("DROP INDEX {name}"))
                .await?;
        }
    }
    // ponytail: Keep only object_id / destination_path as the index key because WHERE already fixes kind='recording'
    // and Turso 0.8.4 otherwise picks the wrong (kind, ...) partial index and scans every active allocation.
    connection
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS storage_active_recording_allocations
             ON storage_volume_allocations(object_id)
             WHERE kind='recording' AND state!='cancelled';
             CREATE INDEX IF NOT EXISTS storage_active_recording_paths
             ON storage_volume_allocations(destination_path COLLATE NOCASE)
             WHERE kind='recording' AND state!='cancelled';
             CREATE INDEX IF NOT EXISTS storage_recording_normalized_path
             ON recording_files(replace(path, char(92), '/') COLLATE NOCASE);",
        )
        .await?;
    Ok(())
}

async fn initialize_legacy_total(connection: &turso::Connection) -> Result<Option<i64>> {
    let mut rows = connection
        .query(
            "SELECT total_bytes FROM recording_legacy_byte_total WHERE singleton=1",
            (),
        )
        .await?;
    let available = rows
        .next()
        .await?
        .map(|row| row.get::<Option<i64>>(0))
        .transpose()?
        .flatten();
    drop(rows);
    if let Some(total) = available {
        return Ok(Some(total));
    }
    let total = bootstrap(connection).await?;
    if total.is_none() {
        tracing::warn!("recording byte total unavailable; legacy accounting uses ownership query");
    }
    connection
        .execute(
            "INSERT INTO recording_legacy_byte_total(singleton,total_bytes) VALUES (1,?1)
            ON CONFLICT(singleton) DO UPDATE SET total_bytes=excluded.total_bytes",
            [total],
        )
        .await?;
    Ok(total)
}

async fn initialize_unowned_total(
    connection: &turso::Connection,
    legacy_total: Option<i64>,
) -> Result<()> {
    let mut rows = connection
        .query(
            "SELECT total_bytes FROM recording_unowned_byte_total WHERE singleton=1",
            (),
        )
        .await?;
    let available = rows
        .next()
        .await?
        .map(|row| row.get::<Option<i64>>(0))
        .transpose()?
        .flatten();
    drop(rows);
    if available.is_some() {
        return Ok(());
    }
    let named = super::has_active_recording_allocations(connection).await?;
    let unowned = if !named {
        legacy_total
    } else {
        bootstrap_unowned(connection).await?
    };
    if unowned.is_none() {
        tracing::warn!("unowned recording byte total unavailable; legacy accounting uses scan");
    }
    connection
        .execute(
            "INSERT INTO recording_unowned_byte_total(singleton,total_bytes) VALUES (1,?1)
            ON CONFLICT(singleton) DO UPDATE SET total_bytes=excluded.total_bytes",
            [unowned],
        )
        .await?;
    Ok(())
}

async fn bootstrap_unowned(connection: &turso::Connection) -> Result<Option<i64>> {
    const STARTUP_ROW_LIMIT: usize = 1_000_000;
    const STARTUP_BUDGET: Duration = Duration::from_secs(2);
    let began = Instant::now();
    let mut rows = connection
        .query(
            "SELECT r.path, r.file_bytes FROM recording_files AS r
             WHERE NOT EXISTS (
                 SELECT 1 FROM storage_volume_allocations AS a
                 WHERE a.kind = 'recording' AND a.object_id = r.id AND a.state != 'cancelled'
             )",
            (),
        )
        .await?;
    let mut candidates = Vec::new();
    for _ in 0..STARTUP_ROW_LIMIT {
        let Some(row) = rows.next().await? else {
            drop(rows);
            return sum_bootstrap_unowned(connection, candidates, began, STARTUP_BUDGET).await;
        };
        if began.elapsed() >= STARTUP_BUDGET {
            return Ok(None);
        }
        let Some(bytes) = row.get::<i64>(1).ok().filter(|bytes| *bytes >= 0) else {
            return Ok(None);
        };
        let Ok(path) = row.get::<String>(0) else {
            return Ok(None);
        };
        candidates.push((path, bytes));
    }
    Ok(None)
}

async fn sum_bootstrap_unowned(
    connection: &turso::Connection,
    candidates: Vec<(String, i64)>,
    began: Instant,
    budget: Duration,
) -> Result<Option<i64>> {
    if candidates.is_empty() {
        return Ok(Some(0));
    }
    if candidates.len() <= 8 {
        let mut total = 0_i64;
        for (path, file_bytes) in candidates {
            if began.elapsed() >= budget {
                return Ok(None);
            }
            let normalized = path.replace('\\', "/");
            let mut matched = connection
                .query(
                    "SELECT 1 FROM storage_volume_allocations
                     WHERE kind='recording' AND destination_path=?1 COLLATE NOCASE AND state!='cancelled' LIMIT 1",
                    [normalized],
                )
                .await?;
            let owned = matched.next().await?.is_some();
            drop(matched);
            if !owned {
                let Some(next) = total.checked_add(file_bytes) else {
                    return Ok(None);
                };
                total = next;
            }
        }
        return Ok(Some(total));
    }
    let mut paths = std::collections::HashSet::new();
    let mut alloc_rows = connection
        .query(
            "SELECT destination_path FROM storage_volume_allocations
             WHERE kind='recording' AND state!='cancelled'",
            (),
        )
        .await?;
    for _ in 0..1_000_000 {
        let Some(row) = alloc_rows.next().await? else {
            drop(alloc_rows);
            let mut total = Some(0_i64);
            for (path, file_bytes) in candidates {
                if !paths.contains(&path.replace('\\', "/").to_ascii_lowercase()) {
                    total = total.and_then(|acc| acc.checked_add(file_bytes));
                }
            }
            return Ok(total);
        };
        if began.elapsed() >= budget {
            return Ok(None);
        }
        let Ok(path) = row.get::<Option<String>>(0) else {
            return Ok(None);
        };
        if let Some(path) = path {
            paths.insert(path.replace('\\', "/").to_ascii_lowercase());
        }
    }
    Ok(None)
}

async fn bootstrap(connection: &turso::Connection) -> Result<Option<i64>> {
    let began = Instant::now();
    let mut total = Some(0_i64);
    let mut rows = connection
        .query("SELECT file_bytes FROM recording_files", ())
        .await?;
    for _ in 0..1_000_000 {
        let Some(row) = rows.next().await? else {
            return Ok(total);
        };
        if began.elapsed() >= Duration::from_secs(2) {
            return Ok(None);
        }
        // An unavailable global total must not reject representable named/legacy accounting.
        let bytes = row.get::<i64>(0).ok().filter(|bytes| *bytes >= 0);
        total = total
            .zip(bytes)
            .and_then(|(total, bytes)| total.checked_add(bytes));
        if total.is_none() {
            return Ok(None);
        }
    }
    Ok(if rows.next().await?.is_none() {
        total
    } else {
        None
    })
}

async fn install_triggers(connection: &turso::Connection) -> Result<()> {
    // ponytail: Maintain exact totals in triggers; recompute on rare allocation rewrites via NULL.
    connection
        .execute_batch(
            "CREATE TRIGGER IF NOT EXISTS recording_byte_total_insert
                AFTER INSERT ON recording_files BEGIN
                UPDATE recording_legacy_byte_total SET total_bytes=CASE
                    WHEN total_bytes IS NULL OR typeof(NEW.file_bytes)!='integer' OR NEW.file_bytes<0 THEN NULL
                    WHEN total_bytes>9223372036854775807-NEW.file_bytes THEN NULL
                    ELSE total_bytes+NEW.file_bytes END WHERE singleton=1; END;
            CREATE TRIGGER IF NOT EXISTS recording_byte_total_update AFTER UPDATE OF file_bytes ON recording_files BEGIN
                UPDATE recording_legacy_byte_total SET total_bytes=CASE
                    WHEN total_bytes IS NULL OR typeof(NEW.file_bytes)!='integer' OR NEW.file_bytes<0
                        OR typeof(OLD.file_bytes)!='integer' OR OLD.file_bytes<0 OR total_bytes<OLD.file_bytes THEN NULL
                    WHEN total_bytes-OLD.file_bytes>9223372036854775807-NEW.file_bytes THEN NULL
                    ELSE total_bytes-OLD.file_bytes+NEW.file_bytes END WHERE singleton=1; END;
            CREATE TRIGGER IF NOT EXISTS recording_byte_total_delete AFTER DELETE ON recording_files BEGIN
                UPDATE recording_legacy_byte_total SET total_bytes=CASE
                    WHEN total_bytes IS NULL OR typeof(OLD.file_bytes)!='integer' OR OLD.file_bytes<0
                        OR total_bytes<OLD.file_bytes THEN NULL ELSE total_bytes-OLD.file_bytes END WHERE singleton=1; END;",
        )
        .await?;
    connection.execute_batch(UNOWNED_TRIGGERS_SQL).await?;
    Ok(())
}

pub(super) async fn read(connection: &turso::Connection) -> Result<Option<u64>> {
    let mut rows = match connection
        .query(
            "SELECT total_bytes FROM recording_legacy_byte_total WHERE singleton=1",
            (),
        )
        .await
    {
        Ok(rows) => rows,
        Err(error) if error.to_string().contains("no such table") => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let total = rows
        .next()
        .await?
        .context("recording byte total missing")?
        .get::<Option<i64>>(0)?;
    total
        .map(|bytes| super::to_u64(bytes, "recording byte total"))
        .transpose()
}

const READ_UNOWNED_SQL: &str =
    "SELECT total_bytes FROM recording_unowned_byte_total WHERE singleton=1";

pub(super) async fn read_unowned_cached(
    connection: &turso::Connection,
    stmt_cache: &mut super::super::super::StatementCache,
) -> Result<UnownedTotal> {
    let row = match stmt_cache
        .query_optional_row(connection, READ_UNOWNED_SQL, ())
        .await
    {
        Ok(row) => row,
        Err(error) if error.to_string().contains("no such table") => {
            return Ok(UnownedTotal::Missing);
        }
        Err(error) => return Err(error),
    };
    let total = row
        .context("recording unowned byte total missing")?
        .get::<Option<i64>>(0)?;
    match total {
        Some(bytes) => Ok(UnownedTotal::Available(super::to_u64(
            bytes,
            "recording unowned byte total",
        )?)),
        None => Ok(UnownedTotal::Unavailable),
    }
}

pub(super) async fn store_unowned(connection: &turso::Connection, total: u64) -> Result<()> {
    let Ok(total) = i64::try_from(total) else {
        return Ok(());
    };
    connection
        .execute(
            "UPDATE recording_unowned_byte_total SET total_bytes=?1
             WHERE singleton=1 AND total_bytes IS NULL",
            [total],
        )
        .await?;
    Ok(())
}
