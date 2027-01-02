use super::wire;
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicU64, Ordering},
    },
};

/// Owns configuration export and apply state beside `config.toml`.
pub struct BackupManager {
    config_path: PathBuf,
    root: PathBuf,
    config_update: Arc<Mutex<()>>,
    operation: Mutex<()>,
    operation_successes: AtomicU64,
    operation_failures: AtomicU64,
}

/// Inspected upload eligible for staging inside its authorization callback.
pub struct ConfigurationApply<'a> {
    pub(crate) archive_sha256: String,
    pub(crate) candidate: super::NativeConfigurationCandidate,
    manager: &'a BackupManager,
    archive_path: &'a Path,
    plan: wire::RestorePlan,
    now_unix_ms: u64,
}

impl ConfigurationApply<'_> {
    pub(crate) fn config_path(&self) -> &Path {
        &self.manager.config_path
    }

    /// Stages the upload after the caller admits its live Administrator session.
    ///
    /// The configuration-update lock remains held through this call. Do not acquire it again.
    pub(crate) fn stage(
        self,
        admitted: Option<&crate::config::Config>,
    ) -> anyhow::Result<wire::RestoreRecord> {
        super::restore::prepare_configuration_apply(&self.manager.config_path)?;
        let options = super::StageRestoreOptions {
            bundle_path: self.archive_path,
            target_config_path: &self.manager.config_path,
            plan: &self.plan,
            now_unix_ms: self.now_unix_ms,
        };
        match admitted {
            Some(configuration) => {
                super::stage_restore_with_configuration(options, &configuration.source)
            }
            None => super::stage_restore(options),
        }
    }
}

impl BackupManager {
    pub(crate) fn export_configuration(
        &self,
        now_unix_ms: u64,
    ) -> anyhow::Result<(String, Vec<u8>)> {
        if now_unix_ms == 0 {
            anyhow::bail!("configuration export time must be nonzero");
        }
        let _operation = self.try_operation()?;
        let _config_update = self
            .config_update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (archive, _) = super::create_bundle(
            Cursor::new(Vec::new()),
            super::CreateBundleOptions {
                config_path: &self.config_path,
                sections: &[],
                created_at_unix_ms: now_unix_ms,
            },
        )?;
        let bytes = archive.into_inner();
        if u64::try_from(bytes.len())? > super::DEFAULT_INSPECTION_LIMITS.maximum_archive_bytes {
            return Err(super::ServiceError::capacity(
                "configuration export exceeds the archive limit",
            )
            .into());
        }
        Ok((format!("keeppeek-config-{now_unix_ms}.zip"), bytes))
    }

    #[cfg(test)]
    pub(crate) fn apply_configuration(
        &self,
        reader: impl Read,
        content_length: u64,
        now_unix_ms: u64,
    ) -> anyhow::Result<wire::RestoreRecord> {
        self.apply_configuration_authorized(reader, content_length, now_unix_ms, |context| {
            context.stage(None)
        })
    }

