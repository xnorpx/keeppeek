//! Shares event writes between ordinary updates and atomic image publication.

use super::*;

pub(super) async fn insert(
    connection: &turso::Connection,
    mut event: TimelineEvent,
    publication: Option<EventPublicationIdentity>,
) -> anyhow::Result<()> {
    prepare(&mut event)?;
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let previous = event_by_id(connection, &event.id).await?;
        if let Some(prev) = &previous
            && prev.thumbnail_filename != event.thumbnail_filename
        {
            locations::images::detach(connection, &event.id).await?;
        }
        write_with_existing(connection, &event, publication.as_ref(), previous).await
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            connection.execute_batch("ROLLBACK").await?;
            Err(error)
        }
    }
}

pub(super) async fn insert_batch(
    connection: &turso::Connection,
    mut events: Vec<TimelineEvent>,
) -> anyhow::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    for event in &mut events {
        prepare(event)?;
    }
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        for event in &events {
            let previous = event_by_id(connection, &event.id).await?;
            if let Some(prev) = &previous
                && prev.thumbnail_filename != event.thumbnail_filename
            {
                locations::images::detach(connection, &event.id).await?;
            }
            write_with_existing(connection, event, None, previous).await?;
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

/// Inserts a metadata-only event revision atomically while preserving any existing attachments,
/// thumbnail filename, and publication provenance inside the SQLite write transaction.
pub(super) async fn insert_preserving_attachments(
    connection: &turso::Connection,
    mut event: TimelineEvent,
) -> anyhow::Result<TimelineEvent> {
    prepare(&mut event)?;
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let previous = event_by_id(connection, &event.id).await?;
        let preserve_publication = if let Some(prev) = &previous {
            let has_att = prev.thumbnail_filename.is_some()
                || !prev.attachments.is_empty()
                || prev.canonical_attachment_id.is_some()
                || prev.bbox_attachment_id.is_some();
            if has_att
                && event.revision > prev.revision
                && event.camera_id == prev.camera_id
                && event.source == prev.source
            {
                event.attachments = prev.attachments.clone();
                event.canonical_attachment_id = prev.canonical_attachment_id.clone();
                event.bbox_attachment_id = prev.bbox_attachment_id.clone();
                event.thumbnail_filename = prev.thumbnail_filename.clone();
                true
            } else {
                false
            }
        } else {
            false
        };
        let preserved_publication = if preserve_publication {
            event_publication_identity(connection, &event.id).await?
        } else {
            None
        };
        write_with_existing(connection, &event, preserved_publication.as_ref(), previous).await?;
        Ok(event)
    }
    .await;
    match result {
        Ok(committed) => {
            connection.execute_batch("COMMIT").await?;
            Ok(committed)
        }
        Err(error) => {
            connection.execute_batch("ROLLBACK").await?;
            Err(error)
        }
    }
}

pub(super) fn prepare(event: &mut TimelineEvent) -> anyhow::Result<()> {
    normalize_event_presentation(event)?;
    anyhow::ensure!(!event.kind.is_empty(), "event kind must not be empty");
    anyhow::ensure!(
        event.revision > 0,
        "event revision must be greater than zero"
    );
    anyhow::ensure!(
        event
            .end_time_ms
            .is_none_or(|end| end >= event.start_time_ms),
        "event end must not precede its start"
    );
    Ok(())
}

const UPDATE_EVENT_BOOKMARKS_START_SQL: &str =
    "UPDATE event_bookmarks SET event_start_ms = ?1, event_deleted_at_ms = NULL
             WHERE source_id = ?2 AND event_id = ?3
               AND (event_start_ms <> ?1 OR event_deleted_at_ms IS NOT NULL)";

const UPDATE_EVENT_IMAGES_START_SQL: &str =
    "UPDATE storage_event_images SET event_start_time_ms = ?1
             WHERE event_id = ?2 AND active = 1
               AND (event_start_time_ms IS NULL OR event_start_time_ms <> ?1)";

