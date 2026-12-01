//! Durable ownership across publication, catalog handoff and original-file retirement.
use super::{BUSY_TIMEOUT, Command, RecordingCatalogHandle};
use anyhow::{Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
};

pub struct Move {
    pub id: String,
    pub stream: String,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub staged: uuid::Uuid,
    pub source_identity: String,
    pub source_bytes: u64,
    pub destination_published: bool,
}

pub(super) enum Request {
    Reserve(Move),
    Next(String),
    Publish {
        id: String,
        stage: uuid::Uuid,
        destination_identity: String,
        bytes: i64,
    },
    Published {
        id: String,
        stage: uuid::Uuid,
        file_identity: String,
        bytes: i64,
        retire: bool,
    },
}

pub(super) async fn initialize(db: &turso::Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS legacy_recording_relocations(
        id TEXT PRIMARY KEY REFERENCES recording_files(id) ON DELETE RESTRICT,
        stream TEXT NOT NULL, source TEXT NOT NULL UNIQUE, destination TEXT NOT NULL UNIQUE,
        stage TEXT NOT NULL UNIQUE, source_identity TEXT NOT NULL);
        -- ponytail: Split OR predicates so Turso seeks UNIQUE id/source/destination indexes instead of scanning.
        DROP TRIGGER IF EXISTS legacy_relocation_path_insert;
        CREATE TRIGGER legacy_relocation_path_insert BEFORE INSERT ON recording_files
        WHEN EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE source=NEW.path AND id!=NEW.id)
          OR EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE destination=NEW.path AND id!=NEW.id)
        BEGIN SELECT RAISE(ABORT,'recording location is reserved'); END;
        DROP TRIGGER IF EXISTS legacy_relocation_path_update;
        CREATE TRIGGER legacy_relocation_path_update BEFORE UPDATE OF path ON recording_files
        WHEN EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE id=NEW.id AND source!=NEW.path AND destination!=NEW.path)
          OR EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE source=NEW.path AND id!=NEW.id)
          OR EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE destination=NEW.path AND id!=NEW.id)
        BEGIN SELECT RAISE(ABORT,'recording location is reserved'); END;
        CREATE TRIGGER IF NOT EXISTS legacy_relocation_delete BEFORE DELETE ON recording_files
        WHEN EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE id=OLD.id)
        BEGIN SELECT RAISE(ABORT,'recording relocation is pending'); END;
        CREATE TRIGGER IF NOT EXISTS legacy_relocation_cleanup BEFORE UPDATE OF cleanup_pending ON recording_files
        WHEN NEW.cleanup_pending=1 AND EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE id=NEW.id)
        BEGIN SELECT RAISE(ABORT,'recording relocation is pending'); END;
        DROP TRIGGER IF EXISTS legacy_relocation_maintenance;
        CREATE TRIGGER legacy_relocation_maintenance BEFORE INSERT ON recording_maintenance_claims
        WHEN EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE id=NEW.recording_id)
          OR EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE source=NEW.path)
          OR EXISTS(SELECT 1 FROM legacy_recording_relocations WHERE destination=NEW.path)
        BEGIN SELECT RAISE(ABORT,'recording relocation is pending'); END;").await?;
    Ok(())
}

/// A journal entry pins both paths and the original filesystem identity until handoff finishes.
pub fn ensure_migration_idle(db: &turso::Connection) -> Result<()> {
    pollster::block_on(async {
        let mut schema = db.query(
            "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='legacy_recording_relocations'",
            (),
        ).await?;
        if schema.next().await?.is_some() {
            drop(schema);
            let mut pending = db
                .query("SELECT 1 FROM legacy_recording_relocations LIMIT 1", ())
                .await?;
            ensure!(
                pending.next().await?.is_none(),
                "finish pending recording relocations before moving storage"
            );
        }
        Ok(())
    })
}

fn read(row: &turso::Row) -> Result<Move> {
    Ok(Move {
        id: row.get(0)?,
        stream: row.get(1)?,
        source: PathBuf::from(row.get::<String>(2)?),
        destination: PathBuf::from(row.get::<String>(3)?),
        staged: row.get::<String>(4)?.parse()?,
        source_identity: row.get(5)?,
        destination_published: row.get::<i64>(6)? != 0,
        source_bytes: u64::try_from(row.get::<i64>(7)?)?,
    })
}

const COLUMNS: &str = "id,stream,source,destination,stage,source_identity,
    EXISTS(SELECT 1 FROM recording_files f WHERE f.id=legacy_recording_relocations.id AND f.path=legacy_recording_relocations.destination),
    (SELECT file_bytes FROM recording_files f WHERE f.id=legacy_recording_relocations.id)";