    /// Inspects an upload and authorizes staging under the configuration-update lock.
    ///
    /// The callback must keep live-session admission around its consuming `stage` call.
    pub(crate) fn apply_configuration_authorized(
        &self,
        reader: impl Read,
        content_length: u64,
        now_unix_ms: u64,
        authorize: impl FnOnce(ConfigurationApply<'_>) -> anyhow::Result<wire::RestoreRecord>,
    ) -> anyhow::Result<wire::RestoreRecord> {
        if now_unix_ms == 0 || content_length == 0 {
            return Err(super::ServiceError::invalid(
                "Content-Length",
                "configuration archive length is outside the supported range",
            )
            .into());
        }
        if content_length > super::DEFAULT_INSPECTION_LIMITS.maximum_archive_bytes {
            return Err(super::ServiceError::capacity(
                "configuration archive exceeds the upload limit",
            )
            .into());
        }
        let _operation = self.try_operation()?;
        let archive_id = uuid::Uuid::new_v4().to_string();
        let temporary = self.root.join(".configuration-apply.tmp");
        remove_if_exists(&temporary)?;
        let result = (|| {
            let mut file = create_private_file(&temporary)?;
            let archive_sha256 =
                stream_upload(reader, &mut file, content_length).map_err(|error| {
                    if error.is::<std::io::Error>() {
                        error
                    } else {
                        super::ServiceError::invalid(
                            "Content-Length",
                            "configuration archive does not match Content-Length",
                        )
                        .into()
                    }
                })?;
            file.sync_all()?;
            drop(file);
            self.authorize_configuration_archive(
                &temporary,
                archive_id,
                archive_sha256,
                now_unix_ms,
                authorize,
            )
        })();
        if let Err(error) = remove_if_exists(&temporary) {
            tracing::warn!(error_kind = ?error.kind(), "configuration upload cleanup failed");
        }
        result
    }

    fn authorize_configuration_archive(
        &self,
        archive_path: &Path,
        archive_id: String,
        archive_sha256: String,
        now_unix_ms: u64,
        authorize: impl FnOnce(ConfigurationApply<'_>) -> anyhow::Result<wire::RestoreRecord>,
    ) -> anyhow::Result<wire::RestoreRecord> {
        let _config_update = self
            .config_update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let plan = self.plan_configuration_archive(archive_path, archive_id, now_unix_ms)?;
        anyhow::ensure!(
            plan.archive_sha256 == archive_sha256,
            "configuration upload changed during inspection"
        );
        let candidate = super::inspect_configuration_candidate(archive_path, &self.config_path)?;
        // ponytail: this synchronous callback keeps authorization and staging in one transaction.
        authorize(ConfigurationApply {
            archive_sha256,
            candidate,
            manager: self,
            archive_path,
            plan,
            now_unix_ms,
        })
    }

    fn plan_configuration_archive(
        &self,
        archive_path: &Path,
        archive_id: String,
        now_unix_ms: u64,
    ) -> anyhow::Result<wire::RestorePlan> {
        let secrets = crate::config::load_secrets(&self.config_path).unwrap_or_default();
        let archive_secrets = extract_archive_secret_values(archive_path);
        let redactor = crate::mcp::redaction::SecretRedactor::new(&secrets, archive_secrets, None);
        let manifest =
            super::inspect_bundle(std::fs::File::open(archive_path)?).map_err(|err| {
                let reason = redactor.redact_str(&err.to_string());
                tracing::warn!(
                    target: "keeppeek::config::apply",
                    path = "archive",
                    code = "archive_validation_failed",
                    reason = %reason,
                    "configuration archive failed validation"
                );
                super::ServiceError::invalid_with_details(
                    "configuration archive failed validation",
                    vec![serde_json::json!({
                        "path": "archive",
                        "code": "archive_validation_failed",
                        "message": reason,
                    })],
                )
            })?;
        if manifest.format_version() != super::FORMAT_VERSION {
            return Err(super::ServiceError::invalid_with_details(
                "configuration apply requires a current two-file archive",
                vec![serde_json::json!({
                    "path": "archive.format_version",
                    "code": "unsupported_format_version",
                    "message": format!("expected format version {}, got {}", super::FORMAT_VERSION, manifest.format_version()),
                })],
            )
            .into());
        }
        let source_directory = manifest
            .to_wire()
            .source_paths
            .into_iter()
            .find(|path| path.kind == wire::BackupPathKind::ConfigDirectory)
            .ok_or_else(|| anyhow::anyhow!("configuration archive source path is missing"))?;
        let target_directory = self.config_path.parent().unwrap_or_else(|| Path::new("."));
        let request = wire::CreateRestorePlanRequest {
            client_request_id: archive_id.clone(),
            backup_id: archive_id,
            sections: Vec::new(),
            path_mappings: vec![wire::RestorePathMapping {
                kind: source_directory.kind,
                source_path: source_directory.path,
                target_path: target_directory
                    .canonicalize()?
                    .to_string_lossy()
                    .into_owned(),
            }],
            expected_target_revision: super::target_revision(&self.config_path)?,
        };
        let plan = super::plan_restore(super::RestorePlanOptions {
            bundle_path: archive_path,
            target_config_path: &self.config_path,
            request: &request,
            now_unix_ms,
        })?;
        if !plan.can_activate {
            let details: Vec<serde_json::Value> = plan
                .issues
                .iter()
                .filter(|issue| issue.severity == wire::RestoreIssueSeverity::Blocking)
                .take(16)
                .map(|issue| {
                    let message = redactor.redact_str(&issue.message);
                    let path = if issue.field.is_empty() {
                        "archive".to_owned()
                    } else {
                        redactor.redact_str(&issue.field)
                    };
                    tracing::warn!(
                        target: "keeppeek::config::apply",
                        path = %path,
                        code = %issue.code,
                        reason = %message,
                        "configuration archive blocked by restore validation"
                    );
                    serde_json::json!({
                        "path": path,
                        "code": issue.code,
                        "message": message,
                    })
                })
                .collect();
            return Err(super::ServiceError::invalid_with_details(
                "configuration archive cannot be applied to this recorder",
                details,
            )
            .into());
        }
        Ok(plan)
    }

    /// Opens the managed backup directory beside `config.toml`.
    ///
    /// # Errors
    /// Returns an error when creating or securing the directory fails.
    #[cfg(test)]
    pub fn open(config_path: PathBuf) -> anyhow::Result<Self> {
        Self::open_with_config_update(config_path, Arc::new(Mutex::new(())))
    }

    pub fn open_with_config_update(
        config_path: PathBuf,
        config_update: Arc<Mutex<()>>,
    ) -> anyhow::Result<Self> {
        let root = config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(".backups");
        std::fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            config_path,
            root,
            config_update,
            operation: Mutex::new(()),
            operation_successes: AtomicU64::new(0),
            operation_failures: AtomicU64::new(0),
        })
    }

