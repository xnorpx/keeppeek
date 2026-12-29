use anyhow::{Context, Result};

async fn seed(connection: &turso::Connection) -> Result<()> {
    connection.execute_batch(r"CREATE TABLE recording_files (
        id TEXT PRIMARY KEY,path TEXT NOT NULL,file_bytes INTEGER NOT NULL,protected INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE storage_volume_allocations (
        operation TEXT PRIMARY KEY,kind TEXT,state TEXT,object_id TEXT,destination_path TEXT);
        INSERT INTO recording_files VALUES ('a','c:\store\a.mp4',10,0),('b','b.mp4',20,0);").await?;
    Ok(())
}

async fn total(connection: &turso::Connection) -> Result<Option<i64>> {
    let mut rows = connection
        .query(
            "SELECT total_bytes FROM recording_legacy_byte_total WHERE singleton=1",
            (),
        )
        .await?;
    Ok(rows
        .next()
        .await?
        .context("recording byte total missing")?
        .get(0)?)
}

async fn unowned_total(connection: &turso::Connection) -> Result<Option<i64>> {
    let mut rows = connection
        .query(
            "SELECT total_bytes FROM recording_unowned_byte_total WHERE singleton=1",
            (),
        )
        .await?;
    Ok(rows
        .next()
        .await?
        .context("recording unowned byte total missing")?
        .get(0)?)
}

#[test]
fn legacy_byte_total_bootstraps_tracks_changes_and_rolls_back() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        super::initialize(&connection).await?;
        assert_eq!(total(&connection).await?, Some(30));
        assert_eq!(super::legacy_bytes(&connection).await?, 30);
        connection
            .execute_batch(
                "INSERT INTO recording_files VALUES ('c','c.mp4',30,0);
            UPDATE recording_files SET file_bytes=25 WHERE id='b';
            DELETE FROM recording_files WHERE id='a';",
            )
            .await?;
        assert_eq!(total(&connection).await?, Some(55));
        assert_eq!(super::legacy_bytes(&connection).await?, 55);
        connection
            .execute_batch(
                "BEGIN IMMEDIATE; UPDATE recording_files SET file_bytes=1000 WHERE id='b';",
            )
            .await?;
        assert_eq!(total(&connection).await?, Some(1030));
        connection.execute_batch("ROLLBACK").await?;
        assert_eq!(total(&connection).await?, Some(55));
        connection
            .execute_batch("UPDATE recording_files SET file_bytes=9223372036854775807 WHERE id='b'")
            .await?;
        assert_eq!(total(&connection).await?, None);
        assert!(
            super::legacy_bytes(&connection).await.is_err(),
            "legacy sum overflow must fail closed"
        );
        connection
            .execute_batch("UPDATE recording_files SET file_bytes=25 WHERE id='b'")
            .await?;
        assert_eq!(super::legacy_bytes(&connection).await?, 55);
        anyhow::Ok(())
    })
}

#[test]
fn legacy_byte_total_preserves_named_id_path_and_cancellation_ownership() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        super::initialize(&connection).await?;
        connection
            .execute_batch(
                "INSERT INTO storage_volume_allocations VALUES
            ('export','export','reserved','a','c:/store/a.mp4');",
            )
            .await?;
        assert_eq!(super::legacy_bytes(&connection).await?, 30);
        connection
            .execute_batch(
                "INSERT INTO storage_volume_allocations VALUES
            ('named','recording','reserved','a','unrelated.mp4');",
            )
            .await?;
        assert_eq!(super::legacy_bytes(&connection).await?, 20);
        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET state='cancelled' WHERE operation='named'",
            )
            .await?;
        assert_eq!(super::legacy_bytes(&connection).await?, 30);
        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET state='published',object_id='other',
            destination_path='C:/STORE/A.MP4' WHERE operation='named'",
            )
            .await?;
        assert_eq!(super::legacy_bytes(&connection).await?, 20);
        connection
            .execute_batch("UPDATE recording_files SET path='renamed.mp4' WHERE id='a'")
            .await?;
        assert_eq!(super::legacy_bytes(&connection).await?, 30);
        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET object_id='b' WHERE operation='named'",
            )
            .await?;
        assert_eq!(super::legacy_bytes(&connection).await?, 10);
        assert_eq!(total(&connection).await?, Some(30));
        anyhow::Ok(())
    })
}

