use std::{ops::Deref, sync::Arc};

/// Owned fields of a [`RecordingStreamIdentity`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordingStreamIdentityInner {
    pub source_id: String,
    pub stream_id: String,
    pub storage_key: String,
}

/// Stable source/stream identity plus the storage-layout key used for recording files.
///
/// Backed by one `Arc` so cloning per ingested frame is a single atomic increment without heap allocations.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordingStreamIdentity(Arc<RecordingStreamIdentityInner>);

impl Deref for RecordingStreamIdentity {
    type Target = RecordingStreamIdentityInner;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl RecordingStreamIdentity {
    pub fn new(
        source_id: impl Into<String>,
        stream_id: impl Into<String>,
        storage_label: &str,
    ) -> Self {
        let stream_id = stream_id.into();
        let storage_key = format!("{storage_label}/{stream_id}");
        Self(Arc::new(RecordingStreamIdentityInner {
            source_id: source_id.into(),
            stream_id,
            storage_key,
        }))
    }

    pub fn legacy(storage_key: impl Into<String>) -> Self {
        let storage_key = storage_key.into();
        let (source_id, stream_id) = storage_key.rsplit_once('/').map_or_else(
            || (storage_key.clone(), "main".to_owned()),
            |(source_id, stream_id)| (source_id.to_owned(), stream_id.to_owned()),
        );
        Self(Arc::new(RecordingStreamIdentityInner {
            source_id,
            stream_id,
            storage_key,
        }))
    }

    pub fn source_id(&self) -> &str {
        &self.0.source_id
    }

    pub fn stream_id(&self) -> &str {
        &self.0.stream_id
    }

    pub fn storage_key(&self) -> &str {
        &self.0.storage_key
    }

    pub fn with_recording_stream(mut self, stream_id: &str) -> Self {
        if self.0.stream_id == stream_id
            && self
                .0
                .storage_key
                .rsplit_once('/')
                .is_some_and(|(_, suffix)| suffix == stream_id)
        {
            return self;
        }
        let storage_label = self
            .0
            .storage_key
            .rsplit_once('/')
            .map_or(self.0.storage_key.as_str(), |(label, _)| label);
        let storage_key = format!("{storage_label}/{stream_id}");
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            inner.storage_key = storage_key;
            inner.stream_id = stream_id.to_owned();
            return self;
        }
        Self(Arc::new(RecordingStreamIdentityInner {
            source_id: self.0.source_id.clone(),
            stream_id: stream_id.to_owned(),
            storage_key,
        }))
    }
}
