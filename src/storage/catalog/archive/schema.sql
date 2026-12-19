CREATE TABLE IF NOT EXISTS archive_bindings (
    id TEXT PRIMARY KEY,
    root TEXT NOT NULL,
    filesystem TEXT NOT NULL,
    root_identity TEXT NOT NULL,
    UNIQUE(filesystem,root_identity)
);
CREATE TABLE IF NOT EXISTS archive_replicas (
    job_id TEXT PRIMARY KEY,
    recording_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN('recording','export','probe')),
    target_id TEXT NOT NULL REFERENCES archive_bindings(id),
    object_id TEXT NOT NULL UNIQUE,
    source_path TEXT NOT NULL,
    source_identity TEXT NOT NULL,
    bytes INTEGER NOT NULL CHECK(typeof(bytes)='integer' AND bytes>0),
    digest BLOB NOT NULL CHECK(length(digest)=32),
    chunk_hashes BLOB NOT NULL DEFAULT X'',
    source_root TEXT NOT NULL,
    source_filesystem TEXT NOT NULL,
    source_root_identity TEXT NOT NULL,
    source_relative_key TEXT NOT NULL,
    source_operation TEXT NOT NULL,
    export_job_id TEXT UNIQUE,
    export_metadata TEXT CHECK(length(export_metadata)<=65536),
    stage_identity TEXT,
    stage_bytes INTEGER NOT NULL DEFAULT 0 CHECK(stage_bytes>=0 AND stage_bytes<=bytes),
    version TEXT,
    state TEXT NOT NULL CHECK(state IN('queued','copying','ready','failed','cancelled','restoring','restored','deleting','deleted')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0),
    cancelled INTEGER NOT NULL DEFAULT 0 CHECK(cancelled IN(0,1)),
    local_evicted INTEGER NOT NULL DEFAULT 0 CHECK(local_evicted IN(0,1,2)),
    source_retirement_operation TEXT,
    action TEXT NOT NULL DEFAULT '' CHECK(action IN('','evict','restore')),
    action_attempts INTEGER NOT NULL DEFAULT 0 CHECK(action_attempts>=0),
    restore_operation TEXT,
    restore_identity TEXT,
    restore_bytes INTEGER NOT NULL DEFAULT 0 CHECK(restore_bytes>=0 AND restore_bytes<=bytes),
    probe_acknowledged INTEGER NOT NULL DEFAULT 0 CHECK(probe_acknowledged IN(0,1)),
    cleanup_identity TEXT,
    cleanup_bytes INTEGER,
    cleanup_digest BLOB,
    cleanup_key TEXT,
    cleanup_complete INTEGER NOT NULL DEFAULT 0 CHECK(cleanup_complete IN(0,1)),
    cleanup_acknowledged INTEGER NOT NULL DEFAULT 0 CHECK(cleanup_acknowledged IN(0,1)),
    target_reserved_bytes INTEGER NOT NULL DEFAULT 0 CHECK(target_reserved_bytes>=0),
    target_materialized_bytes INTEGER NOT NULL DEFAULT 0 CHECK(target_materialized_bytes>=0 AND target_materialized_bytes<=target_reserved_bytes),
    error TEXT CHECK(length(error)<=256),
    UNIQUE(kind,recording_id)
);
CREATE VIEW IF NOT EXISTS archive_active_recordings AS
    SELECT r.id FROM recording_files r WHERE r.finalized=1 AND r.cleanup_pending=0
      AND NOT EXISTS(SELECT 1 FROM recording_maintenance_claims c WHERE c.recording_id=r.id AND c.active=1)
      AND NOT EXISTS(SELECT 1 FROM storage_recording_retirements q WHERE q.recording_id=r.id AND q.complete=0)
      AND NOT EXISTS(SELECT 1 FROM storage_recording_recovery q WHERE q.recording_id=r.id AND q.complete=0);
