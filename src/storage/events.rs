use crate::{
    operational_events::OperationalEvent,
    storage::{RecordingCatalogHandle, catalog::EventPublicationIdentity, metadata::TimelineEvent},
};
use reo_proto::MAX_SNAPSHOT_BYTES;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

const THUMBNAIL_WIDTH: u32 = 384;
const THUMBNAIL_HEIGHT: u32 = 216;
const JPEG_QUALITY: u8 = 82;
const PUBLISHED_IMAGE_DIMENSION_MAX: u32 = 8_192;
const PUBLISHED_IMAGE_ALLOCATION_MAX: u64 = 64 * 1024 * 1024;

pub(crate) mod jpeg;
mod native;
mod placement;

#[cfg(test)]
mod placement_tests;

#[derive(Clone)]
pub struct EventStore {
    catalog: RecordingCatalogHandle,
    thumbnail_root: PathBuf,
    max_thumbnail_bytes: u64,
    volume_storage: Option<std::sync::Arc<super::volumes::runtime::Manager>>,
    volume_mover: Option<super::volumes::runtime::worker::Handle>,
    volume_groups:
        std::sync::Arc<std::sync::RwLock<std::collections::HashMap<String, Vec<String>>>>,
}

#[derive(Debug)]
pub(crate) enum PublishedImageCommitError {
    Invalid(anyhow::Error),
    Conflict(Option<u64>),
    Storage(anyhow::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishedImageCommit {
    Stored,
    Existing,
}

impl std::fmt::Display for PublishedImageCommitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(error) => write!(formatter, "invalid published image: {error}"),
            Self::Conflict(Some(revision)) => {
                write!(
                    formatter,
                    "published image conflicts with revision {revision}"
                )
            }
            Self::Conflict(None) => formatter.write_str("published image revision conflicts"),
            Self::Storage(error) => write!(formatter, "published image storage failed: {error}"),
        }
    }
}

impl std::error::Error for PublishedImageCommitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(error) | Self::Storage(error) => Some(error.as_ref()),
            Self::Conflict(_) => None,
        }
    }
}