#[test]
fn legacy_byte_total_survives_native_catalog_reopen() -> Result<()> {
    let root = std::env::temp_dir().join(format!("legacy-byte-total-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let path = root.join("catalog.db");
    let path = path.to_str().context("fixture path not UTF-8")?;
    let result = pollster::block_on(async {
        let database = turso::Builder::new_local(path).build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        super::initialize(&connection).await?;
        connection
            .execute_batch("UPDATE recording_files SET file_bytes=45 WHERE id='b'")
            .await?;
        assert_eq!(total(&connection).await?, Some(55));
        drop(connection);
        drop(database);
        let database = turso::Builder::new_local(path).build().await?;
        let connection = database.connect()?;
        super::initialize(&connection).await?;
        assert_eq!(total(&connection).await?, Some(55));
        assert_eq!(super::legacy_bytes(&connection).await?, 55);
        anyhow::Ok(())
    });
    anyhow::ensure!(
        root.canonicalize()?
            .starts_with(std::env::temp_dir().canonicalize()?),
        "fixture left the temporary directory"
    );
    std::fs::remove_dir_all(&root)?;
    result
}

#[test]
fn legacy_byte_total_overflow_does_not_reject_representable_named_ownership() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        connection.execute_batch("UPDATE recording_files SET file_bytes=9223372036854775807 WHERE id='a';
            UPDATE recording_files SET file_bytes=1 WHERE id='b';
            INSERT INTO storage_volume_allocations VALUES ('named','recording','published','a','unused.mp4');").await?;
        super::initialize(&connection).await?;
        assert_eq!(total(&connection).await?, None);
        assert_eq!(super::legacy_bytes(&connection).await?, 1);
        connection
            .execute_batch("UPDATE recording_files SET file_bytes=2 WHERE id='b'")
            .await?;
        assert_eq!(super::legacy_bytes(&connection).await?, 2);
        anyhow::Ok(())
    })
}

#[test]
fn legacy_byte_total_replacement_avoids_intermediate_overflow() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        super::initialize(&connection).await?;
        connection
            .execute_batch("UPDATE recording_files SET file_bytes=9223372036854775787 WHERE id='a'")
            .await?;
        assert_eq!(total(&connection).await?, Some(i64::MAX));
        connection
            .execute_batch("UPDATE recording_files SET file_bytes=9223372036854775786 WHERE id='a'")
            .await?;
        assert_eq!(total(&connection).await?, Some(i64::MAX - 1));
        connection
            .execute_batch("UPDATE recording_files SET file_bytes=9223372036854775787 WHERE id='a'")
            .await?;
        assert_eq!(total(&connection).await?, Some(i64::MAX));
        assert_eq!(
            super::legacy_bytes(&connection).await?,
            u64::try_from(i64::MAX)?
        );
        anyhow::Ok(())
    })
}

#[test]
fn legacy_byte_total_initialization_rolls_back_failed_schema_installation() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        connection
            .execute_batch(
                "ALTER TABLE storage_volume_allocations RENAME COLUMN kind TO broken_kind",
            )
            .await?;
        assert!(super::initialize(&connection).await.is_err());
        assert!(connection.is_autocommit()?);
        let mut rows = connection
            .query(
                "SELECT 1 FROM sqlite_master WHERE name='recording_legacy_byte_total'",
                (),
            )
            .await?;
        assert!(
            rows.next().await?.is_none(),
            "failed initialization left a stale total"
        );
        anyhow::Ok(())
    })
}