const UPSERT_RECORDING_EVENT_SQL: &str = "INSERT INTO recording_events (
        id,camera_id,stream,source,kind,start_time_ms,end_time_ms,confidence,bbox_json,zone,
        thumbnail_filename,revision,bbox_attachment_id,attachments_json,canonical_attachment_id,
        icon_key,rejected_icon_key,text,payload_json,publication_id,publication_fingerprint,
        object_json,related_objects_json,scene_json)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24)
        ON CONFLICT(id) DO UPDATE SET camera_id=excluded.camera_id,stream=excluded.stream,
        source=excluded.source,kind=excluded.kind,start_time_ms=excluded.start_time_ms,
        end_time_ms=excluded.end_time_ms,confidence=excluded.confidence,bbox_json=excluded.bbox_json,
        zone=excluded.zone,thumbnail_filename=excluded.thumbnail_filename,revision=excluded.revision,
        bbox_attachment_id=excluded.bbox_attachment_id,attachments_json=excluded.attachments_json,
        canonical_attachment_id=excluded.canonical_attachment_id,icon_key=excluded.icon_key,
        rejected_icon_key=excluded.rejected_icon_key,text=excluded.text,payload_json=excluded.payload_json,
        publication_id=excluded.publication_id,publication_fingerprint=excluded.publication_fingerprint,
        object_json=excluded.object_json,related_objects_json=excluded.related_objects_json,
        scene_json=excluded.scene_json";

pub(super) async fn write(
    connection: &turso::Connection,
    event: &TimelineEvent,
    publication: Option<&EventPublicationIdentity>,
) -> anyhow::Result<()> {
    let existing = event_by_id(connection, &event.id).await?;
    write_with_existing(connection, event, publication, existing).await
}

async fn write_with_existing(
    connection: &turso::Connection,
    event: &TimelineEvent,
    publication: Option<&EventPublicationIdentity>,
    existing: Option<TimelineEvent>,
) -> anyhow::Result<()> {
    if let Some(existing) = &existing {
        anyhow::ensure!(
            event.revision > existing.revision,
            "event revision {} does not exceed stored revision {}",
            event.revision,
            existing.revision
        );
        anyhow::ensure!(
            event.camera_id == existing.camera_id && event.source == existing.source,
            "event revision cannot change source identity"
        );
        locations::images::reconcile(connection, existing, event).await?;
    } else {
        anyhow::ensure!(event.revision == 1, "new events must start at revision one");
    }
    upsert(connection, event, publication).await?;
    update_max_event_span(connection, event.start_time_ms, event.end_time_ms).await?;
    // Keep the indexed bookmark time and its global page revision in this write transaction.
    if existing
        .as_ref()
        .is_none_or(|old| old.start_time_ms != event.start_time_ms)
    {
        execute_cached(
            connection,
            UPDATE_EVENT_BOOKMARKS_START_SQL,
            turso::params![
                event.start_time_ms,
                event.camera_id.clone(),
                event.id.clone()
            ],
        )
        .await?;
        execute_cached(
            connection,
            UPDATE_EVENT_IMAGES_START_SQL,
            turso::params![event.start_time_ms, event.id.clone()],
        )
        .await?;
    }
    retention::event_index::write(connection, event).await?;
    analytics::delta::sync_event_upsert(connection, event).await?;
    replace_intrinsic_event_terms(connection, event).await?;
    if existing.is_some() {
        record_event_search_mutation(connection, &event.id).await?;
        if existing
            .as_ref()
            .is_some_and(|old| old.start_time_ms != event.start_time_ms)
        {
            record_global_search_mutation(connection).await?;
        }
    }
    reconcile_keyframes_for_event(
        connection,
        &event.id,
        &event.camera_id,
        event.stream.as_deref(),
        event.start_time_ms,
    )
    .await
}

async fn upsert(
    connection: &turso::Connection,
    event: &TimelineEvent,
    publication: Option<&EventPublicationIdentity>,
) -> anyhow::Result<()> {
    let bbox = event
        .bbox
        .map(|value| serde_json::to_string(&value))
        .transpose()?;
    let attachments = serde_json::to_string(&event.attachments)?;
    let payload = event
        .payload
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let object = event
        .object
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let related_objects = (!event.related_objects.is_empty())
        .then(|| serde_json::to_string(&event.related_objects))
        .transpose()?;
    let scene = event
        .scene
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    execute_cached(
        connection,
        UPSERT_RECORDING_EVENT_SQL,
        turso::params![
            event.id.clone(),
            event.camera_id.clone(),
            event.stream.clone(),
            event.source.as_str(),
            event.kind.clone(),
            event.start_time_ms,
            event.end_time_ms,
            event.confidence,
            bbox,
            event.zone.clone(),
            event.thumbnail_filename.clone(),
            to_i64(event.revision, "event revision")?,
            event.bbox_attachment_id.clone(),
            attachments,
            event.canonical_attachment_id.clone(),
            event.icon_key.clone(),
            event.rejected_icon_key.clone(),
            event.text.clone(),
            payload,
            publication.map(|value| value.publication_id.clone()),
            publication.map(|value| value.fingerprint.clone()),
            object,
            related_objects,
            scene
        ],
    )
    .await?;
    Ok(())
}