impl EventStore {
    /// Creates an event store bound to the configured managed storage volumes.
    pub fn from_storage(
        catalog: RecordingCatalogHandle,
        storage: &super::engine::StorageConfig,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            storage.volume_runtime.is_some(),
            "named volume runtime is required"
        );
        Ok(Self {
            catalog,
            thumbnail_root: storage.event_thumbnail_path.clone(),
            max_thumbnail_bytes: storage.event_thumbnail_max_bytes,
            volume_storage: storage.volume_runtime.clone(),
            volume_mover: storage.volume_mover.clone(),
            volume_groups: std::sync::Arc::clone(&storage.volume_groups),
        })
    }

    pub fn new(
        catalog: RecordingCatalogHandle,
        thumbnail_root: &Path,
        max_thumbnail_bytes: u64,
    ) -> anyhow::Result<Self> {
        fs::create_dir_all(thumbnail_root)?;
        let store = Self {
            catalog,
            thumbnail_root: thumbnail_root.canonicalize()?,
            max_thumbnail_bytes,
            volume_storage: None,
            volume_mover: None,
            volume_groups: Default::default(),
        };
        store.enforce_thumbnail_limit()?;
        Ok(store)
    }

    #[cfg(test)]
    pub(crate) fn with_volume_storage(mut self, storage: &super::engine::StorageConfig) -> Self {
        self.volume_storage.clone_from(&storage.volume_runtime);
        self.volume_mover.clone_from(&storage.volume_mover);
        self.volume_groups = std::sync::Arc::clone(&storage.volume_groups);
        self
    }

    pub fn insert(&self, event: TimelineEvent) -> anyhow::Result<()> {
        self.catalog.insert_event(event)
    }

    pub fn insert_preserving_attachments(
        &self,
        event: TimelineEvent,
    ) -> anyhow::Result<TimelineEvent> {
        self.catalog.insert_event_preserving_attachments(event)
    }

    pub fn close(&self, id: &str, end_time_ms: i64) -> anyhow::Result<()> {
        self.catalog.close_event(id, end_time_ms)
    }

    /// Returns the committed ending, or no revision for a missing or already closed event.
    pub(crate) fn close_native_event(
        &self,
        id: &str,
        end_time_ms: i64,
    ) -> anyhow::Result<Option<TimelineEvent>> {
        self.catalog.close_native_event(id, end_time_ms)
    }

    /// Commits at most 64 endings atomically and returns one result per input.
    pub(crate) fn close_native_events(
        &self,
        endings: &[(String, i64)],
    ) -> anyhow::Result<Vec<Option<TimelineEvent>>> {
        self.catalog.close_native_events(endings)
    }

    pub fn events_in_range(
        &self,
        camera_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> anyhow::Result<Vec<TimelineEvent>> {
        self.catalog.events_in_range(camera_id, start_ms, end_ms)
    }

    pub fn event_by_id(&self, id: &str) -> anyhow::Result<Option<TimelineEvent>> {
        self.catalog.event_by_id(id)
    }

    pub(crate) fn event_publication_identity(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<EventPublicationIdentity>> {
        self.catalog.event_publication_identity(id)
    }

    pub(crate) fn upsert_operational_event(&self, event: OperationalEvent) -> anyhow::Result<()> {
        self.catalog.upsert_operational_event(event)
    }

    pub(crate) fn operational_events_in_range(
        &self,
        camera_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> anyhow::Result<Vec<OperationalEvent>> {
        self.catalog
            .operational_events_in_range(camera_id, start_ms, end_ms)
    }

    pub(crate) fn open_operational_events(&self) -> anyhow::Result<Vec<OperationalEvent>> {
        self.catalog.open_operational_events()
    }

    pub fn save_thumbnail(
        &self,
        camera_id: &str,
        event_id: &str,
        jpeg: &[u8],
    ) -> anyhow::Result<()> {
        if !safe_event_id(event_id) {
            anyhow::bail!("invalid event identifier");
        }
        if jpeg.len() > MAX_SNAPSHOT_BYTES {
            anyhow::bail!("event snapshot exceeds {MAX_SNAPSHOT_BYTES} bytes");
        }
        let event = self
            .catalog
            .event_by_id(event_id)?
            .ok_or_else(|| anyhow::anyhow!("event was not found"))?;
        if event.camera_id != camera_id {
            anyhow::bail!("event does not belong to camera");
        }

        let decoded = jpeg::decode_bounded_jpeg(
            jpeg,
            jpeg::JpegDecodeLimits {
                max_width: PUBLISHED_IMAGE_DIMENSION_MAX,
                max_height: PUBLISHED_IMAGE_DIMENSION_MAX,
                max_alloc_bytes: PUBLISHED_IMAGE_ALLOCATION_MAX,
            },
        )?;
        let thumbnail = decoded.thumbnail(THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT);
        let encoded = encode_jpeg(&thumbnail)?;
        if self.commit_named_snapshot(event, &encoded)? {
            return Ok(());
        }
        let byte_len = u64::try_from(encoded.len())?;
        let filename = format!("{event_id}.jpg");
        let destination = self.thumbnail_root.join(&filename);
        let temporary = self.thumbnail_root.join(format!(".{event_id}.tmp"));
        fs::write(&temporary, encoded)?;
        fs::rename(&temporary, &destination)?;
        if let Err(error) = self
            .catalog
            .attach_event_thumbnail(event_id, &filename, byte_len)
        {
            let _ = fs::remove_file(destination);
            return Err(error);
        }
        self.enforce_thumbnail_limit()?;
        Ok(())
    }

    /// Atomically commits an event revision together with its validated JPEG image.
    pub fn commit_event_image(
        &self,
        publication_id: &str,
        event: TimelineEvent,
        jpeg: &[u8],
    ) -> anyhow::Result<()> {
        self.commit_published_image(publication_id, event, jpeg)
            .map(|_| ())
            .map_err(anyhow::Error::from)
    }

    pub(crate) fn commit_published_image(
        &self,
        publication_id: &str,
        event: TimelineEvent,
        jpeg: &[u8],
    ) -> Result<PublishedImageCommit, PublishedImageCommitError> {
        use PublishedImageCommitError::Storage;
        let publication = self.validate_publication_image(publication_id, &event, jpeg)?;
        let previous = self.catalog.event_by_id(&event.id).map_err(Storage)?;
        if self.check_published_revision(&event, &publication, jpeg, previous.as_ref())? {
            return Ok(PublishedImageCommit::Existing);
        }
        let attachment_id = event
            .canonical_attachment_id
            .clone()
            .expect("validated canonical descriptor");
        if self
            .commit_named_images(
                event.clone(),
                Some(publication.clone()),
                &[(attachment_id, jpeg)],
            )
            .map_err(Storage)?
        {
            return Ok(PublishedImageCommit::Stored);
        }
        self.write_legacy_published_image(event, publication, jpeg, previous)
    }

    fn validate_publication_image(
        &self,
        publication_id: &str,
        event: &TimelineEvent,
        jpeg: &[u8],
    ) -> Result<EventPublicationIdentity, PublishedImageCommitError> {
        use PublishedImageCommitError::Invalid;
        if !safe_event_id(&event.id) || !safe_event_id(publication_id) {
            return Err(Invalid(anyhow::anyhow!(
                "invalid event or publication identifier"
            )));
        }
        let descriptor = event.canonical_attachment().ok_or_else(|| {
            Invalid(anyhow::anyhow!(
                "published event has no canonical attachment"
            ))
        })?;
        let jpeg_len = u64::try_from(jpeg.len()).map_err(|error| Invalid(error.into()))?;
        if descriptor.content_type != "image/jpeg" || descriptor.byte_len != Some(jpeg_len) {
            return Err(Invalid(anyhow::anyhow!(
                "published event image does not match its descriptor"
            )));
        }
        if jpeg.len() > MAX_SNAPSHOT_BYTES
            || (self.max_thumbnail_bytes != 0 && jpeg_len > self.max_thumbnail_bytes)
        {
            return Err(Invalid(anyhow::anyhow!(
                "published event image exceeds the storage limit"
            )));
        }
        validate_published_jpeg(jpeg).map_err(Invalid)?;

        let publication = EventPublicationIdentity {
            publication_id: publication_id.to_owned(),
            fingerprint: published_image_fingerprint(publication_id, event, jpeg)
                .map_err(Invalid)?,
        };
        Ok(publication)
    }

    fn check_published_revision(
        &self,
        event: &TimelineEvent,
        publication: &EventPublicationIdentity,
        jpeg: &[u8],
        previous: Option<&TimelineEvent>,
    ) -> Result<bool, PublishedImageCommitError> {
        use PublishedImageCommitError::Storage;
        match previous {
            Some(stored) if event.revision == stored.revision => {
                let stored_publication = self
                    .catalog
                    .event_publication_identity(&event.id)
                    .map_err(Storage)?;
                if stored_publication.as_ref() == Some(publication) {
                    stored.thumbnail_filename.as_deref().ok_or_else(|| {
                        Storage(anyhow::anyhow!("published event image is missing"))
                    })?;
                    let (stored_path, _lease) = self
                        .leased_attachment_path(
                            stored,
                            stored
                                .canonical_attachment_id
                                .as_deref()
                                .expect("validated canonical descriptor"),
                        )
                        .map_err(Storage)?
                        .ok_or_else(|| {
                            Storage(anyhow::anyhow!("published event image is unavailable"))
                        })?;
                    let stored_jpeg =
                        fs::read(stored_path).map_err(|error| Storage(error.into()))?;
                    if stored_jpeg == jpeg {
                        return Ok(true);
                    }
                }
                return Err(PublishedImageCommitError::Conflict(Some(stored.revision)));
            }
            Some(stored)
                if event.revision < stored.revision
                    || event.camera_id != stored.camera_id
                    || event.source != stored.source =>
            {
                return Err(PublishedImageCommitError::Conflict(Some(stored.revision)));
            }
            None if event.revision != 1 => {
                return Err(PublishedImageCommitError::Conflict(None));
            }
            Some(_) | None => {}
        }
        Ok(false)
    }

    fn write_legacy_published_image(
        &self,
        mut event: TimelineEvent,
        publication: EventPublicationIdentity,
        jpeg: &[u8],
        previous: Option<TimelineEvent>,
    ) -> Result<PublishedImageCommit, PublishedImageCommitError> {
        use PublishedImageCommitError::Storage;
        let previous = self.legacy_image_references(previous).map_err(Storage)?;
        let filename = format!("{}--r{}.jpg", event.id, event.revision);
        let destination = self.thumbnail_root.join(&filename);
        let temporary = self
            .thumbnail_root
            .join(format!(".publication-{}.tmp", uuid::Uuid::new_v4()));
        let promote = (|| -> std::io::Result<()> {
            crate::config::write_private_file(&temporary, jpeg)?;
            // Windows requires write access for FlushFileBuffers.
            fs::OpenOptions::new()
                .write(true)
                .open(&temporary)?
                .sync_all()?;
            if destination.exists() {
                fs::remove_file(&destination)?;
            }
            fs::rename(&temporary, &destination)?;
            fs::OpenOptions::new()
                .write(true)
                .open(&destination)?
                .sync_all()?;
            #[cfg(unix)]
            sync_directory(&self.thumbnail_root)?;
            Ok(())
        })();
        if let Err(error) = promote {
            let _ = fs::remove_file(&temporary);
            return Err(Storage(error.into()));
        }
        event.thumbnail_filename = Some(filename.clone());
        if let Err(error) = self.catalog.insert_published_event(event, publication) {
            let _ = fs::remove_file(destination);
            return Err(Storage(error));
        }
        if let Some(previous_filename) = previous.and_then(|event| event.thumbnail_filename)
            && previous_filename != filename
            && safe_image_filename(&previous_filename)
        {
            let _ = fs::remove_file(self.thumbnail_root.join(previous_filename));
        }
        if let Err(error) = self.enforce_thumbnail_limit() {
            tracing::warn!(%error, "unable to enforce event image retention after commit");
        }
        Ok(PublishedImageCommit::Stored)
    }

    pub fn thumbnail_path(
        &self,
        camera_id: &str,
        event_id: &str,
    ) -> anyhow::Result<Option<PathBuf>> {
        if !safe_event_id(event_id) {
            return Ok(None);
        }
        let Some(event) = self.catalog.event_by_id(event_id)? else {
            return Ok(None);
        };
        if event.camera_id != camera_id {
            return Ok(None);
        }
        if let Some(attachment) = &event.canonical_attachment_id
            && let Some(path) = self.named_image_path(event_id, attachment)?
        {
            return Ok(Some(path));
        }
        let Some(filename) = event.thumbnail_filename else {
            return Ok(None);
        };
        if !safe_image_filename(&filename) {
            return Ok(None);
        }
        let candidate = self.thumbnail_root.join(filename);
        let Ok(candidate) = candidate.canonicalize() else {
            return Ok(None);
        };
        if !candidate.starts_with(&self.thumbnail_root) {
            return Ok(None);
        }
        Ok(Some(candidate))
    }

    /// Checks canonical image availability in bounded catalog batches instead of per-event queries.
    pub(crate) fn batch_thumbnail_availability(
        &self,
        items: &[(&str, Option<&str>, Option<&str>)],
    ) -> Vec<bool> {
        let mut results = vec![false; items.len()];
        let named = self.resolve_named_image_batch(items);
        let named_valid = self.volume_storage.as_ref().map(|manager| {
            let locations: Vec<_> = named.iter().map(Option::as_ref).collect();
            manager.has_owned_batch(&locations)
        });
        for (index, (event_id, _, legacy_filename)) in items.iter().enumerate() {
            if !safe_event_id(event_id) {
                continue;
            }
            if named.get(index).and_then(Option::as_ref).is_some() {
                results[index] = named_valid
                    .as_ref()
                    .and_then(|flags| flags.get(index).copied())
                    .unwrap_or(false);
                continue;
            }
            results[index] = legacy_filename
                .is_some_and(|filename| self.legacy_thumbnail_path(filename).is_some());
        }
        results
    }

    /// Resolves canonical thumbnail paths in bounded catalog batches for timeline/event responses.
    pub(crate) fn batch_thumbnail_paths(
        &self,
        items: &[(&str, Option<&str>, Option<&str>)],
    ) -> Vec<Option<PathBuf>> {
        let mut results = vec![None; items.len()];
        let named = self.resolve_named_image_batch(items);
        for (index, (event_id, _, legacy_filename)) in items.iter().enumerate() {
            if !safe_event_id(event_id) {
                continue;
            }
            if let Some(location) = named.get(index).and_then(Option::as_ref) {
                results[index] = self
                    .volume_storage
                    .as_ref()
                    .and_then(|manager| manager.owned_path(location).ok());
                continue;
            }
            results[index] =
                legacy_filename.and_then(|filename| self.legacy_thumbnail_path(filename));
        }
        results
    }

    fn resolve_named_image_batch(
        &self,
        items: &[(&str, Option<&str>, Option<&str>)],
    ) -> Vec<Option<super::catalog::locations::Location>> {
        let mut resolved = vec![None; items.len()];
        if self.volume_storage.is_none() || items.is_empty() {
            return resolved;
        }
        let mut requested = Vec::new();
        for (index, (event_id, attachment_id, _)) in items.iter().enumerate() {
            if let Some(attachment) = attachment_id
                && safe_event_id(event_id)
                && !attachment.is_empty()
                && attachment.len() <= 256
                && !attachment.chars().any(char::is_control)
            {
                requested.push((index, ((*event_id).to_owned(), (*attachment).to_owned())));
            }
        }
        // ponytail: Reuse bounded batches of 256 through the existing volume location actor.
        for chunk in requested.chunks(256) {
            let pairs = chunk.iter().map(|(_, pair)| pair.clone()).collect();
            let Ok(super::catalog::locations::Reply::ImageLocations(locations)) = self
                .catalog
                .volume_location(super::catalog::locations::Request::Images(pairs))
            else {
                continue;
            };
            for ((index, _), location) in chunk.iter().zip(locations) {
                resolved[*index] = location;
            }
        }
        resolved
    }

    fn legacy_thumbnail_path(&self, filename: &str) -> Option<PathBuf> {
        if !safe_image_filename(filename) {
            return None;
        }
        let candidate = self.thumbnail_root.join(filename).canonicalize().ok()?;
        candidate
            .starts_with(&self.thumbnail_root)
            .then_some(candidate)
    }

    fn enforce_thumbnail_limit(&self) -> anyhow::Result<()> {
        if self.max_thumbnail_bytes == 0 {
            return Ok(());
        }
        let referenced = self
            .catalog
            .event_thumbnail_filenames()?
            .into_iter()
            .collect::<HashSet<_>>();
        let mut thumbnails = fs::read_dir(&self.thumbnail_root)?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                let filename = path.file_name()?.to_str()?.to_owned();
                let metadata = entry.metadata().ok()?;
                (safe_image_filename(&filename) && referenced.contains(&filename)).then_some((
                    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    filename,
                    path,
                    metadata.len(),
                ))
            })
            .collect::<Vec<_>>();
        let mut total = thumbnails.iter().map(|(_, _, _, bytes)| bytes).sum::<u64>();
        thumbnails.sort_unstable_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
        for (_, filename, path, bytes) in thumbnails {
            if total <= self.max_thumbnail_bytes {
                break;
            }
            self.catalog.detach_event_thumbnail_file(&filename)?;
            fs::remove_file(path)?;
            total = total.saturating_sub(bytes);
        }
        Ok(())
    }
}

