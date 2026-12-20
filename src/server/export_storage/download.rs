use super::*;

struct VerifiedDownload {
    record: ExportJobRecord,
    payload: Vec<u8>,
    from_history: bool,
    permit: crate::privacy::MediaPermit,
    artifact: proto::ExportArtifactKind,
    file_name: Option<String>,
    sha256: Option<String>,
}

#[cfg(test)]
pub(in crate::server) fn download(
    state: &ServerState,
    requester: &str,
    request: proto::DownloadExport,
) -> Result<(proto::ExportDownloadResult, Vec<OutboundDataMessage>), ControlCommandError> {
    download_with_principal(state, requester, None, request)
}

pub(in crate::server) fn download_for_principal(
    state: &ServerState,
    principal: &ApiPrincipal,
    request: proto::DownloadExport,
) -> Result<(proto::ExportDownloadResult, Vec<OutboundDataMessage>), ControlCommandError> {
    download_with_principal(state, &principal.id(), Some(principal), request)
}

fn require_principal_camera(
    state: &ServerState,
    principal: Option<&ApiPrincipal>,
    source_id: &str,
) -> Result<(), ControlCommandError> {
    if let Some(principal) = principal {
        let access = super::super::camera_access::for_principal(state, principal)?;
        super::super::camera_access::require_camera(&access, source_id)?;
    }
    Ok(())
}

fn download_with_principal(
    state: &ServerState,
    requester: &str,
    principal: Option<&ApiPrincipal>,
    request: proto::DownloadExport,
) -> Result<(proto::ExportDownloadResult, Vec<OutboundDataMessage>), ControlCommandError> {
    let (target, channel) = data_channel_target(request.channel)?;
    if target != DataChannelTarget::Reliable {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "export downloads require reliable-data",
        ));
    }
    let requested_artifact = match proto::ExportArtifactKind::try_from(request.artifact) {
        Ok(proto::ExportArtifactKind::Manifest) => proto::ExportArtifactKind::Manifest,
        Ok(proto::ExportArtifactKind::Unspecified | proto::ExportArtifactKind::Media) => {
            proto::ExportArtifactKind::Media
        }
        Err(_) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "unsupported export artifact kind",
            ));
        }
    };
    let VerifiedDownload {
        record,
        payload,
        from_history,
        permit,
        artifact,
        file_name,
        sha256,
    } = match requested_artifact {
        proto::ExportArtifactKind::Manifest => {
            resolve_manifest(state, requester, principal, &request.job_id)?
        }
        _ => resolve(state, requester, principal, &request.job_id)?,
    };
    if permit.deliver(|| ()).is_none() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "camera privacy changed during export download",
        ));
    }
    let chunk_count =
        u32::try_from(payload.len().div_ceil(DATA_MESSAGE_CHUNK_BYTES)).map_err(unavailable)?;
    let messages = payload
        .chunks(DATA_MESSAGE_CHUNK_BYTES)
        .enumerate()
        .map(|(index, chunk)| OutboundDataMessage {
            permit: Some(permit.clone()),
            target,
            group: format!("export:{}", request.job_id),
            message: proto::Message {
                message: Some(proto::message::Message::Export(proto::ExportMessage {
                    message: Some(proto::export_message::Message::FileChunk(
                        proto::ExportFileChunk {
                            job_id: request.job_id.clone(),
                            chunk_index: index as u32,
                            chunk_count,
                            payload: chunk.to_vec(),
                        },
                    )),
                })),
            },
        })
        .collect();
    if from_history {
        downloaded(state, &record)?;
    }
    Ok((
        proto::ExportDownloadResult {
            job: Some(record.job),
            channel: channel as i32,
            chunk_count,
            artifact: artifact as i32,
            file_name,
            sha256,
        },
        messages,
    ))
}

fn resolve_manifest(
    state: &ServerState,
    requester: &str,
    principal: Option<&ApiPrincipal>,
    job_id: &str,
) -> Result<VerifiedDownload, ControlCommandError> {
    let record = snapshot(state, requester, job_id)?;
    require_principal_camera(state, principal, &record.job.source_id)?;
    let permit = derived_media_permit(state, &record.job.source_id, 409)?;
    let summary = record.job.timelapse.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "export job has no timelapse manifest",
        )
    })?;
    let manifest_name = summary
        .manifest_file_name
        .as_deref()
        .filter(|name| safe_export_path_component(name))
        .ok_or_else(|| unavailable("ready timelapse manifest name is invalid"))?;
    let expected_sha = summary
        .manifest_sha256
        .as_deref()
        .ok_or_else(|| unavailable("ready timelapse manifest has no checksum"))?;
    let bytes = manifest_payload(state, &record, manifest_name)?;
    let actual_sha = encode_lower_hex(Sha256::digest(&bytes));
    if actual_sha != expected_sha {
        checksum_failure(state, &record);
        return Err(unavailable(
            "timelapse manifest checksum verification failed; retry the export",
        ));
    }
    Ok(VerifiedDownload {
        file_name: Some(manifest_name.to_owned()),
        sha256: Some(actual_sha),
        record,
        payload: bytes,
        from_history: true,
        permit,
        artifact: proto::ExportArtifactKind::Manifest,
    })
}