    pub(crate) fn record_http_result(&self, success: bool) {
        let counter = if success {
            &self.operation_successes
        } else {
            &self.operation_failures
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn metric_snapshot(
        &self,
        now_unix_ms: u64,
    ) -> anyhow::Result<crate::metrics::BackupMetricsSnapshot> {
        Ok(crate::metrics::BackupMetricsSnapshot {
            operation_successes: self.operation_successes.load(Ordering::Relaxed),
            operation_failures: self.operation_failures.load(Ordering::Relaxed),
            retained_backups: 0,
            retained_archive_bytes: 0,
            active_restore: u64::from(
                super::active_restore(&self.config_path, now_unix_ms)?.is_some(),
            ),
        })
    }

    fn try_operation(&self) -> anyhow::Result<MutexGuard<'_, ()>> {
        match self.operation.try_lock() {
            Ok(operation) => Ok(operation),
            Err(TryLockError::WouldBlock) => {
                Err(super::ServiceError::busy("another backup operation is active").into())
            }
            Err(TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
        }
    }
}

fn stream_upload(
    reader: impl Read,
    destination: &mut std::fs::File,
    content_length: u64,
) -> anyhow::Result<String> {
    let mut reader = reader.take(content_length.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(u64::try_from(read)?)
            .ok_or_else(|| anyhow::anyhow!("uploaded backup size overflow"))?;
        if total > content_length {
            anyhow::bail!("uploaded backup exceeds Content-Length");
        }
        hasher.update(&buffer[..read]);
        destination.write_all(&buffer[..read])?;
    }
    if total != content_length {
        anyhow::bail!("uploaded backup is shorter than Content-Length");
    }
    Ok(super::encode_lower_hex(hasher.finalize()))
}

fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    super::create_private_file(path)
}

fn remove_if_exists(path: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn extract_archive_secret_values(archive_path: &Path) -> Vec<String> {
    let Ok(file) = std::fs::File::open(archive_path) else {
        return Vec::new();
    };
    let Ok(mut zip) = zip::ZipArchive::new(file) else {
        return Vec::new();
    };
    let Ok(entry) = zip.by_name(super::create::SECRETS_MEMBER_PATH) else {
        return Vec::new();
    };
    let mut raw = String::new();
    if entry.take(256 * 1024).read_to_string(&mut raw).is_err() {
        return Vec::new();
    }
    toml::from_str::<std::collections::BTreeMap<String, String>>(&raw)
        .map(|map| map.into_values().filter(|v| !v.is_empty()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorized_configuration_apply_denial_preserves_files_and_completed_journal() {
        for completed in [false, true] {
            let directory = test_directory();
            let config_path = directory.join("config.toml");
            std::fs::write(&config_path, "host = 'localhost'\n").unwrap();
            std::fs::write(crate::config::secrets_path(&config_path), "").unwrap();
            let manager = BackupManager::open(config_path.clone()).unwrap();
            let (_, bytes) = manager.export_configuration(1_788_000_000_000).unwrap();
            let length = u64::try_from(bytes.len()).unwrap();
            if completed {
                manager
                    .apply_configuration(Cursor::new(&bytes), length, 1_788_000_000_001)
                    .unwrap();
                super::super::recover_pending_restore(&config_path, 1_788_000_000_002).unwrap();
                super::super::mark_restore_healthy(&config_path, 1_788_000_000_003).unwrap();
            }
            let original = configuration_files(&directory);
            let mut authorized = false;
            let error = manager
                .apply_configuration_authorized(
                    Cursor::new(&bytes),
                    length,
                    1_788_000_000_004,
                    |context| {
                        authorized = true;
                        assert_eq!(
                            context.archive_sha256,
                            super::super::encode_lower_hex(Sha256::digest(&bytes))
                        );
                        assert_eq!(context.candidate.configuration.host, "localhost");
                        assert!(matches!(
                            manager.config_update.try_lock(),
                            Err(TryLockError::WouldBlock)
                        ));
                        anyhow::bail!("test authorization denied")
                    },
                )
                .unwrap_err();
            assert!(authorized);
            assert_eq!(error.to_string(), "test authorization denied");
            assert_eq!(configuration_files(&directory), original);
            assert!(!manager.root.join(".configuration-apply.tmp").exists());
            assert!(manager.config_update.try_lock().is_ok());
            std::fs::remove_dir_all(directory).unwrap();
        }
    }

    fn configuration_files(directory: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        for parent in [directory.to_owned(), directory.join(".backups")] {
            for entry in std::fs::read_dir(parent).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    files.push((path.clone(), std::fs::read(path).unwrap()));
                }
            }
        }
        files.sort_by(|left, right| left.0.cmp(&right.0));
        files
    }

    #[test]
    fn authorized_configuration_apply_stages_candidate_with_exact_upload_hash() {
        let directory = test_directory();
        let config_path = directory.join("config.toml");
        std::fs::write(&config_path, "host = 'localhost'\n").unwrap();
        std::fs::write(crate::config::secrets_path(&config_path), "").unwrap();
        let manager = BackupManager::open(config_path.clone()).unwrap();
        let (_, bytes) = manager.export_configuration(1_788_000_000_000).unwrap();
        let digest = super::super::encode_lower_hex(Sha256::digest(&bytes));
        let staged = manager
            .apply_configuration_authorized(
                Cursor::new(&bytes),
                u64::try_from(bytes.len()).unwrap(),
                1_788_000_000_001,
                |context| {
                    assert_eq!(context.archive_sha256, digest);
                    let admitted = context.candidate.configuration.clone();
                    let result = context.stage(Some(&admitted))?;
                    assert!(matches!(
                        manager.config_update.try_lock(),
                        Err(TryLockError::WouldBlock)
                    ));
                    Ok(result)
                },
            )
            .unwrap();
        let journal: serde_json::Value = serde_json::from_slice(
            &std::fs::read(manager.root.join("restore-journal.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(journal["archive_sha256"].as_str(), Some(digest.as_str()));
        assert_eq!(staged.state, wire::RestoreState::AwaitingRestart);
        assert!(!manager.root.join(".configuration-apply.tmp").exists());
        super::super::recover_pending_restore(&config_path, 1_788_000_000_002).unwrap();
        assert_eq!(
            crate::config::load_config(&config_path).unwrap().host,
            "localhost"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn authorized_configuration_apply_rejects_bad_upload_before_authorization() {
        let directory = test_directory();
        let config_path = directory.join("config.toml");
        std::fs::write(&config_path, "host = 'localhost'\n").unwrap();
        std::fs::write(crate::config::secrets_path(&config_path), "").unwrap();
        let manager = BackupManager::open(config_path).unwrap();
        let original = configuration_files(&directory);
        for length in [2, 3, 4] {
            let mut called = false;
            assert!(
                manager
                    .apply_configuration_authorized(
                        Cursor::new(b"bad"),
                        length,
                        1_788_000_000_001,
                        |_| {
                            called = true;
                            anyhow::bail!("authorization must not run")
                        },
                    )
                    .is_err()
            );
            assert!(!called);
            assert_eq!(configuration_files(&directory), original);
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn configuration_apply_preserves_secret_backed_target_storage_paths() {
        let directory = test_directory();
        let source = directory.join("source");
        let target = directory.join("target");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let config = "[storage]\nlong_term_path = \"{secret:RESTORE_TEST_STORAGE_DIRECTORY}\"\n";
        let source_secrets = format!(
            "RESTORE_TEST_STORAGE_DIRECTORY = {:?}\n",
            source.join("recordings")
        );
        let target_recordings = target.join("recordings");
        std::fs::write(source.join("config.toml"), config).unwrap();
        std::fs::write(source.join("secrets.toml"), &source_secrets).unwrap();
        std::fs::write(target.join("config.toml"), config).unwrap();
        std::fs::write(
            target.join("secrets.toml"),
            format!("RESTORE_TEST_STORAGE_DIRECTORY = {target_recordings:?}\n"),
        )
        .unwrap();
        let source_manager = BackupManager::open(source.join("config.toml")).unwrap();
        let target_config = target.join("config.toml");
        let target_manager = BackupManager::open(target_config.clone()).unwrap();
        let (_, archive) = source_manager
            .export_configuration(1_788_000_000_000)
            .unwrap();
        let length = u64::try_from(archive.len()).unwrap();

        target_manager
            .apply_configuration(Cursor::new(archive), length, 1_788_000_000_001)
            .unwrap();
        super::super::recover_pending_restore(&target_config, 1_788_000_000_002).unwrap();

        let applied = crate::config::load_config(&target_config).unwrap();
        let storage = crate::storage::StorageConfig::from_toml(&applied.storage);
        assert_eq!(storage.long_term_path, target_recordings);
        assert_eq!(
            storage.recording_catalog_path,
            target_recordings.join("recordings.db")
        );
        assert_eq!(
            std::fs::read_to_string(target.join("secrets.toml")).unwrap(),
            source_secrets
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn configuration_apply_preserves_pending_and_supersedes_completed_restores() {
        let directory = test_directory();
        let config_path = directory.join("config.toml");
        std::fs::write(&config_path, "host = \"localhost\"\n").unwrap();
        std::fs::write(crate::config::secrets_path(&config_path), "").unwrap();
        let manager = BackupManager::open(config_path.clone()).unwrap();
        let temporary = directory.join(".backups/.configuration-apply.tmp");
        std::fs::write(&temporary, b"interrupted upload").unwrap();
        let (_, bytes) = manager.export_configuration(1_788_000_000_000).unwrap();
        let length = u64::try_from(bytes.len()).unwrap();
        let staged = manager
            .apply_configuration(Cursor::new(&bytes), length, 1_788_000_000_001)
            .unwrap();
        assert!(
            !temporary.exists(),
            "the interrupted upload must be removed"
        );
        let journal_path = directory.join(".backups/restore-journal.json");
        let journal = std::fs::read(&journal_path).unwrap();

        let rejected = manager
            .apply_configuration(Cursor::new(&bytes), length, 1_788_000_000_002)
            .unwrap_err();

        assert_eq!(
            rejected
                .downcast_ref::<super::super::ServiceError>()
                .map(|error| error.response().0),
            Some(409)
        );
        assert_eq!(std::fs::read(&journal_path).unwrap(), journal);
        super::super::recover_pending_restore(&config_path, 1_788_000_000_003).unwrap();
        super::super::mark_restore_healthy(&config_path, 1_788_000_000_004).unwrap();

        let next = manager
            .apply_configuration(Cursor::new(&bytes), length, 1_788_000_000_005)
            .unwrap();

        assert_ne!(next.restore_id, staged.restore_id);
        assert_eq!(next.state, wire::RestoreState::AwaitingRestart);
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn test_directory() -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("keeppeek-backup-manager-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        path
    }
}
