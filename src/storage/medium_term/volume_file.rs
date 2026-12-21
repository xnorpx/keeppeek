use crate::storage::{catalog::RecordingCatalogHandle, volumes::runtime::ReservedFile};
use std::{
    fs::File,
    io::{self, IoSlice, Seek, SeekFrom, Write},
    path::Path,
};

pub(super) enum WriterFile {
    Legacy(File),
    Named(Box<ReservedFile>),
}

impl WriterFile {
    pub(super) fn complete(
        self,
        catalog: Option<&RecordingCatalogHandle>,
        id: &str,
        active: &Path,
        destination: &Path,
    ) -> io::Result<()> {
        match self {
            Self::Legacy(file) => {
                drop(file);
                std::fs::rename(active, destination)?;
                if let Some(catalog) = catalog {
                    update_legacy_recording_path_retried(catalog, id, destination)
                        .map_err(io::Error::other)?;
                }
            }
            Self::Named(mut file) => {
                let evidence = file.evidence().map_err(io::Error::other)?;
                file.finalize(evidence).map_err(io::Error::other)?;
            }
        }
        Ok(())
    }
}

fn update_legacy_recording_path_retried(
    catalog: &RecordingCatalogHandle,
    id: &str,
    destination: &Path,
) -> anyhow::Result<()> {
    const RETRY_DELAYS_MS: [u64; 2] = [50, 100];
    let mut attempt = 0;
    loop {
        match catalog.update_recording_path(id, destination, true) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < RETRY_DELAYS_MS.len() => {
                std::thread::sleep(std::time::Duration::from_millis(RETRY_DELAYS_MS[attempt]));
                attempt += 1;
                tracing::debug!(recording_id = id, attempt, %error, "retrying legacy recording path finalization");
            }
            Err(error) => return Err(error),
        }
    }
}

impl Write for WriterFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Legacy(file) => file.write(bytes),
            Self::Named(file) => file.write(bytes),
        }
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Self::Legacy(file) => file.write_vectored(bufs),
            Self::Named(file) => file.write_vectored(bufs),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Legacy(file) => file.flush(),
            Self::Named(file) => file.flush(),
        }
    }
}

impl Seek for WriterFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Legacy(file) => file.seek(position),
            Self::Named(file) => file.seek(position),
        }
    }
}

/// Platform-appropriate writer for fragmented MP4 segments.
///
/// ponytail: `std::io::BufWriter` disables `write_vectored` for custom wrappers because
/// `Write::is_write_vectored` is unstable. On Unix, `FragmentedMp4Writer` already emits
/// coalesced vectored fragments, so writing straight to `WriterFile` uses kernel `writev(2)`
/// without copying payloads through an intermediate buffer. On Windows, `File::write_vectored`
/// writes one slice per call, so `BufWriter` coalesces slices up to `write_buffer_bytes`.
#[cfg(unix)]
pub(super) struct BufferedWriterFile(WriterFile);

#[cfg(not(unix))]
pub(super) struct BufferedWriterFile(io::BufWriter<WriterFile>);

impl BufferedWriterFile {
    #[cfg(unix)]
    pub(super) const fn with_capacity(_capacity: usize, file: WriterFile) -> Self {
        Self(file)
    }

    #[cfg(not(unix))]
    pub(super) fn with_capacity(capacity: usize, file: WriterFile) -> Self {
        Self(io::BufWriter::with_capacity(capacity, file))
    }

    #[cfg(unix)]
    pub(super) fn into_inner(self) -> io::Result<WriterFile> {
        Ok(self.0)
    }

    #[cfg(not(unix))]
    pub(super) fn into_inner(self) -> io::Result<WriterFile> {
        self.0.into_inner().map_err(io::IntoInnerError::into_error)
    }
}

impl Write for BufferedWriterFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            match self.0.write(bytes) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                other => return other,
            }
        }
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        loop {
            match self.0.write_vectored(bufs) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                other => return other,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Seek for BufferedWriterFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.seek(position)
    }
}