fn manifest_payload(
    state: &ServerState,
    record: &ExportJobRecord,
    manifest_name: &str,
) -> Result<Vec<u8>, ControlCommandError> {
    let manifest_id = super::timelapse::manifest_object_id(&record.artifact_id);
    if owned(state.catalog.as_ref(), &manifest_id).map_err(unavailable)? {
        let catalog = state
            .catalog
            .as_ref()
            .ok_or_else(|| unavailable("export catalog unavailable"))?;
        let (location, _lease) = catalog
            .leased_export(&manifest_id)
            .map_err(unavailable)?
            .ok_or_else(|| unavailable("timelapse manifest location unavailable"))?;
        let manager = state
            .storage_config
            .volume_runtime
            .as_ref()
            .ok_or_else(|| unavailable("export volume unavailable"))?;
        let mut file = manager.open_owned(&location).map_err(unavailable)?;
        return read(&mut file, location.bytes);
    }
    let path = export_attempt_directory(state, &record.job.job_id, &record.artifact_id)
        .join(manifest_name);
    let mut file = File::open(&path).map_err(unavailable)?;
    let length = file.metadata().map_err(unavailable)?.len();
    read(&mut file, length)
}

fn resolve(
    state: &ServerState,
    requester: &str,
    principal: Option<&ApiPrincipal>,
    job_id: &str,
) -> Result<VerifiedDownload, ControlCommandError> {
    let local_error = match snapshot(state, requester, job_id) {
        Ok(record) => {
            require_principal_camera(state, principal, &record.job.source_id)?;
            let permit = derived_media_permit(state, &record.job.source_id, 409)?;
            match payload(state, &record) {
                Ok(bytes)
                    if record.job.sha256.as_deref()
                        == Some(&encode_lower_hex(Sha256::digest(&bytes))) =>
                {
                    let file_name = record.job.file_name.clone();
                    let sha256 = record.job.sha256.clone();
                    return Ok(VerifiedDownload {
                        record,
                        payload: bytes,
                        from_history: true,
                        permit,
                        artifact: proto::ExportArtifactKind::Media,
                        file_name,
                        sha256,
                    });
                }
                Ok(_) => {
                    checksum_failure(state, &record);
                    unavailable("export checksum verification failed; retry the export")
                }
                Err(error) => error,
            }
        }
        Err(error) => error,
    };
    let Some((record, archive)) = super::archive::snapshot(state, requester, job_id)? else {
        return Err(local_error);
    };
    require_principal_camera(state, principal, &record.job.source_id)?;
    let permit = derived_media_permit(state, &record.job.source_id, 409)?;
    let bytes = super::archive::payload(state, &archive)?;
    if record.job.sha256.as_deref() != Some(&encode_lower_hex(Sha256::digest(&bytes))) {
        return Err(unavailable("archived export checksum verification failed"));
    }
    let file_name = record.job.file_name.clone();
    let sha256 = record.job.sha256.clone();
    Ok(VerifiedDownload {
        record,
        payload: bytes,
        from_history: false,
        permit,
        artifact: proto::ExportArtifactKind::Media,
        file_name,
        sha256,
    })
}

fn snapshot(
    state: &ServerState,
    requester: &str,
    id: &str,
) -> Result<ExportJobRecord, ControlCommandError> {
    let jobs = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let record = jobs
        .get(id)
        .filter(|record| record.requester_id == requester)
        .ok_or_else(|| {
            ControlCommandError::new(proto::ErrorCode::NotFound, 404, "export job was not found")
        })?;
    if record.job.status != proto::ExportJobStatus::Ready as i32 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "export file is not ready",
        ));
    }
    if record.job.sha256.is_none() {
        return Err(unavailable("ready export has no checksum"));
    }
    Ok(record.clone())
}