#[test]
fn legacy_bytes_with_thousands_of_named_recordings_completes_well_below_busy_timeout() -> Result<()>
{
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        connection.execute_batch(
            "CREATE TABLE recording_files (
                id TEXT PRIMARY KEY,path TEXT NOT NULL,file_bytes INTEGER NOT NULL,protected INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE storage_volume_allocations (
                operation TEXT PRIMARY KEY,kind TEXT NOT NULL,state TEXT NOT NULL,
                object_id TEXT NOT NULL,destination_path TEXT NOT NULL COLLATE NOCASE UNIQUE,
                UNIQUE (kind, object_id));
            CREATE INDEX storage_active_recording_allocations ON storage_volume_allocations(kind, object_id)
                WHERE kind='recording' AND state!='cancelled';
            CREATE INDEX storage_active_recording_paths ON storage_volume_allocations(kind, destination_path COLLATE NOCASE)
                WHERE kind='recording' AND state!='cancelled';",
        ).await?;
        connection.execute_batch("BEGIN IMMEDIATE").await?;
        for batch in 0..16 {
            let start = batch * 250;
            let end = start + 250;
            let mut files_sql = String::from("INSERT INTO recording_files VALUES ");
            let mut allocs_sql = String::from("INSERT INTO storage_volume_allocations VALUES ");
            for idx in start..end {
                if idx > start {
                    files_sql.push(',');
                    allocs_sql.push(',');
                }
                use std::fmt::Write as _;
                write!(
                    files_sql,
                    "('rec-{idx:04}', 'C:\\keeppeek-test\\media\\rec-{idx:04}.mp4', 1024, 0)"
                )?;
                write!(
                    allocs_sql,
                    "('op-{idx:04}', 'recording', 'published', 'rec-{idx:04}', 'C:/keeppeek-test/media/rec-{idx:04}.mp4')"
                )?;
            }
            connection.execute_batch(&files_sql).await?;
            connection.execute_batch(&allocs_sql).await?;
        }
        connection
            .execute(
                "INSERT INTO recording_files VALUES ('legacy-1', 'C:\\legacy.mp4', 42, 0)",
                (),
            )
            .await?;
        connection.execute_batch("COMMIT").await?;
        let started = std::time::Instant::now();
        let bytes = super::legacy_bytes(&connection).await?;
        let elapsed = started.elapsed();
        assert_eq!(bytes, 42);
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "legacy_bytes across 4000 named allocations took {elapsed:?}"
        );
        anyhow::Ok(())
    })
}

#[test]
fn initialize_upgrades_legacy_active_allocation_index_to_include_object_id() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        connection
            .execute_batch(
                "CREATE INDEX storage_active_recording_allocations ON storage_volume_allocations(kind)
                     WHERE kind='recording' AND state!='cancelled';",
            )
            .await?;
        super::initialize(&connection).await?;
        let mut rows = connection
            .query(
                "SELECT sql FROM sqlite_schema WHERE type = 'index' AND name = 'storage_active_recording_allocations'",
                (),
            )
            .await?;
        let sql: String = rows
            .next()
            .await?
            .context("missing upgraded index")?
            .get(0)?;
        assert!(
            sql.contains("object_id"),
            "expected upgraded index to include object_id, got: {sql}"
        );
        let mut path_rows = connection
            .query(
                "SELECT sql FROM sqlite_schema WHERE type = 'index' AND name = 'storage_active_recording_paths'",
                (),
            )
            .await?;
        let path_sql: String = path_rows
            .next()
            .await?
            .context("missing path ownership index")?
            .get(0)?;
        assert!(
            path_sql.contains("destination_path"),
            "expected path index to include destination_path, got: {path_sql}"
        );
        anyhow::Ok(())
    })
}