fn encode_jpeg(image: &jpeg::RgbFrame) -> anyhow::Result<Vec<u8>> {
    Ok(jpeg::encode_jpeg(image, JPEG_QUALITY)?)
}

pub(crate) fn jpeg_dimensions(jpeg: &[u8]) -> anyhow::Result<(u32, u32)> {
    let decoded = jpeg::decode_bounded_jpeg(
        jpeg,
        jpeg::JpegDecodeLimits {
            max_width: PUBLISHED_IMAGE_DIMENSION_MAX,
            max_height: PUBLISHED_IMAGE_DIMENSION_MAX,
            max_alloc_bytes: PUBLISHED_IMAGE_ALLOCATION_MAX,
        },
    )?;
    Ok(decoded.dimensions())
}

fn validate_published_jpeg(jpeg: &[u8]) -> anyhow::Result<()> {
    jpeg_dimensions(jpeg).map(|_| ())
}

fn published_image_fingerprint(
    publication_id: &str,
    event: &TimelineEvent,
    jpeg: &[u8],
) -> anyhow::Result<String> {
    let metadata = serde_json::to_vec(&(1_u8, publication_id, event))?;
    let mut hasher = Sha256::new();
    hasher.update(u64::try_from(metadata.len())?.to_be_bytes());
    hasher.update(metadata);
    hasher.update(u64::try_from(jpeg.len())?.to_be_bytes());
    hasher.update(jpeg);
    Ok(encode_lower_hex(hasher.finalize()))
}

