//! Admits one current image for volume-local pressure without erasing event metadata.

use super::super::{Location, bump_revision};

pub(super) async fn initialize(connection: &turso::Connection) -> anyhow::Result<()> {
    connection
        .execute_batch(
            "CREATE TRIGGER IF NOT EXISTS storage_image_retirement_protection_fence
        BEFORE UPDATE OF protected ON recording_files WHEN NEW.protected=1 AND OLD.protected=0
        AND EXISTS(SELECT 1 FROM recording_event_keyframes k
            JOIN storage_event_images i ON i.event_id=k.event_id AND i.active=1
            JOIN storage_volume_allocations a ON a.kind='thumbnail' AND a.object_id=i.object_id
            JOIN storage_image_retirements r ON r.operation=a.operation
            WHERE k.recording_id=OLD.id AND r.complete=0)
        BEGIN SELECT RAISE(ABORT,'image retirement owns this evidence'); END;
        CREATE TRIGGER IF NOT EXISTS storage_image_retirement_link_insert_fence
        BEFORE INSERT ON recording_event_keyframes
        WHEN EXISTS(SELECT 1 FROM recording_files f
            JOIN storage_event_images i ON i.event_id=NEW.event_id AND i.active=1
            JOIN storage_volume_allocations a ON a.kind='thumbnail' AND a.object_id=i.object_id
            JOIN storage_image_retirements r ON r.operation=a.operation
            WHERE f.id=NEW.recording_id AND f.protected=1 AND r.complete=0)
        BEGIN SELECT RAISE(ABORT,'image retirement owns this evidence'); END;
        CREATE TRIGGER IF NOT EXISTS storage_image_retirement_link_update_fence
        BEFORE UPDATE ON recording_event_keyframes
        WHEN EXISTS(SELECT 1 FROM recording_files f
            JOIN storage_event_images i ON i.event_id=NEW.event_id AND i.active=1
            JOIN storage_volume_allocations a ON a.kind='thumbnail' AND a.object_id=i.object_id
            JOIN storage_image_retirements r ON r.operation=a.operation
            WHERE f.id=NEW.recording_id AND f.protected=1 AND r.complete=0)
        BEGIN SELECT RAISE(ABORT,'image retirement owns this evidence'); END;",
        )
        .await?;
    Ok(())
}

const SPARSE_VOLUME_THUMBNAILS_MAX: i64 = 256;

// Split the move OR condition into two partial-index subqueries so each seeks cleanly.
const IMAGE_PRESSURE_FENCES_SQL: &str = "
    AND NOT EXISTS(SELECT 1 FROM storage_image_retirements r WHERE r.operation=a.operation)
    AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.kind='thumbnail' AND m.object_id=i.object_id AND m.phase NOT IN ('complete','cancelled'))
    AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.kind='thumbnail' AND m.object_id=i.object_id AND m.receipt_acknowledged=0)
    AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.source_operation=a.operation AND m.phase IN ('published','retiring','complete'))
    AND NOT EXISTS(SELECT 1 FROM recording_event_keyframes k JOIN recording_files f ON f.id=k.recording_id WHERE k.event_id=i.event_id AND f.protected=1)";

fn dense_candidate_query_sql() -> String {
    // CROSS JOIN pins storage_event_images first so Turso walks pressure order without sorting.
    // Join on object_id (not operation) so thumbnails moved to another volume remain eligible.
    format!(
        "SELECT a.operation FROM storage_event_images i INDEXED BY storage_event_image_pressure_order
        CROSS JOIN storage_volume_allocations a ON a.kind='thumbnail' AND a.object_id=i.object_id
        WHERE i.active=1 AND a.volume_id=?1 AND a.state='published'
        {IMAGE_PRESSURE_FENCES_SQL}
        ORDER BY i.event_start_time_ms,i.event_id,i.attachment_id LIMIT 1"
    )
}