#[test]
fn unowned_byte_total_stays_exact_across_named_lifecycle_and_retirement() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        connection.execute_batch(
            "CREATE TABLE recording_files (
                id TEXT PRIMARY KEY,path TEXT NOT NULL,file_bytes INTEGER NOT NULL,protected INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE storage_volume_allocations (
                operation TEXT PRIMARY KEY,kind TEXT NOT NULL,state TEXT NOT NULL,
                object_id TEXT NOT NULL,destination_path TEXT NOT NULL COLLATE NOCASE UNIQUE,
                bytes INTEGER NOT NULL,materialized_bytes INTEGER NOT NULL DEFAULT 0,
                UNIQUE (kind, object_id));",
        ).await?;
        super::initialize(&connection).await?;
        assert_eq!(unowned_total(&connection).await?, Some(0));

        connection
            .execute_batch(
                "INSERT INTO storage_volume_allocations VALUES
                    ('op-1','recording','reserved','rec-1','D:/media/rec-1.mp4',100,0);",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, Some(0));

        connection
            .execute_batch(
                "INSERT INTO recording_files VALUES ('rec-1','D:\\media\\rec-1.mp4',0,0);",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, Some(0));

        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET bytes=500, materialized_bytes=256 WHERE operation='op-1';
                 UPDATE recording_files SET file_bytes=256 WHERE id='rec-1';",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, Some(0));

        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET state='published', bytes=256 WHERE operation='op-1';
                 UPDATE recording_files SET file_bytes=256 WHERE id='rec-1';",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, Some(0));
        assert_eq!(super::legacy_bytes(&connection).await?, 0);

        connection
            .execute_batch(
                "BEGIN IMMEDIATE;
                 UPDATE storage_volume_allocations SET state='cancelled' WHERE operation='op-1';
                 DELETE FROM recording_files WHERE id='rec-1';
                 COMMIT;",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, Some(0));
        assert_eq!(super::legacy_bytes(&connection).await?, 0);
        anyhow::Ok(())
    })
}

#[test]
fn unowned_byte_total_handles_cancel_without_delete_abandoned_reservation_and_upgrade() -> Result<()>
{
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        connection
            .execute_batch(
                "CREATE TABLE recording_legacy_byte_total (
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                    total_bytes INTEGER CHECK(total_bytes IS NULL OR (typeof(total_bytes)='integer' AND total_bytes>=0))
                );
                INSERT INTO recording_legacy_byte_total VALUES (1, 30);
                INSERT INTO storage_volume_allocations VALUES
                    ('op-a','recording','published','a','c:/store/a.mp4'),
                    ('op-abandoned','recording','reserved','missing','c:/store/missing.mp4');",
            )
            .await?;
        super::initialize(&connection).await?;
        assert_eq!(unowned_total(&connection).await?, Some(20));
        assert_eq!(super::legacy_bytes(&connection).await?, 20);

        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET state='cancelled' WHERE operation='op-abandoned';",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, Some(20));

        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET state='cancelled' WHERE operation='op-a';",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, Some(30));
        assert_eq!(super::legacy_bytes(&connection).await?, 30);
        anyhow::Ok(())
    })
}

#[test]
fn initialize_upgrades_kind_prefixed_active_allocation_indexes_to_single_key_seeks() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        seed(&connection).await?;
        connection
            .execute_batch(
                "CREATE INDEX storage_active_recording_allocations ON storage_volume_allocations(kind, object_id)
                     WHERE kind='recording' AND state!='cancelled';
                 CREATE INDEX storage_active_recording_paths ON storage_volume_allocations(kind, destination_path COLLATE NOCASE)
                     WHERE kind='recording' AND state!='cancelled';",
            )
            .await?;
        super::initialize(&connection).await?;
        for (name, required) in [
            ("storage_active_recording_allocations", "object_id"),
            ("storage_active_recording_paths", "destination_path"),
        ] {
            let mut rows = connection
                .query(
                    "SELECT sql FROM sqlite_schema WHERE type = 'index' AND name = ?1",
                    [name],
                )
                .await?;
            let sql: String = rows
                .next()
                .await?
                .context("missing upgraded index")?
                .get(0)?;
            assert!(
                sql.contains(required) && !sql.contains("(kind"),
                "expected single-key `{required}` index for `{name}`, got: {sql}"
            );
        }
        anyhow::Ok(())
    })
}