fn encode_lower_hex(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;

    let bytes = bytes.as_ref();
    let mut encoded = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        write!(encoded, "{byte:02x}").expect("writing to a string cannot fail");
    }
    encoded
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> std::io::Result<()> {
    fs::File::open(path)?.sync_all()
}

fn safe_image_filename(filename: &str) -> bool {
    filename.ends_with(".jpg")
        && !matches!(filename, "." | "..")
        && filename
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn safe_event_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{RecordingCatalog, metadata::EventSource};

    fn jpeg_with_declared_dimensions(width: u16, height: u16) -> Vec<u8> {
        let mut jpeg = encode_jpeg(&jpeg::RgbFrame::solid(16, 16, [0, 0, 0])).unwrap();
        let sof = jpeg
            .windows(2)
            .position(|marker| marker == [0xff, 0xc0])
            .expect("test JPEG must contain a baseline start-of-frame marker");
        jpeg[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
        jpeg[sof + 7..sof + 9].copy_from_slice(&width.to_be_bytes());
        jpeg
    }

    #[test]
    fn published_jpeg_validation_bounds_dimensions_and_decoded_allocation() {
        let valid = encode_jpeg(&jpeg::RgbFrame::solid(16, 16, [0, 0, 0])).unwrap();
        validate_published_jpeg(&valid).unwrap();

        for jpeg in [
            jpeg_with_declared_dimensions(8_193, 16),
            jpeg_with_declared_dimensions(8_192, 8_192),
        ] {
            let error = validate_published_jpeg(&jpeg).unwrap_err();
            assert!(matches!(
                error.downcast_ref::<jpeg::JpegError>(),
                Some(jpeg::JpegError::Limits(_))
            ));
        }
    }

    #[test]
    fn published_image_revision_replaces_the_catalog_and_previous_file() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-published-image-revision-{}",
            rand::random::<u64>()
        ));
        let thumbnail_root = root.join("thumbnails");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let events = catalog.handle();
        let store = EventStore::new(events.clone(), &thumbnail_root, 0).unwrap();
        let first = encode_jpeg(&jpeg::RgbFrame::solid(16, 16, [0, 0, 0])).unwrap();
        let second = encode_jpeg(&jpeg::RgbFrame::solid(24, 16, [0, 0, 0])).unwrap();
        for (revision, jpeg) in [(1, &first), (2, &second)] {
            store
                .commit_published_image(
                    &format!("publication-{revision}"),
                    TimelineEvent {
                        id: "published-event".to_owned(),
                        revision,
                        camera_id: "front-door".to_owned(),
                        stream: Some("sub".to_owned()),
                        source: EventSource::KeepPeek,
                        kind: "person".to_owned(),
                        start_time_ms: 1_000,
                        end_time_ms: None,
                        confidence: Some(0.9),
                        bbox: None,
                        bbox_attachment_id: Some("snapshot".to_owned()),
                        zone: None,
                        text: None,
                        payload: None,
                        attachments: vec![crate::storage::metadata::EventAttachment {
                            id: "snapshot".to_owned(),
                            attachment_type: "snapshot".to_owned(),
                            content_type: "image/jpeg".to_owned(),
                            byte_len: Some(jpeg.len() as u64),
                            ordinal: 0,
                            timestamp_ms: Some(1_000),
                            text: None,
                        }],
                        canonical_attachment_id: Some("snapshot".to_owned()),
                        icon_key: "person".to_owned(),
                        rejected_icon_key: None,
                        thumbnail_filename: None,
                        object: None,
                        related_objects: Vec::new(),
                        scene: None,
                    },
                    jpeg,
                )
                .unwrap();
        }

        let stored = events.event_by_id("published-event").unwrap().unwrap();
        assert_eq!(stored.revision, 2);
        assert_eq!(stored.attachments[0].byte_len, Some(second.len() as u64));
        let mut stale = stored;
        stale.thumbnail_filename = None;
        stale.attachments[0].byte_len = Some(first.len() as u64);
        store
            .commit_published_image("publication-2", stale, &first)
            .unwrap_err();
        assert!(!thumbnail_root.join("published-event--r1.jpg").exists());
        assert_eq!(
            fs::read(thumbnail_root.join("published-event--r2.jpg")).unwrap(),
            second
        );

        drop(store);
        drop(events);
        catalog.shutdown();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn thumbnail_is_resized_and_requires_camera_ownership() {
        let root = std::env::temp_dir().join(format!("keeppeek-events-{}", rand::random::<u64>()));
        fs::create_dir_all(&root).unwrap();
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let store = EventStore::new(catalog.handle(), &root.join("thumbnails"), 0).unwrap();
        store
            .insert(TimelineEvent {
                id: "event-1".to_owned(),
                revision: 1,
                camera_id: "front-door".to_owned(),
                stream: Some("sub".to_owned()),
                source: EventSource::Camera,
                kind: "motion".to_owned(),
                start_time_ms: 1_000,
                end_time_ms: None,
                confidence: None,
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: Vec::new(),
                canonical_attachment_id: None,
                icon_key: "motion".to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: None,
                object: None,
                related_objects: Vec::new(),
                scene: None,
            })
            .unwrap();

        let source = jpeg::RgbFrame::solid(1_280, 720, [0, 0, 0]);
        let jpeg = encode_jpeg(&source).unwrap();
        store
            .save_thumbnail("front-door", "event-1", &jpeg)
            .unwrap();

        let path = store
            .thumbnail_path("front-door", "event-1")
            .unwrap()
            .unwrap();
        let thumbnail = image::open(path).unwrap();
        assert_eq!((thumbnail.width(), thumbnail.height()), (384, 216));
        assert!(
            store
                .thumbnail_path("back-yard", "event-1")
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .thumbnail_path("front-door", "../event-1")
                .unwrap()
                .is_none()
        );

        drop(store);
        catalog.shutdown();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn thumbnail_accepts_snapshots_below_the_protocol_limit() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-event-snapshot-limit-{}",
            rand::random::<u64>()
        ));
        fs::create_dir_all(&root).unwrap();
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let store = EventStore::new(catalog.handle(), &root.join("thumbnails"), 0).unwrap();

        let jpeg = vec![0; MAX_SNAPSHOT_BYTES - 1];
        let error = store
            .save_thumbnail("front-door", "event-1", &jpeg)
            .unwrap_err();
        assert_eq!(error.to_string(), "event was not found");

        drop(store);
        catalog.shutdown();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn thumbnail_limit_prunes_old_images_and_catalog_references() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-thumbnail-limit-{}",
            rand::random::<u64>()
        ));
        let thumbnail_root = root.join("thumbnails");
        fs::create_dir_all(&root).unwrap();
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let events = catalog.handle();
        for (id, started_at_ms) in [("event-1", 1_000), ("event-2", 2_000)] {
            events
                .insert_event(TimelineEvent {
                    id: id.to_owned(),
                    revision: 1,
                    camera_id: "front-door".to_owned(),
                    stream: None,
                    source: EventSource::Camera,
                    kind: "motion".to_owned(),
                    start_time_ms: started_at_ms,
                    end_time_ms: Some(started_at_ms + 1),
                    confidence: None,
                    bbox: None,
                    bbox_attachment_id: None,
                    zone: None,
                    text: None,
                    payload: None,
                    attachments: Vec::new(),
                    canonical_attachment_id: None,
                    icon_key: "motion".to_owned(),
                    rejected_icon_key: None,
                    thumbnail_filename: None,
                    object: None,
                    related_objects: Vec::new(),
                    scene: None,
                })
                .unwrap();
        }
        let store = EventStore::new(events.clone(), &thumbnail_root, 0).unwrap();
        let jpeg = encode_jpeg(&jpeg::RgbFrame::solid(1_280, 720, [0, 0, 0])).unwrap();
        store
            .save_thumbnail("front-door", "event-1", &jpeg)
            .unwrap();
        store
            .save_thumbnail("front-door", "event-2", &jpeg)
            .unwrap();
        let retained_size = fs::metadata(thumbnail_root.join("event-2.jpg"))
            .unwrap()
            .len();

        let limited = EventStore::new(events, &thumbnail_root, retained_size).unwrap();

        assert!(
            limited
                .thumbnail_path("front-door", "event-1")
                .unwrap()
                .is_none()
        );
        assert!(
            limited
                .thumbnail_path("front-door", "event-2")
                .unwrap()
                .is_some()
        );
        let pruned = limited.event_by_id("event-1").unwrap().unwrap();
        // Detaching the pruned thumbnail bumps revision (2 -> 3) so stored embeddings invalidate.
        assert_eq!(pruned.revision, 3);
        assert_eq!(pruned.canonical_attachment_id.as_deref(), Some("thumbnail"));
        assert_eq!(pruned.attachments[0].id, "thumbnail");
        assert!(pruned.thumbnail_filename.is_none());

        drop(limited);
        drop(store);
        catalog.shutdown();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn thumbnail_limit_prunes_published_revision_files_by_catalog_filename() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-published-image-limit-{}",
            rand::random::<u64>()
        ));
        let thumbnail_root = root.join("thumbnails");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let events = catalog.handle();
        let store = EventStore::new(events.clone(), &thumbnail_root, 0).unwrap();
        let jpeg = encode_jpeg(&jpeg::RgbFrame::solid(16, 16, [0, 0, 0])).unwrap();
        for (id, start_time_ms) in [("published-1", 1_000), ("published-2", 2_000)] {
            store
                .commit_published_image(
                    &format!("publication-{id}"),
                    TimelineEvent {
                        id: id.to_owned(),
                        revision: 1,
                        camera_id: "front-door".to_owned(),
                        stream: Some("sub".to_owned()),
                        source: EventSource::KeepPeek,
                        kind: "person".to_owned(),
                        start_time_ms,
                        end_time_ms: None,
                        confidence: None,
                        bbox: None,
                        bbox_attachment_id: Some("snapshot".to_owned()),
                        zone: None,
                        text: None,
                        payload: None,
                        attachments: vec![crate::storage::metadata::EventAttachment {
                            id: "snapshot".to_owned(),
                            attachment_type: "snapshot".to_owned(),
                            content_type: "image/jpeg".to_owned(),
                            byte_len: Some(jpeg.len() as u64),
                            ordinal: 0,
                            timestamp_ms: Some(start_time_ms),
                            text: None,
                        }],
                        canonical_attachment_id: Some("snapshot".to_owned()),
                        icon_key: "person".to_owned(),
                        rejected_icon_key: None,
                        thumbnail_filename: None,
                        object: None,
                        related_objects: Vec::new(),
                        scene: None,
                    },
                    &jpeg,
                )
                .unwrap();
        }
        let retained_size = fs::metadata(thumbnail_root.join("published-2--r1.jpg"))
            .unwrap()
            .len();
        drop(store);

        let limited = EventStore::new(events, &thumbnail_root, retained_size).unwrap();

        assert!(
            limited
                .thumbnail_path("front-door", "published-1")
                .unwrap()
                .is_none()
        );
        assert!(
            limited
                .thumbnail_path("front-door", "published-2")
                .unwrap()
                .is_some()
        );

        drop(limited);
        catalog.shutdown();
        fs::remove_dir_all(root).unwrap();
    }

    pub(super) fn image_event(id: &str, jpeg: &[u8]) -> TimelineEvent {
        TimelineEvent {
            id: id.to_owned(),
            revision: 1,
            camera_id: "front-door".to_owned(),
            stream: Some("sub".to_owned()),
            source: EventSource::KeepPeek,
            kind: "person".to_owned(),
            start_time_ms: 1_000,
            end_time_ms: None,
            confidence: None,
            bbox: None,
            bbox_attachment_id: Some("snapshot".to_owned()),
            zone: None,
            text: None,
            payload: None,
            attachments: vec![crate::storage::metadata::EventAttachment {
                id: "snapshot".to_owned(),
                attachment_type: "snapshot".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: Some(jpeg.len() as u64),
                ordinal: 0,
                timestamp_ms: Some(1_000),
                text: None,
            }],
            canonical_attachment_id: Some("snapshot".to_owned()),
            icon_key: "person".to_owned(),
            rejected_icon_key: None,
            thumbnail_filename: None,
            object: None,
            related_objects: Vec::new(),
            scene: None,
        }
    }

    #[test]
    fn startup_preserves_unindexed_images_and_missing_references() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-image-preservation-{}",
            uuid::Uuid::new_v4()
        ));
        let thumbnail_root = root.join("thumbnails");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let events = catalog.handle();
        let store = EventStore::new(events.clone(), &thumbnail_root, 0).unwrap();
        let jpeg = encode_jpeg(&jpeg::RgbFrame::solid(16, 16, [0, 0, 0])).unwrap();
        store
            .commit_published_image(
                "publication-retained",
                image_event("retained", &jpeg),
                &jpeg,
            )
            .unwrap();
        let mut missing = image_event("missing", &jpeg);
        missing.thumbnail_filename = Some("missing--r1.jpg".to_owned());
        events.insert_event(missing).unwrap();
        fs::write(thumbnail_root.join("orphan--r1.jpg"), &jpeg).unwrap();
        fs::write(thumbnail_root.join(".publication-interrupted.tmp"), &jpeg).unwrap();
        drop(store);

        let reopened = EventStore::new(events, &thumbnail_root, 0).unwrap();
        for name in [
            "retained--r1.jpg",
            "orphan--r1.jpg",
            ".publication-interrupted.tmp",
        ] {
            assert_eq!(fs::read(thumbnail_root.join(name)).unwrap(), jpeg);
        }
        let missing = reopened.event_by_id("missing").unwrap().unwrap();
        assert_eq!(
            missing.thumbnail_filename.as_deref(),
            Some("missing--r1.jpg")
        );
        assert_eq!(missing.attachments.len(), 1);
        assert_eq!(missing.canonical_attachment_id.as_deref(), Some("snapshot"));
        drop(reopened);
        catalog.shutdown();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn thumbnail_quota_preserves_unindexed_files() {
        let root =
            std::env::temp_dir().join(format!("keeppeek-image-quota-{}", uuid::Uuid::new_v4()));
        let thumbnail_root = root.join("thumbnails");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let store = EventStore::new(catalog.handle(), &thumbnail_root, 0).unwrap();
        let jpeg = encode_jpeg(&jpeg::RgbFrame::solid(16, 16, [0, 0, 0])).unwrap();
        store
            .commit_published_image("publication-owned", image_event("owned", &jpeg), &jpeg)
            .unwrap();
        for name in [
            "unindexed.jpg",
            "unindexed--r1.jpg",
            ".publication-active.tmp",
        ] {
            fs::write(thumbnail_root.join(name), &jpeg).unwrap();
        }
        drop(store);
        let limited = EventStore::new(catalog.handle(), &thumbnail_root, 1).unwrap();
        assert!(!thumbnail_root.join("owned--r1.jpg").exists());
        assert!(
            limited
                .event_by_id("owned")
                .unwrap()
                .unwrap()
                .thumbnail_filename
                .is_none()
        );
        for name in [
            "unindexed.jpg",
            "unindexed--r1.jpg",
            ".publication-active.tmp",
        ] {
            assert_eq!(fs::read(thumbnail_root.join(name)).unwrap(), jpeg);
        }
        drop(limited);
        catalog.shutdown();
        fs::remove_dir_all(root).unwrap();
    }
}