fn payload(state: &ServerState, record: &ExportJobRecord) -> Result<Vec<u8>, ControlCommandError> {
    if owned(state.catalog.as_ref(), &record.artifact_id).map_err(unavailable)? {
        let catalog = state
            .catalog
            .as_ref()
            .ok_or_else(|| unavailable("export catalog unavailable"))?;
        let (location, _lease) = catalog
            .leased_export(&record.artifact_id)
            .map_err(unavailable)?
            .ok_or_else(|| unavailable("export location unavailable"))?;
        let manager = state
            .storage_config
            .volume_runtime
            .as_ref()
            .ok_or_else(|| unavailable("export volume unavailable"))?;
        let mut file = manager.open_owned(&location).map_err(unavailable)?;
        read(&mut file, location.bytes)
    } else {
        let path = record
            .path
            .as_ref()
            .ok_or_else(|| unavailable("ready export has no file"))?;
        let mut file = File::open(path).map_err(unavailable)?;
        let length = file.metadata().map_err(unavailable)?.len();
        read(&mut file, length)
    }
}

fn read(file: &mut impl std::io::Read, length: u64) -> Result<Vec<u8>, ControlCommandError> {
    if length > MAX_EXPORT_DOWNLOAD_BYTES {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            413,
            "export file exceeds the browser download limit",
        ));
    }
    let mut bytes = vec![0; usize::try_from(length).map_err(unavailable)?];
    file.read_exact(&mut bytes).map_err(unavailable)?;
    Ok(bytes)
}

fn unavailable(error: impl std::fmt::Display) -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Unavailable,
        503,
        format!("export file is unavailable: {error}"),
    )
}

pub(in crate::server) fn checksum_failure(state: &ServerState, snapshot: &ExportJobRecord) {
    let mut jobs = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(record) = jobs.get_mut(&snapshot.job.job_id)
        && record.artifact_id == snapshot.artifact_id
    {
        let now = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        record.job.status = proto::ExportJobStatus::Failed as i32;
        record.job.error = Some("Export checksum verification failed; retry the export".into());
        record.job.retryable = true;
        record.updated_at_ms = now;
        record.completed_at_ms = Some(now);
        record.path = None;
        persist_export_jobs_logged(state, &jobs, "checksum failure");
    }
    drop(jobs);
    let _ = cleanup_export_attempt_artifacts(state, &snapshot.job.job_id, &snapshot.artifact_id);
}

fn downloaded(state: &ServerState, snapshot: &ExportJobRecord) -> Result<(), ControlCommandError> {
    let mut jobs = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(record) = jobs.get_mut(&snapshot.job.job_id)
        && record.artifact_id == snapshot.artifact_id
    {
        let now = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        record.downloaded_at_ms = Some(now);
        record.updated_at_ms = now;
    }
    super::history::persist(state, &jobs).map_err(unavailable)?;
    Ok(())
}

/// Bounded chunk read from a ready export media or timelapse manifest artifact.
#[derive(Debug, Clone)]
pub(in crate::server) struct ExportChunk {
    pub(in crate::server) export_id: String,
    pub(in crate::server) camera_id: String,
    pub(in crate::server) artifact: &'static str,
    pub(in crate::server) file_name: String,
    pub(in crate::server) sha256: String,
    pub(in crate::server) total_bytes: u64,
    pub(in crate::server) offset: u64,
    pub(in crate::server) bytes_read: usize,
    pub(in crate::server) next_offset: u64,
    pub(in crate::server) eof: bool,
    pub(in crate::server) bytes: Vec<u8>,
}

/// Reads one bounded byte range from a ready export without loading the entire file into memory.
pub(in crate::server) fn read_export_chunk(
    state: &ServerState,
    principal: &ApiPrincipal,
    job_id: &str,
    artifact: proto::ExportArtifactKind,
    offset: u64,
    length: usize,
) -> Result<ExportChunk, ControlCommandError> {
    let requester = principal.id();
    let record = snapshot(state, &requester, job_id)?;
    require_principal_camera(state, Some(principal), &record.job.source_id)?;
    let permit = derived_media_permit(state, &record.job.source_id, 409)?;
    let (artifact_label, file_name, sha256, total_bytes, bytes) = match artifact {
        proto::ExportArtifactKind::Manifest => read_manifest_chunk(state, &record, offset, length)?,
        _ => read_media_chunk(state, &record, offset, length)?,
    };
    if permit.deliver(|| ()).is_none() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "camera privacy changed during export chunk read",
        ));
    }
    let bytes_read = bytes.len();
    let next_offset = offset.saturating_add(bytes_read as u64);
    let eof = next_offset >= total_bytes;
    Ok(ExportChunk {
        export_id: record.job.job_id,
        camera_id: record.job.source_id,
        artifact: artifact_label,
        file_name,
        sha256,
        total_bytes,
        offset,
        bytes_read,
        next_offset,
        eof,
        bytes,
    })
}