#[test]
fn legacy_bytes_with_ten_thousand_initialized_named_recordings_is_constant_time() -> Result<()> {
    pollster::block_on(async {
        let database = turso::Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        connection.execute_batch(
            "CREATE TABLE recording_files (
                id TEXT PRIMARY KEY,path TEXT NOT NULL,file_bytes INTEGER NOT NULL,protected INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE storage_volume_allocations (
                operation TEXT PRIMARY KEY,kind TEXT NOT NULL,state TEXT NOT NULL,
                object_id TEXT NOT NULL,destination_path TEXT NOT NULL COLLATE NOCASE UNIQUE,
                UNIQUE (kind, object_id));",
        ).await?;
        super::initialize(&connection).await?;
        connection.execute_batch("BEGIN IMMEDIATE").await?;
        for batch in 0..40 {
            let start = batch * 250;
            let end = start + 250;
            let mut allocs_sql = String::from("INSERT INTO storage_volume_allocations VALUES ");
            let mut files_sql = String::from("INSERT INTO recording_files VALUES ");
            for idx in start..end {
                if idx > start {
                    allocs_sql.push(',');
                    files_sql.push(',');
                }
                use std::fmt::Write as _;
                write!(
                    allocs_sql,
                    "('op-{idx:05}', 'recording', 'reserved', 'rec-{idx:05}', 'C:/keeppeek-test/media/rec-{idx:05}.mp4')"
                )?;
                write!(
                    files_sql,
                    "('rec-{idx:05}', 'C:\\keeppeek-test\\media\\rec-{idx:05}.mp4', 1024, 0)"
                )?;
            }
            connection.execute_batch(&allocs_sql).await?;
            connection.execute_batch(&files_sql).await?;
            connection
                .execute_batch(
                    "UPDATE storage_volume_allocations SET state='published' WHERE state='reserved'",
                )
                .await?;
        }
        connection
            .execute(
                "INSERT INTO recording_files VALUES ('legacy-1', 'C:\\legacy.mp4', 42, 0)",
                (),
            )
            .await?;
        connection.execute_batch("COMMIT").await?;

        let scanned = super::scan_legacy_bytes(&connection).await?;
        assert!(matches!(scanned, super::LegacyBytesScan::Total(42)));

        assert_eq!(unowned_total(&connection).await?, Some(42));
        let started = std::time::Instant::now();
        for _ in 0..100 {
            assert_eq!(super::legacy_bytes(&connection).await?, 42);
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(100),
            "100 initialized legacy_bytes calls across 10k named rows took {elapsed:?}"
        );
        anyhow::Ok(())
    })
}

async fn setup_indexed_trigger_db() -> Result<turso::Connection> {
    let database = turso::Builder::new_local(":memory:").build().await?;
    let connection = database.connect()?;
    connection.execute_batch(
        "CREATE TABLE recording_files (
            id TEXT PRIMARY KEY,path TEXT NOT NULL,file_bytes INTEGER NOT NULL,protected INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE storage_volume_allocations (
            operation TEXT PRIMARY KEY,kind TEXT NOT NULL,state TEXT NOT NULL,
            object_id TEXT NOT NULL,destination_path TEXT NOT NULL COLLATE NOCASE UNIQUE,
            UNIQUE (kind, object_id));",
    ).await?;
    super::initialize(&connection).await?;
    Ok(connection)
}

async fn assert_dml_has_no_full_scan_rewind(
    connection: &turso::Connection,
    sql: &str,
) -> Result<()> {
    let mut rows = connection.query(sql, ()).await?;
    let mut open_cursors = std::collections::HashMap::<i64, String>::new();
    while let Some(row) = rows.next().await? {
        let opcode: String = row.get(1)?;
        let p1: i64 = row.get(2)?;
        let comment = match row.get_value(7)? {
            turso::Value::Text(text) => text,
            _ => String::new(),
        };
        if opcode == "OpenRead" {
            open_cursors.insert(p1, comment);
        } else if opcode == "Rewind" {
            let target = open_cursors.get(&p1).map(String::as_str).unwrap_or("");
            assert!(
                !target.contains("recording_files")
                    && !target.contains("storage_volume_allocations")
                    && !target.contains("storage_active_recording_")
                    && !target.contains("storage_recording_normalized_path"),
                "unexpected full scan Rewind on `{target}` in `{sql}`"
            );
        }
    }
    Ok(())
}