fn sparse_candidate_query_sql() -> String {
    // CROSS JOIN pins storage_volume_allocations first so sparse volumes seek by object_id.
    // Join on object_id (not operation) so thumbnails moved to another volume remain eligible.
    format!(
        "SELECT a.operation FROM storage_volume_allocations a INDEXED BY storage_volume_object_page
        CROSS JOIN storage_event_images i INDEXED BY storage_event_image_active_object ON i.object_id=a.object_id AND i.active=1
        WHERE a.volume_id=?1 AND a.kind='thumbnail' AND a.state='published'
        {IMAGE_PRESSURE_FENCES_SQL}
        ORDER BY i.event_start_time_ms,i.event_id,i.attachment_id LIMIT 1"
    )
}

async fn is_writable_binding(connection: &turso::Connection, volume: &str) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(
            "SELECT 1 FROM storage_volume_bindings WHERE id=?1 AND writable=1 LIMIT 1",
            [volume],
        )
        .await?;
    Ok(rows.next().await?.is_some())
}

async fn count_published_thumbnails_bounded(
    connection: &turso::Connection,
    volume: &str,
) -> anyhow::Result<i64> {
    let limit = SPARSE_VOLUME_THUMBNAILS_MAX + 1;
    let mut rows = connection
        .query(
            "SELECT COUNT(*) FROM (
                SELECT 1 FROM storage_volume_allocations INDEXED BY storage_volume_object_page
                WHERE volume_id=?1 AND state='published' AND kind='thumbnail'
                LIMIT ?2
            )",
            turso::params![volume, limit],
        )
        .await?;
    let count = rows
        .next()
        .await?
        .map(|row| row.get::<i64>(0))
        .transpose()?
        .unwrap_or(0);
    Ok(count)
}

pub(in crate::storage::catalog::locations) async fn begin(
    connection: &turso::Connection,
    volume: &str,
) -> anyhow::Result<bool> {
    let mut pending = connection
        .query(
            "SELECT 1 FROM storage_image_retirements r
        JOIN storage_volume_allocations a ON a.operation=r.operation
        WHERE a.volume_id=?1 AND r.acknowledged=0 LIMIT 1",
            [volume],
        )
        .await?;
    if pending.next().await?.is_some() {
        return Ok(true);
    }
    drop(pending);
    if !is_writable_binding(connection, volume).await? {
        return Ok(false);
    }
    let query = if count_published_thumbnails_bounded(connection, volume).await?
        <= SPARSE_VOLUME_THUMBNAILS_MAX
    {
        sparse_candidate_query_sql()
    } else {
        dense_candidate_query_sql()
    };
    let mut rows = connection.query(&query, [volume]).await?;
    let Some(row) = rows.next().await? else {
        return Ok(false);
    };
    let operation: String = row.get(0)?;
    drop(rows);
    connection
        .execute(
            "INSERT INTO storage_image_retirements(operation) VALUES (?1)",
            [operation],
        )
        .await?;
    bump_revision(connection).await?;
    Ok(true)
}