fn read_media_chunk(
    state: &ServerState,
    record: &ExportJobRecord,
    offset: u64,
    length: usize,
) -> Result<(&'static str, String, String, u64, Vec<u8>), ControlCommandError> {
    let file_name = record
        .job
        .file_name
        .as_deref()
        .filter(|name| safe_export_path_component(name))
        .ok_or_else(|| unavailable("ready export has an invalid file name"))?
        .to_owned();
    let sha256 = record
        .job
        .sha256
        .clone()
        .ok_or_else(|| unavailable("ready export has no checksum"))?;
    let (total_bytes, bytes) =
        if owned(state.catalog.as_ref(), &record.artifact_id).map_err(unavailable)? {
            let catalog = state
                .catalog
                .as_ref()
                .ok_or_else(|| unavailable("export catalog unavailable"))?;
            let (location, _lease) = catalog
                .leased_export(&record.artifact_id)
                .map_err(unavailable)?
                .ok_or_else(|| unavailable("export location unavailable"))?;
            let manager = state
                .storage_config
                .volume_runtime
                .as_ref()
                .ok_or_else(|| unavailable("export volume unavailable"))?;
            let mut file = manager.open_owned(&location).map_err(unavailable)?;
            seek_and_read_chunk(file.file_mut(), location.bytes, offset, length)?
        } else {
            let path = record
                .path
                .as_ref()
                .ok_or_else(|| unavailable("ready export has no file"))?;
            let mut file = File::open(path).map_err(unavailable)?;
            let total = file.metadata().map_err(unavailable)?.len();
            seek_and_read_chunk(&mut file, total, offset, length)?
        };
    Ok(("media", file_name, sha256, total_bytes, bytes))
}

fn read_manifest_chunk(
    state: &ServerState,
    record: &ExportJobRecord,
    offset: u64,
    length: usize,
) -> Result<(&'static str, String, String, u64, Vec<u8>), ControlCommandError> {
    let summary = record.job.timelapse.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "export job has no timelapse manifest",
        )
    })?;
    let file_name = summary
        .manifest_file_name
        .as_deref()
        .filter(|name| safe_export_path_component(name))
        .ok_or_else(|| unavailable("ready timelapse manifest name is invalid"))?
        .to_owned();
    let sha256 = summary
        .manifest_sha256
        .clone()
        .ok_or_else(|| unavailable("ready timelapse manifest has no checksum"))?;
    let manifest_id = super::timelapse::manifest_object_id(&record.artifact_id);
    let (total_bytes, bytes) =
        if owned(state.catalog.as_ref(), &manifest_id).map_err(unavailable)? {
            let catalog = state
                .catalog
                .as_ref()
                .ok_or_else(|| unavailable("export catalog unavailable"))?;
            let (location, _lease) = catalog
                .leased_export(&manifest_id)
                .map_err(unavailable)?
                .ok_or_else(|| unavailable("timelapse manifest location unavailable"))?;
            let manager = state
                .storage_config
                .volume_runtime
                .as_ref()
                .ok_or_else(|| unavailable("export volume unavailable"))?;
            let mut file = manager.open_owned(&location).map_err(unavailable)?;
            seek_and_read_chunk(file.file_mut(), location.bytes, offset, length)?
        } else {
            let path = export_attempt_directory(state, &record.job.job_id, &record.artifact_id)
                .join(&file_name);
            let mut file = File::open(&path).map_err(unavailable)?;
            let total = file.metadata().map_err(unavailable)?.len();
            seek_and_read_chunk(&mut file, total, offset, length)?
        };
    Ok(("manifest", file_name, sha256, total_bytes, bytes))
}

fn seek_and_read_chunk(
    file: &mut (impl std::io::Read + std::io::Seek),
    total_bytes: u64,
    offset: u64,
    length: usize,
) -> Result<(u64, Vec<u8>), ControlCommandError> {
    if offset > total_bytes {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "export chunk offset exceeds file length",
        ));
    }
    let remaining = total_bytes.saturating_sub(offset);
    let to_read = usize::try_from(remaining.min(length as u64)).unwrap_or(length);
    if to_read == 0 {
        return Ok((total_bytes, Vec::new()));
    }
    file.seek(SeekFrom::Start(offset)).map_err(unavailable)?;
    let mut buffer = vec![0u8; to_read];
    file.read_exact(&mut buffer).map_err(unavailable)?;
    Ok((total_bytes, buffer))
}