#[test]
fn unowned_trigger_lookups_use_indexes_instead_of_table_scans() -> Result<()> {
    pollster::block_on(async {
        let connection = setup_indexed_trigger_db().await?;
        for (sql, expected_term) in [
            (
                "EXPLAIN QUERY PLAN SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND object_id='r1' AND state!='cancelled'",
                "object_id=?",
            ),
            (
                "EXPLAIN QUERY PLAN SELECT 1 FROM storage_volume_allocations WHERE kind='recording' AND destination_path=replace('C:\\a.mp4',char(92),'/') COLLATE NOCASE AND state!='cancelled'",
                "destination_path=?",
            ),
            (
                "EXPLAIN QUERY PLAN SELECT 1 FROM recording_files WHERE id='r1'",
                "id=?",
            ),
            (
                "EXPLAIN QUERY PLAN SELECT 1 FROM recording_files WHERE replace(path,char(92),'/') COLLATE NOCASE='C:/a.mp4'",
                "storage_recording_normalized_path",
            ),
        ] {
            let mut rows = connection.query(sql, ()).await?;
            let mut details = Vec::new();
            while let Some(row) = rows.next().await? {
                details.push(row.get::<String>(3)?);
            }
            let plan = details.join(" | ");
            assert!(
                !plan.contains("SCAN ") && plan.contains(expected_term),
                "expected index search with `{expected_term}` for `{sql}`, got query plan: {plan}"
            );
        }
        for sql in [
            "EXPLAIN INSERT INTO storage_volume_allocations VALUES ('op-x','recording','reserved','rec-x','C:/x.mp4')",
            "EXPLAIN INSERT INTO recording_files VALUES ('rec-x','C:\\x.mp4',1024,0)",
            "EXPLAIN UPDATE recording_files SET file_bytes=2048 WHERE id='rec-x'",
            "EXPLAIN UPDATE recording_files SET path='C:\\y.mp4' WHERE id='rec-x'",
            "EXPLAIN UPDATE storage_volume_allocations SET state='published' WHERE operation='op-x'",
            "EXPLAIN UPDATE storage_volume_allocations SET state='cancelled' WHERE operation='op-x'",
            "EXPLAIN DELETE FROM recording_files WHERE id='rec-x'",
        ] {
            assert_dml_has_no_full_scan_rewind(&connection, sql).await?;
        }
        anyhow::Ok(())
    })
}

#[test]
fn unowned_triggers_handle_updates_deletes_rewrites_and_overflow() -> Result<()> {
    pollster::block_on(async {
        let connection = setup_indexed_trigger_db().await?;
        connection.execute_batch(
            "INSERT INTO recording_files VALUES ('u1', 'C:\\u1.mp4', 100, 0);
             UPDATE recording_files SET file_bytes = 250 WHERE id = 'u1';
             INSERT INTO storage_volume_allocations VALUES ('op-a','recording','published','r1','C:/r1.mp4');
             INSERT INTO recording_files VALUES ('r1', 'C:\\r1.mp4', 400, 0);
             INSERT INTO recording_files VALUES ('r1-alias', 'C:\\r1.mp4', 50, 0);",
        ).await?;
        assert_eq!(unowned_total(&connection).await?, Some(250));

        // Cancelling op-a while r1-alias shares its path must invalidate cache -> NULL.
        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET state='cancelled' WHERE operation='op-a';",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, None);
        assert_eq!(super::legacy_bytes(&connection).await?, 700);
        assert_eq!(unowned_total(&connection).await?, Some(700));

        // Re-reserving op-a (cancelled->reserved) and deleting active allocation -> NULL -> self-heal.
        connection
            .execute_batch(
                "UPDATE storage_volume_allocations SET state='reserved' WHERE operation='op-a';",
            )
            .await?;
        assert_eq!(unowned_total(&connection).await?, None);
        connection
            .execute_batch("DELETE FROM storage_volume_allocations WHERE operation='op-a';")
            .await?;
        assert_eq!(unowned_total(&connection).await?, None);
        assert_eq!(super::legacy_bytes(&connection).await?, 700);

        // Overflow on cancel (u1 + near-max file_bytes) must set cache to NULL.
        connection.execute_batch(
            "INSERT INTO storage_volume_allocations VALUES ('op-big','recording','reserved','big','C:/big.mp4');
             INSERT INTO recording_files VALUES ('big', 'C:\\big.mp4', 9223372036854775807, 0);
             UPDATE storage_volume_allocations SET state='cancelled' WHERE operation='op-big';",
        ).await?;
        assert_eq!(unowned_total(&connection).await?, None);
        anyhow::Ok(())
    })
}