pub(super) async fn retired_location(
    connection: &turso::Connection,
    object: &str,
) -> anyhow::Result<Option<Location>> {
    let mut rows = connection
        .query(
            "SELECT r.operation FROM storage_image_retirements r
        JOIN storage_volume_allocations a ON a.operation=r.operation
        WHERE a.kind='thumbnail' AND a.object_id=?1",
            [object],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    let operation: String = row.get(0)?;
    drop(rows);
    Ok(super::retirement::load(connection, &operation)
        .await?
        .map(|job| job.location))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn seed_binding(connection: &turso::Connection, volume: &str) -> anyhow::Result<()> {
        connection
            .execute(
                "INSERT INTO storage_volume_bindings(id,generation,root,filesystem,root_identity,writable,minimum_free_bytes)
                 VALUES (?1,1,?2,'ntfs',?3,1,0)",
                (volume, format!("D:/{volume}"), format!("id-{volume}")),
            )
            .await?;
        Ok(())
    }

    async fn seed_thumbnail(
        connection: &turso::Connection,
        volume: &str,
        index: i64,
        start_time_ms: Option<i64>,
    ) -> anyhow::Result<()> {
        let event_id = format!("evt-{index:05}");
        let object_id = format!("00000000-0000-4000-8000-{index:012}");
        let op = format!("op-{index:05}");
        let key = format!("thumbs/{index:05}.jpg");
        let dest = format!("D:/{volume}/{key}");
        connection
            .execute(
                "INSERT INTO recording_events(id,camera_id,source,kind,start_time_ms,revision,icon_key)
                 VALUES (?1,'cam-1','camera','person',?2,1,'person')",
                turso::params![event_id.as_str(), start_time_ms.unwrap_or(0)],
            )
            .await?;
        connection
            .execute(
                "INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,bytes,intent_bytes,state,destination_path,file_identity,digest)
                 VALUES (?1,'thumbnail',?2,?3,1,?4,1024,1024,'published',?5,'fid',zeroblob(32))",
                turso::params![op.as_str(), object_id.as_str(), volume, key, dest],
            )
            .await?;
        connection
            .execute(
                "INSERT INTO storage_event_images(event_id,attachment_id,event_revision,object_id,operation,intent,active,event_start_time_ms)
                 VALUES (?1,'thumb',1,?2,?3,zeroblob(32),1,?4)",
                turso::params![event_id, object_id, op, start_time_ms],
            )
            .await?;
        Ok(())
    }

    #[test]
    fn image_pressure_plan_uses_ordered_index_without_temp_sort() -> anyhow::Result<()> {
        pollster::block_on(async {
            let root = crate::storage::catalog::tests::test_dir("image-pressure-plan");
            let catalog =
                crate::storage::catalog::RecordingCatalog::open(&root.join("catalog.db"))?;
            catalog.shutdown();
            let database = turso::Builder::new_local(root.join("catalog.db").to_str().unwrap())
                .build()
                .await?;
            let connection = database.connect()?;

            let dense_sql = format!("EXPLAIN QUERY PLAN {}", dense_candidate_query_sql());
            let mut rows = connection.query(&dense_sql, ["images"]).await?;
            let mut dense_lines = Vec::new();
            while let Some(row) = rows.next().await? {
                dense_lines.push(row.get::<String>(3)?);
            }
            let dense_joined = dense_lines.join("\n");
            assert!(
                dense_joined.contains("storage_event_image_pressure_order"),
                "expected storage_event_image_pressure_order in dense plan:\n{dense_joined}"
            );
            assert!(
                !dense_joined.contains("USE SORTER") && !dense_joined.contains("USE TEMP B-TREE"),
                "unexpected sorter in dense plan:\n{dense_joined}"
            );
            assert!(
                dense_lines.iter().all(|line| {
                    !line.contains("SCAN ")
                        || line.contains("USING COVERING INDEX storage_event_image_pressure_order")
                }),
                "unexpected unindexed scan in dense plan:\n{dense_joined}"
            );
            assert!(
                !dense_joined.contains("recording_events"),
                "dense plan must not touch recording_events:\n{dense_joined}"
            );

            let sparse_sql = format!("EXPLAIN QUERY PLAN {}", sparse_candidate_query_sql());
            let mut sparse_rows = connection.query(&sparse_sql, ["images"]).await?;
            let mut sparse_lines = Vec::new();
            while let Some(row) = sparse_rows.next().await? {
                sparse_lines.push(row.get::<String>(3)?);
            }
            let sparse_joined = sparse_lines.join("\n");
            assert!(
                sparse_joined.contains("storage_volume_object_page"),
                "expected storage_volume_object_page in sparse plan:\n{sparse_joined}"
            );
            assert!(
                sparse_joined.contains("storage_event_image_active_object"),
                "expected storage_event_image_active_object in sparse plan:\n{sparse_joined}"
            );
            assert!(
                !sparse_joined.contains("SCAN "),
                "unexpected full scan in sparse plan:\n{sparse_joined}"
            );
            let _ = std::fs::remove_dir_all(&root);
            Ok(())
        })
    }

    #[test]
    fn image_pressure_backfills_legacy_rows_and_tracks_event_start_updates() -> anyhow::Result<()> {
        pollster::block_on(async {
            let root = crate::storage::catalog::tests::test_dir("image-pressure-backfill");
            let catalog =
                crate::storage::catalog::RecordingCatalog::open(&root.join("catalog.db"))?;
            catalog.shutdown();
            let database = turso::Builder::new_local(root.join("catalog.db").to_str().unwrap())
                .build()
                .await?;
            let connection = database.connect()?;
            seed_binding(&connection, "images").await?;
            seed_thumbnail(&connection, "images", 1, None).await?;
            connection
                .execute(
                    "UPDATE recording_events SET start_time_ms = 55_000 WHERE id = 'evt-00001'",
                    (),
                )
                .await?;
            super::super::initialize(&connection).await?;
            let mut rows = connection
                .query(
                    "SELECT event_start_time_ms FROM storage_event_images WHERE event_id = 'evt-00001'",
                    (),
                )
                .await?;
            assert_eq!(rows.next().await?.unwrap().get::<i64>(0)?, 55_000);
            drop(rows);

            let updated = crate::storage::metadata::TimelineEvent {
                id: "evt-00001".into(),
                revision: 2,
                camera_id: "cam-1".into(),
                stream: None,
                source: crate::storage::metadata::EventSource::Camera,
                kind: "person".into(),
                start_time_ms: 42_000,
                end_time_ms: None,
                confidence: None,
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: Vec::new(),
                canonical_attachment_id: None,
                icon_key: "person".into(),
                rejected_icon_key: None,
                thumbnail_filename: None,
                object: None,
                related_objects: Vec::new(),
                scene: None,
            };
            let mut existing_rows = connection
                .query(
                    "SELECT start_time_ms FROM recording_events WHERE id = 'evt-00001'",
                    (),
                )
                .await?;
            assert_eq!(existing_rows.next().await?.unwrap().get::<i64>(0)?, 55_000);
            drop(existing_rows);
            // Keep the active row untouched by passing through write directly via an unchanged attachment.
            connection
                .execute(
                    "UPDATE storage_event_images SET active = 1 WHERE event_id = 'evt-00001'",
                    (),
                )
                .await?;
            crate::storage::catalog::event_write::write(&connection, &updated, None).await?;
            let mut after = connection
                .query(
                    "SELECT event_start_time_ms FROM storage_event_images WHERE event_id = 'evt-00001'",
                    (),
                )
                .await?;
            assert_eq!(after.next().await?.unwrap().get::<i64>(0)?, 42_000);
            drop(after);
            let _ = std::fs::remove_dir_all(&root);
            Ok(())
        })
    }

    #[test]
    fn image_pressure_selects_oldest_across_many_thumbnails_quickly() -> anyhow::Result<()> {
        pollster::block_on(async {
            let root = crate::storage::catalog::tests::test_dir("image-pressure-scale");
            let catalog =
                crate::storage::catalog::RecordingCatalog::open(&root.join("catalog.db"))?;
            catalog.shutdown();
            let database = turso::Builder::new_local(root.join("catalog.db").to_str().unwrap())
                .build()
                .await?;
            let connection = database.connect()?;
            seed_binding(&connection, "images").await?;
            connection.execute_batch("BEGIN IMMEDIATE").await?;
            for index in 1_i64..=2_000 {
                let ts = if index == 1_337 {
                    1_000
                } else {
                    10_000 + index
                };
                seed_thumbnail(&connection, "images", index, Some(ts)).await?;
            }
            connection.execute_batch("COMMIT").await?;

            let started = std::time::Instant::now();
            assert!(begin(&connection, "images").await?);
            let elapsed = started.elapsed();
            assert!(
                elapsed < std::time::Duration::from_millis(250),
                "pressure::begin took {elapsed:?} across 2000 thumbnails"
            );
            let mut chosen = connection
                .query("SELECT operation FROM storage_image_retirements", ())
                .await?;
            assert_eq!(chosen.next().await?.unwrap().get::<String>(0)?, "op-01337");
            drop(chosen);
            let _ = std::fs::remove_dir_all(&root);
            Ok(())
        })
    }
}