CREATE VIEW IF NOT EXISTS archive_copy_sources AS
    SELECT a.operation FROM storage_volume_allocations a
    JOIN storage_volume_bindings b ON b.id=a.volume_id AND b.generation=a.generation
    WHERE a.state='published' AND (a.kind='export' OR (a.kind='recording'
        AND EXISTS(SELECT 1 FROM archive_active_recordings r WHERE r.id=a.object_id)))
      AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.object_id=a.object_id AND m.kind=a.kind
        AND (m.phase NOT IN('complete','cancelled') OR m.receipt_acknowledged=0))
      AND NOT EXISTS(SELECT 1 FROM archive_replicas r WHERE r.kind=a.kind AND r.recording_id=a.object_id
        AND NOT (r.state='cancelled' AND r.cleanup_acknowledged=1));
CREATE INDEX IF NOT EXISTS archive_ready_export_owner
    ON archive_replicas(json_extract(export_metadata,'$.requester_id'),
        json_extract(export_metadata,'$.created_at_ms') DESC,export_job_id)
    WHERE kind='export' AND state='ready' AND json_valid(export_metadata);
CREATE INDEX IF NOT EXISTS archive_replicas_state ON archive_replicas(state,job_id);
-- Earlier catalogs did not timestamp verified replicas. A missing observation has no age.
CREATE TABLE IF NOT EXISTS archive_verified_at (
    job_id TEXT PRIMARY KEY REFERENCES archive_replicas(job_id) ON DELETE CASCADE,
    version TEXT NOT NULL,
    verified_ms INTEGER NOT NULL CHECK(verified_ms>0)
);
CREATE TABLE IF NOT EXISTS archive_reverification_retries (
    job_id TEXT PRIMARY KEY REFERENCES archive_replicas(job_id) ON DELETE CASCADE,
    attempts INTEGER NOT NULL CHECK(attempts>=0),
    retry_after_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS archive_deletion_plans (
    id TEXT PRIMARY KEY,
    actor TEXT NOT NULL,
    target_id TEXT NOT NULL REFERENCES archive_bindings(id),
    revision TEXT NOT NULL,
    nonce_hash TEXT NOT NULL CHECK(length(nonce_hash)=64),
    expires_ms INTEGER NOT NULL,
    confirmed_ms INTEGER,
    snapshot TEXT NOT NULL CHECK(length(snapshot)<=65536)
);
CREATE INDEX IF NOT EXISTS archive_deletion_plans_expiry ON archive_deletion_plans(expires_ms);
CREATE TABLE IF NOT EXISTS archive_deletion_items (
    job_id TEXT PRIMARY KEY REFERENCES archive_replicas(job_id),
    plan_id TEXT NOT NULL REFERENCES archive_deletion_plans(id) ON DELETE CASCADE,
    operation TEXT NOT NULL UNIQUE,
    phase TEXT NOT NULL CHECK(phase IN('queued','claimed','retired','acknowledged','blocked')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0)
);
CREATE INDEX IF NOT EXISTS archive_pending_deletions_by_job ON archive_deletion_items(job_id)
    WHERE phase IN('queued','claimed','retired');
CREATE INDEX IF NOT EXISTS archive_deletion_items_plan ON archive_deletion_items(plan_id);
CREATE TABLE IF NOT EXISTS archive_deletion_deferred_retention (
    recording_id TEXT PRIMARY KEY REFERENCES recording_files(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS archive_deletion_claimed ON archive_replicas(kind,recording_id) WHERE state='deleting';
CREATE TRIGGER IF NOT EXISTS archive_deletion_fence_primary
BEFORE UPDATE OF state,file_identity,digest,bytes,destination_path ON storage_volume_allocations
WHEN EXISTS(SELECT 1 FROM archive_replicas WHERE kind=OLD.kind AND recording_id=OLD.object_id AND state='deleting')
BEGIN SELECT RAISE(ABORT,'archive deletion protects the verified primary'); END;
CREATE TRIGGER IF NOT EXISTS archive_deletion_fence_export_cleanup
BEFORE INSERT ON storage_export_cleanup
WHEN EXISTS(SELECT 1 FROM archive_replicas WHERE kind='export' AND recording_id=NEW.object_id AND state='deleting')
BEGIN SELECT RAISE(ABORT,'archive deletion protects the verified primary'); END;
CREATE TRIGGER IF NOT EXISTS archive_deletion_fence_recording
BEFORE UPDATE OF protected,cleanup_pending,retention_pending ON recording_files
WHEN (NEW.protected!=OLD.protected OR NEW.cleanup_pending!=OLD.cleanup_pending OR NEW.retention_pending!=OLD.retention_pending)
  AND EXISTS(SELECT 1 FROM archive_replicas WHERE kind='recording' AND recording_id=OLD.id AND state='deleting')
BEGIN SELECT RAISE(ABORT,'archive deletion is in progress'); END;
CREATE TRIGGER IF NOT EXISTS archive_deletion_fence_hold_insert
BEFORE INSERT ON recording_retention_decisions
WHEN EXISTS(SELECT 1 FROM archive_replicas WHERE kind='recording' AND recording_id=NEW.recording_id AND state='deleting')
BEGIN SELECT RAISE(ABORT,'archive deletion is in progress'); END;
CREATE TRIGGER IF NOT EXISTS archive_deletion_fence_hold_update
BEFORE UPDATE OF policy_revision,policy_fingerprint,event_revision,deadline_ms,matching_rules_json,reason_json ON recording_retention_decisions
WHEN EXISTS(SELECT 1 FROM archive_replicas WHERE kind='recording' AND recording_id=NEW.recording_id AND state='deleting')
BEGIN SELECT RAISE(ABORT,'archive deletion is in progress'); END;
CREATE TRIGGER IF NOT EXISTS archive_deletion_fence_maintenance
BEFORE INSERT ON recording_maintenance_claims
WHEN EXISTS(SELECT 1 FROM archive_replicas WHERE kind='recording' AND recording_id=NEW.recording_id AND state='deleting')
BEGIN SELECT RAISE(ABORT,'archive deletion protects the verified primary'); END;
CREATE INDEX IF NOT EXISTS archive_replicas_pending_eviction
    ON archive_replicas(recording_id) WHERE kind='recording' AND local_evicted=2;
CREATE INDEX IF NOT EXISTS archive_replicas_evicted_recordings
    ON archive_replicas(recording_id) WHERE kind='recording' AND local_evicted!=0;
CREATE INDEX IF NOT EXISTS archive_transfer_reservations
    ON archive_replicas(target_id,job_id,target_reserved_bytes,target_materialized_bytes)
    WHERE target_reserved_bytes>target_materialized_bytes;
CREATE TRIGGER IF NOT EXISTS archive_eviction_fence_protection
BEFORE UPDATE OF protected ON recording_files
WHEN NEW.protected!=0 AND OLD.protected=0
    AND EXISTS(SELECT 1 FROM archive_replicas
               WHERE kind='recording' AND recording_id=OLD.id AND local_evicted=2)
BEGIN SELECT RAISE(ABORT,'archive eviction is in progress'); END;
CREATE TRIGGER IF NOT EXISTS archive_eviction_fence_retention_insert
BEFORE INSERT ON recording_retention_decisions
WHEN EXISTS(SELECT 1 FROM archive_replicas
            WHERE kind='recording' AND recording_id=NEW.recording_id AND local_evicted=2)
BEGIN SELECT RAISE(ABORT,'archive eviction is in progress'); END;
CREATE TRIGGER IF NOT EXISTS archive_eviction_fence_retention_update
BEFORE UPDATE OF policy_revision,policy_fingerprint,event_revision,deadline_ms,matching_rules_json,reason_json
ON recording_retention_decisions
WHEN EXISTS(SELECT 1 FROM archive_replicas
            WHERE kind='recording' AND recording_id=NEW.recording_id AND local_evicted=2)
BEGIN SELECT RAISE(ABORT,'archive eviction is in progress'); END;