use event_deletion::{
    CONFIRM_CHUNK_SIZE, EventDeletionConfirmRequest, EventDeletionConfirmResult,
    EventDeletionFailure, EventDeletionFilter, EventDeletionPreview, MAX_ACTIVE_PLANS_PER_ACTOR,
    MAX_RETAINED_PLANS_PER_ACTOR, PLAN_TTL_MS, SnapshotTarget, confirmation_text,
    constant_time_eq_hex, generate_nonce, generate_plan_id, nonce_sha256_hex, origin_sql_label,
    validate_actor_id, validate_nonce, validate_plan_id,
};

pub(super) async fn initialize_event_deletion_plans(
    connection: &turso::Connection,
) -> anyhow::Result<()> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS event_deletion_plans (
                 plan_id TEXT PRIMARY KEY,
                 actor_id TEXT NOT NULL,
                 process_epoch TEXT NOT NULL,
                 filter_json TEXT NOT NULL,
                 camera_ids_json TEXT NOT NULL,
                 snapshot_json TEXT NOT NULL,
                 include_bookmarked INTEGER NOT NULL CHECK (include_bookmarked IN (0, 1)),
                 purge_workflow_metadata INTEGER NOT NULL CHECK (purge_workflow_metadata IN (0, 1)),
                 event_count INTEGER NOT NULL CHECK (event_count > 0),
                 expected_revision INTEGER NOT NULL CHECK (expected_revision >= 1),
                 confirmation_nonce_sha256 TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 expires_at_ms INTEGER NOT NULL,
                 state TEXT NOT NULL CHECK (state IN ('prepared', 'completed', 'cancelled', 'expired')),
                 deleted_count INTEGER NOT NULL DEFAULT 0 CHECK (deleted_count >= 0),
                 completed_at_ms INTEGER
             );
             CREATE INDEX IF NOT EXISTS event_deletion_plans_actor_created
                 ON event_deletion_plans(actor_id, created_at_ms DESC);",
        )
        .await?;
    Ok(())
}