#[test]
fn initialize_degrades_on_corrupt_named_row_and_legacy_bytes_tolerates_read_only() -> Result<()> {
    pollster::block_on(async {
        let dir = crate::storage::catalog::tests::test_dir("unowned-readonly");
        let path = dir.join("catalog.db");
        let database = turso::Builder::new_local(path.to_str().unwrap())
            .build()
            .await?;
        let conn = database.connect()?;
        seed(&conn).await?;
        conn.execute_batch(
            "INSERT INTO storage_volume_allocations VALUES ('op-1','recording','published','own','C:/own.mp4');
             INSERT INTO recording_files VALUES ('own','C:\\own.mp4',100,0),('bad','C:\\bad.mp4',-5,0);",
        ).await?;
        // Named catalog with negative file_bytes must still initialize cleanly (total_bytes = NULL).
        super::initialize(&conn).await?;
        assert_eq!(unowned_total(&conn).await?, None);

        conn.execute_batch("DELETE FROM recording_files WHERE id='bad';")
            .await?;
        conn.execute_batch(
            "UPDATE recording_unowned_byte_total SET total_bytes=NULL WHERE singleton=1;",
        )
        .await?;
        let ro_conn = database.connect()?;
        ro_conn.execute_batch("PRAGMA query_only = 1").await?;
        // Read-only connection cannot persist store_unowned, yet still returns exact count without error.
        assert_eq!(super::legacy_bytes(&ro_conn).await?, 30);

        // Concurrent write lock past busy_timeout also degrades cleanly without failing the read.
        conn.execute_batch("BEGIN IMMEDIATE").await?;
        let blocked_conn = database.connect()?;
        blocked_conn.busy_timeout(std::time::Duration::from_millis(10))?;
        assert_eq!(super::legacy_bytes(&blocked_conn).await?, 30);
        conn.execute_batch("ROLLBACK").await?;

        drop((blocked_conn, ro_conn, conn, database));
        std::fs::remove_dir_all(dir).unwrap();
        anyhow::Ok(())
    })
}

#[test]
fn scan_legacy_bytes_detects_overflow_and_negative_totals() -> Result<()> {
    pollster::block_on(async {
        let connection = setup_indexed_trigger_db().await?;
        connection
            .execute_batch(
                "INSERT INTO recording_files VALUES
                    ('max-1', 'C:\\max1.mp4', 9223372036854775807, 0),
                    ('plus-1', 'C:\\plus1.mp4', 100, 0);",
            )
            .await?;
        assert!(matches!(
            super::scan_legacy_bytes(&connection).await?,
            super::LegacyBytesScan::Overflow
        ));

        connection
            .execute_batch(
                "DELETE FROM recording_files;
                 INSERT INTO recording_files VALUES ('neg-1', 'C:\\neg1.mp4', -1, 0);",
            )
            .await?;
        assert!(matches!(
            super::scan_legacy_bytes(&connection).await?,
            super::LegacyBytesScan::Negative
        ));
        anyhow::Ok(())
    })
}