pub(super) async fn dispatch(
    db: &turso::Connection,
    readers: &super::readers::Registry,
    request: Request,
) -> Result<Option<Move>> {
    match request {
        Request::Next(after) => {
            let mut rows=db.query(format!("SELECT {COLUMNS} FROM legacy_recording_relocations WHERE id>?1 ORDER BY id LIMIT 1"),[after]).await?;
            rows.next().await?.as_ref().map(read).transpose()
        }
        Request::Reserve(job) => {
            let path = |p: &Path| {
                p.to_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow::anyhow!("invalid recording path"))
            };
            let source = path(&job.source)?;
            let destination = path(&job.destination)?;
            db.execute("INSERT INTO legacy_recording_relocations(id,stream,source,destination,stage,source_identity)
                  SELECT id,stream_id,?2,?3,?4,?5 FROM recording_files
                  WHERE id=?1 AND path IN (?2,?3) AND stream_id=?6 AND finalized=1 AND cleanup_pending=0
                  AND (path=?3 OR file_identity IS NULL OR file_identity=?5)
                  AND file_bytes=?7 AND file_bytes>0 AND init_offset>=0 AND init_len>=0 AND init_len<=file_bytes-init_offset
                  AND NOT EXISTS(SELECT 1 FROM recording_fragments g WHERE g.recording_id=recording_files.id AND
                    (g.byte_offset<0 OR g.byte_len<0 OR g.byte_len>recording_files.file_bytes-g.byte_offset))
                  AND NOT EXISTS(SELECT 1 FROM recording_files WHERE id!=?1 AND path IN (?2,?3))
                  AND NOT EXISTS(SELECT 1 FROM recording_maintenance_claims WHERE active=1 AND (recording_id=?1 OR path IN (?2,?3)))
                  ON CONFLICT(id) DO NOTHING",turso::params![job.id.as_str(),source,destination,job.staged.to_string(),job.source_identity.as_str(),job.stream.as_str(),i64::try_from(job.source_bytes)?]).await?;
            let mut rows = db
                .query(
                    format!("SELECT {COLUMNS} FROM legacy_recording_relocations WHERE id=?1"),
                    [job.id],
                )
                .await?;
            let row = rows
                .next()
                .await?
                .ok_or_else(|| anyhow::anyhow!("recording is unavailable for relocation"))?;
            let existing = read(&row)?;
            ensure!(
                existing.source == job.source
                    && existing.destination == job.destination
                    && existing.source_identity == job.source_identity,
                "recording relocation identity changed"
            );
            Ok(Some(existing))
        }
        Request::Publish {
            id,
            stage,
            destination_identity,
            bytes,
        } => {
            // Leases and path changes are resolved by this same catalog worker. A
            // reader can acquire the source while its replacement is being staged.
            super::readers::ensure_recording_idle(db, readers, &id, "").await?;
            // Only the path and filesystem identity change. The finalized size and media index
            // were established before relocation and remain the authority after a restart.
            let changed = db.execute(
                "UPDATE recording_files SET path=(SELECT destination FROM legacy_recording_relocations WHERE id=?1), file_identity=?3
                 WHERE id=?1 AND finalized=1 AND cleanup_pending=0 AND file_bytes=?4
                 AND EXISTS(SELECT 1 FROM legacy_recording_relocations m WHERE m.id=?1 AND m.stage=?2 AND recording_files.path IN (m.source,m.destination))",
                turso::params![id,stage.to_string(),destination_identity,bytes],
            ).await?;
            ensure!(
                changed == 1,
                "recording changed before relocation publication"
            );
            Ok(None)
        }
        Request::Published {
            id,
            stage,
            file_identity,
            bytes,
            retire,
        } => {
            let filter = "FROM legacy_recording_relocations WHERE id=?1 AND stage=?2
                     AND EXISTS(SELECT 1 FROM recording_files f WHERE f.id=legacy_recording_relocations.id
                         AND f.path=legacy_recording_relocations.destination AND f.file_identity=?3 AND f.file_bytes=?4)";
            let parameters = turso::params![id, stage.to_string(), file_identity, bytes];
            let matched = if retire {
                db.execute(format!("DELETE {filter}"), parameters).await? == 1
            } else {
                db.query(format!("SELECT 1 {filter}"), parameters)
                    .await?
                    .next()
                    .await?
                    .is_some()
            };
            ensure!(
                matched,
                "published recording no longer matches the durable catalog"
            );
            Ok(None)
        }
    }
}

impl RecordingCatalogHandle {
    fn relocation(&self, request: Request) -> Result<Option<Move>> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::Relocation { request, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog unavailable"))?;
        response
            .recv_timeout(BUSY_TIMEOUT)
            .map_err(|_| anyhow::anyhow!("recording relocation reply unavailable"))?
    }

    pub(crate) fn reserve_relocation(&self, job: Move) -> Result<Move> {
        self.relocation(Request::Reserve(job))?
            .ok_or_else(|| anyhow::anyhow!("missing recording relocation"))
    }
    pub(crate) fn next_relocation(&self, after: &str) -> Result<Option<Move>> {
        self.relocation(Request::Next(after.to_owned()))
    }
    #[tracing::instrument(name = "update_recording_path", level = "trace", skip_all)]
    pub(crate) fn publish_relocation(
        &self,
        job: &Move,
        destination_identity: String,
    ) -> Result<()> {
        self.relocation(Request::Publish {
            id: job.id.clone(),
            stage: job.staged,
            destination_identity,
            bytes: i64::try_from(job.source_bytes)?,
        })?;
        Ok(())
    }

    pub(crate) fn retire_relocation(&self, job: &Move) -> Result<()> {
        self.match_published_relocation(job, true)
    }

    pub(crate) fn verify_published_relocation(&self, job: &Move) -> Result<()> {
        self.match_published_relocation(job, false)
    }

    fn match_published_relocation(&self, job: &Move, retire: bool) -> Result<()> {
        let metadata = std::fs::symlink_metadata(&job.destination)?;
        ensure!(
            metadata.is_file(),
            "published recording is not a regular file"
        );
        let file_identity = super::recording_file_identity(&job.destination, &metadata)
            .ok_or_else(|| anyhow::anyhow!("published recording identity unavailable"))?;
        self.relocation(Request::Published {
            retire,
            id: job.id.clone(),
            stage: job.staged,
            file_identity,
            bytes: i64::try_from(metadata.len())?,
        })?;
        Ok(())
    }
}