pub(super) async fn preview_event_deletion(
    connection: &turso::Connection,
    actor_id: &str,
    process_epoch: &str,
    mut filter: EventDeletionFilter,
) -> anyhow::Result<EventDeletionPreview> {
    validate_actor_id(actor_id)?;
    let limit = filter.normalize_and_validate()?;
    let now_ms = current_unix_time_ms();
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let outcome = async {
        expire_and_prune_plans(connection, actor_id, process_epoch, now_ms).await?;
        let active = count_active_plans(connection, actor_id).await?;
        anyhow::ensure!(
            active < MAX_ACTIVE_PLANS_PER_ACTOR,
            EventDeletionFailure::Conflict(
                "too many active event deletion plans; confirm an existing plan or wait for expiry"
            )
        );
        let preview =
            build_and_store_preview(connection, actor_id, process_epoch, &filter, limit, now_ms)
                .await?;
        Ok::<_, anyhow::Error>(preview)
    }
    .await;
    match outcome {
        Ok(preview) => {
            connection.execute_batch("COMMIT").await?;
            Ok(preview)
        }
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn build_and_store_preview(
    connection: &turso::Connection,
    actor_id: &str,
    process_epoch: &str,
    filter: &EventDeletionFilter,
    limit: usize,
    now_ms: i64,
) -> anyhow::Result<EventDeletionPreview> {
    let (where_sql, params) = build_filter_where_clause(filter);
    let skipped_pinned_count = count_pinned_matches(connection, &where_sql, &params).await?;
    let skipped_bookmarked_count = if filter.include_bookmarked {
        0
    } else {
        count_bookmarked_matches(connection, &where_sql, &params).await?
    };
    let eligible_where = eligible_where_clause(&where_sql, filter.include_bookmarked);
    let total_matching_count = count_where(connection, &eligible_where, &params).await?;
    let revision = current_event_plan_revision(connection).await?;
    let selected = select_deletion_targets(connection, &eligible_where, &params, limit).await?;
    let has_more = total_matching_count > u64::try_from(selected.targets.len()).unwrap_or(u64::MAX);
    if selected.targets.is_empty() {
        return Ok(empty_deletion_preview(
            revision,
            skipped_pinned_count,
            skipped_bookmarked_count,
            filter,
        ));
    }
    let plan_id = generate_plan_id();
    let nonce = generate_nonce();
    let expires_at_ms = now_ms.saturating_add(PLAN_TTL_MS);
    insert_deletion_plan(
        connection,
        &plan_id,
        actor_id,
        process_epoch,
        filter,
        &selected,
        revision,
        &nonce_sha256_hex(&nonce),
        now_ms,
        expires_at_ms,
    )
    .await?;
    Ok(EventDeletionPreview {
        plan_id: Some(plan_id),
        revision,
        matched_count: selected.targets.len(),
        total_matching_count,
        has_more,
        skipped_pinned_count,
        skipped_bookmarked_count,
        include_bookmarked: filter.include_bookmarked,
        purge_workflow_metadata: filter.purge_workflow_metadata,
        earliest_ms: selected.earliest_ms,
        latest_ms: selected.latest_ms,
        camera_ids: selected.camera_ids,
        by_camera: selected.by_camera,
        by_event_type: selected.by_event_type,
        confirmation_nonce: Some(nonce),
        confirmation_text: Some(confirmation_text(selected.targets.len())),
        expires_at_ms: Some(expires_at_ms),
    })
}

struct SelectedEventBatch {
    targets: Vec<SnapshotTarget>,
    camera_ids: Vec<String>,
    by_camera: BTreeMap<String, u64>,
    by_event_type: BTreeMap<String, u64>,
    earliest_ms: Option<i64>,
    latest_ms: Option<i64>,
}

const fn empty_deletion_preview(
    revision: u64,
    skipped_pinned_count: u64,
    skipped_bookmarked_count: u64,
    filter: &EventDeletionFilter,
) -> EventDeletionPreview {
    EventDeletionPreview {
        plan_id: None,
        revision,
        matched_count: 0,
        total_matching_count: 0,
        has_more: false,
        skipped_pinned_count,
        skipped_bookmarked_count,
        include_bookmarked: filter.include_bookmarked,
        purge_workflow_metadata: filter.purge_workflow_metadata,
        earliest_ms: None,
        latest_ms: None,
        camera_ids: Vec::new(),
        by_camera: BTreeMap::new(),
        by_event_type: BTreeMap::new(),
        confirmation_nonce: None,
        confirmation_text: None,
        expires_at_ms: None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_deletion_plan(
    connection: &turso::Connection,
    plan_id: &str,
    actor_id: &str,
    process_epoch: &str,
    filter: &EventDeletionFilter,
    selected: &SelectedEventBatch,
    revision: u64,
    nonce_sha256: &str,
    now_ms: i64,
    expires_at_ms: i64,
) -> anyhow::Result<()> {
    let filter_json = serde_json::to_string(filter)?;
    let camera_ids_json = serde_json::to_string(&selected.camera_ids)?;
    let snapshot_json = serde_json::to_string(&selected.targets)?;
    connection
        .execute(
            "INSERT INTO event_deletion_plans (
                 plan_id, actor_id, process_epoch, filter_json, camera_ids_json, snapshot_json,
                 include_bookmarked, purge_workflow_metadata, event_count, expected_revision,
                 confirmation_nonce_sha256, created_at_ms, expires_at_ms, state, deleted_count
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'prepared', 0)",
            turso::params![
                plan_id,
                actor_id,
                process_epoch,
                filter_json,
                camera_ids_json,
                snapshot_json,
                i64::from(filter.include_bookmarked),
                i64::from(filter.purge_workflow_metadata),
                to_i64(selected.targets.len() as u64, "event deletion plan count")?,
                to_i64(revision, "event deletion plan revision")?,
                nonce_sha256,
                now_ms,
                expires_at_ms
            ],
        )
        .await?;
    Ok(())
}

struct LoadedDeletionPlan {
    camera_ids: Vec<String>,
    targets: Vec<SnapshotTarget>,
    include_bookmarked: bool,
    purge_workflow_metadata: bool,
}

pub(super) async fn confirm_event_deletion(
    connection: &turso::Connection,
    process_epoch: &str,
    request: EventDeletionConfirmRequest,
) -> anyhow::Result<EventDeletionConfirmResult> {
    validate_actor_id(&request.actor_id)?;
    validate_plan_id(&request.plan_id)?;
    validate_nonce(&request.confirmation_nonce)?;
    let now_ms = current_unix_time_ms();
    let plan = validate_plan_for_confirm(connection, process_epoch, &request, now_ms).await?;
    let mut candidate_legacy_thumbnails = Vec::new();
    let mut detached_managed_image_ids = Vec::new();
    let mut deleted_count = 0usize;
    let total_chunks = plan.targets.len().div_ceil(CONFIRM_CHUNK_SIZE);
    let mut completed_at_ms = now_ms;
    for (chunk_idx, chunk) in plan.targets.chunks(CONFIRM_CHUNK_SIZE).enumerate() {
        let is_final = chunk_idx + 1 == total_chunks;
        completed_at_ms = current_unix_time_ms();
        let chunk_deleted = execute_deletion_chunk(
            connection,
            &request.plan_id,
            chunk,
            plan.include_bookmarked,
            plan.purge_workflow_metadata,
            is_final,
            deleted_count,
            completed_at_ms,
            &mut candidate_legacy_thumbnails,
            &mut detached_managed_image_ids,
        )
        .await?;
        deleted_count = deleted_count.saturating_add(chunk_deleted);
    }
    let unreferenced_legacy_thumbnails =
        filter_unreferenced_thumbnails(connection, candidate_legacy_thumbnails).await?;
    detached_managed_image_ids.sort_unstable();
    detached_managed_image_ids.dedup();
    Ok(EventDeletionConfirmResult {
        plan_id: request.plan_id,
        deleted_count,
        camera_ids: plan.camera_ids,
        unreferenced_legacy_thumbnails,
        detached_managed_image_ids,
        completed_at_ms,
    })
}

async fn validate_plan_for_confirm(
    connection: &turso::Connection,
    process_epoch: &str,
    request: &EventDeletionConfirmRequest,
    now_ms: i64,
) -> anyhow::Result<LoadedDeletionPlan> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let outcome = load_and_check_plan_in_tx(connection, process_epoch, request, now_ms).await;
    match outcome {
        Ok(Ok(plan)) => {
            connection.execute_batch("COMMIT").await?;
            Ok(plan)
        }
        Ok(Err(expired)) => {
            // Persist expired status durably before returning Expired.
            connection.execute_batch("COMMIT").await?;
            Err(expired.into())
        }
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn load_and_check_plan_in_tx(
    connection: &turso::Connection,
    process_epoch: &str,
    request: &EventDeletionConfirmRequest,
    now_ms: i64,
) -> anyhow::Result<Result<LoadedDeletionPlan, EventDeletionFailure>> {
    let mut rows = connection
        .query(
            "SELECT process_epoch, camera_ids_json, snapshot_json, include_bookmarked,
                    purge_workflow_metadata, event_count, expected_revision,
                    confirmation_nonce_sha256, expires_at_ms, state
             FROM event_deletion_plans
             WHERE plan_id = ?1 AND actor_id = ?2",
            turso::params![request.plan_id.as_str(), request.actor_id.as_str()],
        )
        .await?;
    let row = rows.next().await?.ok_or(EventDeletionFailure::NotFound)?;
    let stored_epoch: String = row.get(0)?;
    let camera_ids_json: String = row.get(1)?;
    let snapshot_json: String = row.get(2)?;
    let include_bookmarked = row.get::<i64>(3)? != 0;
    let purge_workflow_metadata = row.get::<i64>(4)? != 0;
    let event_count = usize::try_from(row.get::<i64>(5)?).unwrap_or(0);
    let expected_revision = to_u64(row.get::<i64>(6)?, "plan expected revision")?;
    let stored_nonce_sha256: String = row.get(7)?;
    let expires_at_ms: i64 = row.get(8)?;
    let state: String = row.get(9)?;
    drop(rows);

    let provided_digest = nonce_sha256_hex(&request.confirmation_nonce);
    anyhow::ensure!(
        constant_time_eq_hex(&provided_digest, &stored_nonce_sha256),
        EventDeletionFailure::NotFound
    );
    if state != "prepared" {
        anyhow::bail!(EventDeletionFailure::Conflict(
            "event deletion plan is no longer pending confirmation"
        ));
    }
    if stored_epoch != process_epoch || now_ms >= expires_at_ms {
        connection
            .execute(
                "UPDATE event_deletion_plans SET state = 'expired' WHERE plan_id = ?1",
                turso::params![request.plan_id.as_str()],
            )
            .await?;
        return Ok(Err(EventDeletionFailure::Expired));
    }
    anyhow::ensure!(
        request.confirmation_text == confirmation_text(event_count),
        EventDeletionFailure::Invalid("confirmation_text does not match required phrase")
    );
    anyhow::ensure!(
        request.expected_revision == expected_revision,
        EventDeletionFailure::Conflict("expected_revision does not match prepared plan")
    );
    let camera_ids: Vec<String> = serde_json::from_str(&camera_ids_json)?;
    if let Some(allowed) = &request.allowed_camera_ids {
        for camera_id in &camera_ids {
            anyhow::ensure!(
                allowed.iter().any(|permitted| permitted == camera_id),
                EventDeletionFailure::ScopeDenied
            );
        }
    }
    let targets: Vec<SnapshotTarget> = serde_json::from_str(&snapshot_json)?;
    anyhow::ensure!(
        targets.len() == event_count,
        EventDeletionFailure::Conflict("event deletion snapshot is corrupted")
    );
    verify_targets_unchanged(connection, &targets, include_bookmarked).await?;
    Ok(Ok(LoadedDeletionPlan {
        camera_ids,
        targets,
        include_bookmarked,
        purge_workflow_metadata,
    }))
}

async fn verify_targets_unchanged(
    connection: &turso::Connection,
    targets: &[SnapshotTarget],
    include_bookmarked: bool,
) -> anyhow::Result<()> {
    for target in targets {
        let mut rows = connection
            .query(
                "SELECT e.revision,
                        EXISTS(SELECT 1 FROM retention_bookmarks rb WHERE rb.event_id = e.id),
                        EXISTS(SELECT 1 FROM event_bookmarks eb
                               WHERE eb.source_id = e.camera_id AND eb.event_id = e.id AND eb.active = 1)
                 FROM recording_events e
                 WHERE e.id = ?1 AND e.camera_id = ?2",
                turso::params![target.event_id.as_str(), target.camera_id.as_str()],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            anyhow::bail!(EventDeletionFailure::Conflict(
                "one or more previewed events were already removed; preview again"
            ));
        };
        let rev: i64 = row.get(0)?;
        let pinned = row.get::<i64>(1)? != 0;
        let bookmarked = row.get::<i64>(2)? != 0;
        drop(rows);
        if rev != target.revision || pinned || (!include_bookmarked && bookmarked) {
            anyhow::bail!(EventDeletionFailure::Conflict(
                "one or more previewed events changed, were pinned, or were bookmarked; preview again"
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_deletion_chunk(
    connection: &turso::Connection,
    plan_id: &str,
    chunk: &[SnapshotTarget],
    include_bookmarked: bool,
    purge_workflow_metadata: bool,
    is_final: bool,
    prior_deleted: usize,
    completed_at_ms: i64,
    candidate_legacy_thumbnails: &mut Vec<String>,
    detached_managed_image_ids: &mut Vec<String>,
) -> anyhow::Result<usize> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let outcome = async {
        let mut chunk_deleted = 0usize;
        let mut deleted_bookmarks = 0u64;
        for target in chunk {
            let removed = delete_single_event_in_tx(
                connection,
                target,
                include_bookmarked,
                purge_workflow_metadata,
                candidate_legacy_thumbnails,
                detached_managed_image_ids,
                &mut deleted_bookmarks,
            )
            .await?;
            if removed {
                chunk_deleted += 1;
            }
        }
        if deleted_bookmarks > 0 {
            connection
                .execute(
                    "UPDATE event_bookmark_state SET revision = revision + 1 WHERE id = 1",
                    (),
                )
                .await?;
        }
        record_global_search_mutation(connection).await?;
        if is_final {
            let total_deleted = prior_deleted.saturating_add(chunk_deleted);
            connection
                .execute(
                    "UPDATE event_deletion_plans
                     SET state = 'completed', deleted_count = ?1, completed_at_ms = ?2
                     WHERE plan_id = ?3",
                    turso::params![
                        to_i64(total_deleted as u64, "deleted event count")?,
                        completed_at_ms,
                        plan_id
                    ],
                )
                .await?;
        }
        Ok::<_, anyhow::Error>(chunk_deleted)
    }
    .await;
    match outcome {
        Ok(chunk_deleted) => {
            connection.execute_batch("COMMIT").await?;
            Ok(chunk_deleted)
        }
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn delete_single_event_in_tx(
    connection: &turso::Connection,
    target: &SnapshotTarget,
    include_bookmarked: bool,
    purge_workflow_metadata: bool,
    candidate_legacy_thumbnails: &mut Vec<String>,
    detached_managed_image_ids: &mut Vec<String>,
    deleted_bookmarks: &mut u64,
) -> anyhow::Result<bool> {
    let mut thumb_rows = connection
        .query(
            "SELECT thumbnail_filename FROM recording_events WHERE id = ?1 AND camera_id = ?2",
            turso::params![target.event_id.as_str(), target.camera_id.as_str()],
        )
        .await?;
    let Some(thumb_row) = thumb_rows.next().await? else {
        return Ok(false);
    };
    let thumbnail_filename: Option<String> = thumb_row.get(0)?;
    drop(thumb_rows);

    let mut image_rows = connection
        .query(
            "SELECT object_id FROM storage_event_images WHERE event_id = ?1",
            turso::params![target.event_id.as_str()],
        )
        .await?;
    let mut has_managed_image = false;
    while let Some(row) = image_rows.next().await? {
        has_managed_image = true;
        detached_managed_image_ids.push(row.get::<String>(0)?);
    }
    drop(image_rows);

    locations::images::detach(connection, &target.event_id).await?;
    if !has_managed_image
        && let Some(filename) = thumbnail_filename
        && !filename.trim().is_empty()
    {
        candidate_legacy_thumbnails.push(filename);
    }
    if purge_workflow_metadata {
        connection
            .execute(
                "DELETE FROM event_reviews WHERE source_id = ?1 AND event_id = ?2",
                turso::params![target.camera_id.as_str(), target.event_id.as_str()],
            )
            .await?;
        if include_bookmarked {
            let removed = connection
                .execute(
                    "DELETE FROM event_bookmarks WHERE source_id = ?1 AND event_id = ?2",
                    turso::params![target.camera_id.as_str(), target.event_id.as_str()],
                )
                .await?;
            *deleted_bookmarks = deleted_bookmarks.saturating_add(removed);
        }
    }
    analytics::delta::delete_canonical_event(connection, &target.event_id, "operator_event_purge")
        .await
}

async fn filter_unreferenced_thumbnails(
    connection: &turso::Connection,
    mut candidates: Vec<String>,
) -> anyhow::Result<Vec<String>> {
    candidates.sort_unstable();
    candidates.dedup();
    let mut unreferenced = Vec::new();
    for filename in candidates {
        let mut rows = connection
            .query(
                "SELECT EXISTS(SELECT 1 FROM recording_events WHERE thumbnail_filename = ?1)",
                turso::params![filename.as_str()],
            )
            .await?;
        let still_used = rows
            .next()
            .await?
            .is_some_and(|row| row.get::<i64>(0).unwrap_or(1) != 0);
        drop(rows);
        if !still_used {
            unreferenced.push(filename);
        }
    }
    Ok(unreferenced)
}

async fn expire_and_prune_plans(
    connection: &turso::Connection,
    actor_id: &str,
    process_epoch: &str,
    now_ms: i64,
) -> anyhow::Result<()> {
    connection
        .execute(
            "UPDATE event_deletion_plans
             SET state = 'expired'
             WHERE state = 'prepared' AND (expires_at_ms <= ?1 OR process_epoch <> ?2)",
            turso::params![now_ms, process_epoch],
        )
        .await?;
    connection
        .execute(
            "DELETE FROM event_deletion_plans
             WHERE actor_id = ?1 AND state <> 'prepared' AND plan_id NOT IN (
                 SELECT plan_id FROM event_deletion_plans
                 WHERE actor_id = ?1 AND state <> 'prepared'
                 ORDER BY created_at_ms DESC LIMIT ?2
             )",
            turso::params![actor_id, MAX_RETAINED_PLANS_PER_ACTOR],
        )
        .await?;
    Ok(())
}

async fn count_active_plans(connection: &turso::Connection, actor_id: &str) -> anyhow::Result<i64> {
    let mut rows = connection
        .query(
            "SELECT COUNT(*) FROM event_deletion_plans WHERE actor_id = ?1 AND state = 'prepared'",
            turso::params![actor_id],
        )
        .await?;
    let count = rows
        .next()
        .await?
        .map_or(0, |row| row.get::<i64>(0).unwrap_or(0));
    Ok(count)
}

async fn current_event_plan_revision(connection: &turso::Connection) -> anyhow::Result<u64> {
    let mut rows = connection
        .query(
            "SELECT revision FROM recording_retention_event_state WHERE id = 1",
            (),
        )
        .await?;
    let rev = rows
        .next()
        .await?
        .map(|row| to_u64(row.get::<i64>(0).unwrap_or(0), "retention event revision"))
        .transpose()?
        .unwrap_or(0);
    Ok(rev.max(1))
}

fn build_filter_where_clause(filter: &EventDeletionFilter) -> (String, Vec<turso::Value>) {
    let mut clauses = Vec::new();
    let mut params = Vec::new();
    append_in_clause("e.camera_id", &filter.camera_ids, &mut clauses, &mut params);
    append_in_clause("e.kind", &filter.event_types, &mut clauses, &mut params);
    if !filter.origins.is_empty() {
        let origin_labels = filter
            .origins
            .iter()
            .map(|origin| origin_sql_label(*origin).to_owned())
            .collect::<Vec<_>>();
        append_in_clause("e.source", &origin_labels, &mut clauses, &mut params);
    }
    if let Some(start_ms) = filter.start_ms {
        params.push(turso::Value::Integer(start_ms));
        clauses.push(format!("e.start_time_ms >= ?{}", params.len()));
    }
    if let Some(end_ms) = filter.end_ms {
        params.push(turso::Value::Integer(end_ms));
        clauses.push(format!("e.start_time_ms < ?{}", params.len()));
    }
    append_in_clause("e.id", &filter.event_ids, &mut clauses, &mut params);
    (clauses.join(" AND "), params)
}

fn append_in_clause(
    column: &str,
    values: &[String],
    clauses: &mut Vec<String>,
    params: &mut Vec<turso::Value>,
) {
    if values.is_empty() {
        return;
    }
    let mut placeholders = Vec::with_capacity(values.len());
    for value in values {
        params.push(turso::Value::Text(value.clone()));
        placeholders.push(format!("?{}", params.len()));
    }
    clauses.push(format!("{column} IN ({})", placeholders.join(", ")));
}

fn eligible_where_clause(base_where: &str, include_bookmarked: bool) -> String {
    let not_pinned = "NOT EXISTS (SELECT 1 FROM retention_bookmarks rb WHERE rb.event_id = e.id)";
    if include_bookmarked {
        format!("({base_where}) AND {not_pinned}")
    } else {
        let not_bookmarked = "NOT EXISTS (SELECT 1 FROM event_bookmarks eb \
             WHERE eb.source_id = e.camera_id AND eb.event_id = e.id AND eb.active = 1)";
        format!("({base_where}) AND {not_pinned} AND {not_bookmarked}")
    }
}

async fn count_pinned_matches(
    connection: &turso::Connection,
    base_where: &str,
    params: &[turso::Value],
) -> anyhow::Result<u64> {
    let clause = format!(
        "({base_where}) AND EXISTS (SELECT 1 FROM retention_bookmarks rb WHERE rb.event_id = e.id)"
    );
    count_where(connection, &clause, params).await
}

async fn count_bookmarked_matches(
    connection: &turso::Connection,
    base_where: &str,
    params: &[turso::Value],
) -> anyhow::Result<u64> {
    let clause = format!(
        "({base_where}) \
         AND NOT EXISTS (SELECT 1 FROM retention_bookmarks rb WHERE rb.event_id = e.id) \
         AND EXISTS (SELECT 1 FROM event_bookmarks eb \
             WHERE eb.source_id = e.camera_id AND eb.event_id = e.id AND eb.active = 1)"
    );
    count_where(connection, &clause, params).await
}

async fn count_where(
    connection: &turso::Connection,
    where_clause: &str,
    params: &[turso::Value],
) -> anyhow::Result<u64> {
    let sql = format!("SELECT COUNT(*) FROM recording_events e WHERE {where_clause}");
    let mut rows = connection
        .query(&sql, turso::params_from_iter(params.iter().cloned()))
        .await?;
    let raw = rows
        .next()
        .await?
        .map_or(0, |row| row.get::<i64>(0).unwrap_or(0));
    to_u64(raw, "matching event count")
}

async fn select_deletion_targets(
    connection: &turso::Connection,
    eligible_where: &str,
    params: &[turso::Value],
    limit: usize,
) -> anyhow::Result<SelectedEventBatch> {
    let mut query_params = params.to_vec();
    query_params.push(turso::Value::Integer(to_i64(limit as u64, "plan limit")?));
    let sql = format!(
        "SELECT e.id, e.camera_id, e.kind, e.start_time_ms, e.revision
         FROM recording_events e
         WHERE {eligible_where}
         ORDER BY e.start_time_ms ASC, e.id ASC
         LIMIT ?{}",
        query_params.len()
    );
    let mut rows = connection
        .query(&sql, turso::params_from_iter(query_params))
        .await?;
    let mut targets = Vec::with_capacity(limit.min(256));
    let mut by_camera = BTreeMap::new();
    let mut by_event_type = BTreeMap::new();
    let mut earliest_ms: Option<i64> = None;
    let mut latest_ms: Option<i64> = None;
    while let Some(row) = rows.next().await? {
        let event_id: String = row.get(0)?;
        let camera_id: String = row.get(1)?;
        let kind: String = row.get(2)?;
        let start_ms: i64 = row.get(3)?;
        let revision: i64 = row.get(4)?;
        *by_camera.entry(camera_id.clone()).or_insert(0) += 1;
        *by_event_type.entry(kind).or_insert(0) += 1;
        earliest_ms = Some(earliest_ms.map_or(start_ms, |prev| prev.min(start_ms)));
        latest_ms = Some(latest_ms.map_or(start_ms, |prev| prev.max(start_ms)));
        targets.push(SnapshotTarget {
            camera_id,
            event_id,
            revision,
        });
    }
    let camera_ids = by_camera.keys().cloned().collect();
    Ok(SelectedEventBatch {
        targets,
        camera_ids,
        by_camera,
        by_event_type,
        earliest_ms,
        latest_ms,
    })
}
