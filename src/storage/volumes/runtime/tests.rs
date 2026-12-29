use super::*;
use crate::storage::{
    catalog::RecordingCatalog,
    volumes::{PlacementRule, PlacementStrategy, VolumeId},
};

pub fn fixture(limit: u64) -> anyhow::Result<(PathBuf, RecordingCatalog, Manager)> {
    let base = std::env::temp_dir();
    #[cfg(unix)]
    let base = std::fs::canonicalize(base)?;
    let path = base.join(format!("keeppeek-volume-runtime-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path)?;
    let root = path.join("primary");
    create_root(&root)?;
    let catalog = RecordingCatalog::open(&path.join("catalog.db"))?;
    let configuration = VolumeConfiguration {
        volumes: vec![volume("primary", root, limit)],
        placement: vec![
            rule(VolumeRole::Active, &["primary"], false),
            rule(VolumeRole::Export, &["primary"], false),
        ],
    };
    let manager = Manager::new(configuration, catalog.handle())?;
    Ok((path, catalog, manager))
}

pub fn create_root(path: &Path) -> anyhow::Result<()> {
    std::fs::create_dir(path)?;
    protect_created_root(path).inspect_err(|_| {
        // Exclusive creation succeeded. Remove only an empty fixture directory on failure.
        let _ = std::fs::remove_dir(path);
    })
}

pub fn protect_created_root(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(windows)]
    windows_acl::protect_directory(path, false)?;
    Ok(())
}

#[cfg(windows)]
pub fn protect_created_root_recursive(path: &Path) -> anyhow::Result<()> {
    windows_acl::protect_directory(path, true)
}

#[cfg(windows)]
mod windows_acl {
    use std::collections::VecDeque;
    use std::os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use std::path::Path;
    use windows::{
        Win32::{
            Foundation::{HANDLE, HLOCAL, LocalFree},
            Security::{
                self,
                Authorization::{
                    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                    GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SetSecurityInfo,
                },
            },
            Storage::FileSystem::{
                FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, READ_CONTROL, WRITE_DAC,
                WRITE_OWNER,
            },
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        },
        core::{PCWSTR, PWSTR},
    };

    struct LocalAllocGuard(*mut std::ffi::c_void);
    impl Drop for LocalAllocGuard {
        fn drop(&mut self) {
            // SAFETY: Guard holds a pointer allocated by Win32 LocalAlloc-backed APIs.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }

    fn current_user_sid() -> anyhow::Result<(Vec<usize>, String)> {
        let mut raw_token = HANDLE::default();
        // SAFETY: Queries the current process token with read-only TOKEN_QUERY access.
        unsafe { OpenProcessToken(GetCurrentProcess(), Security::TOKEN_QUERY, &mut raw_token) }?;
        // SAFETY: Takes exclusive ownership of the newly opened token handle.
        let token = unsafe { OwnedHandle::from_raw_handle(raw_token.0) };
        let mut buf = vec![0_usize; 128];
        let mut written = 0_u32;
        // SAFETY: Buffer is aligned and sized in bytes for TokenUser output.
        unsafe {
            Security::GetTokenInformation(
                HANDLE(token.as_raw_handle()),
                Security::TokenUser,
                Some(buf.as_mut_ptr().cast()),
                u32::try_from(buf.len() * std::mem::size_of::<usize>())?,
                &mut written,
            )
        }?;
        anyhow::ensure!(usize::try_from(written)? >= std::mem::size_of::<Security::TOKEN_USER>());
        // SAFETY: GetTokenInformation succeeded and populated TOKEN_USER at the buffer start.
        let psid = unsafe { (*buf.as_ptr().cast::<Security::TOKEN_USER>()).User.Sid };
        let mut sid_pwstr = PWSTR::null();
        // SAFETY: Converts a valid PSID from `buf` into a LocalAlloc-allocated string.
        unsafe { ConvertSidToStringSidW(psid, &mut sid_pwstr) }?;
        let _guard = LocalAllocGuard(sid_pwstr.0.cast());
        // SAFETY: `sid_pwstr` points to a null-terminated UTF-16 string until `_guard` drops.
        let sid_text = unsafe { sid_pwstr.to_string() }?;
        Ok((buf, sid_text))
    }

    fn apply_security(
        path: &Path,
        user_psid: Security::PSID,
        dacl: Option<*const Security::ACL>,
    ) -> anyhow::Result<()> {
        let base_access = READ_CONTROL.0 | if dacl.is_some() { WRITE_DAC.0 } else { 0 };
        let reader = std::fs::OpenOptions::new()
            .access_mode(base_access)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)?;
        let mut current_owner = Security::PSID::default();
        let mut owner_sd = Security::PSECURITY_DESCRIPTOR::default();
        // SAFETY: Queries the current owner SID of an open filesystem handle.
        unsafe {
            GetSecurityInfo(
                HANDLE(reader.as_raw_handle()),
                SE_FILE_OBJECT,
                Security::OWNER_SECURITY_INFORMATION,
                Some(&mut current_owner),
                None,
                None,
                None,
                Some(&mut owner_sd),
            )
        }
        .ok()?;
        let _sd_guard = LocalAllocGuard(owner_sd.0);
        // SAFETY: Both `current_owner` (backed by `_sd_guard`) and `user_psid` are valid SIDs.
        let needs_owner = current_owner.0.is_null()
            || unsafe { Security::EqualSid(current_owner, user_psid) }.is_err();
        if !needs_owner && dacl.is_none() {
            return Ok(());
        }
        let target = if needs_owner {
            drop(reader);
            std::fs::OpenOptions::new()
                .access_mode(base_access | WRITE_OWNER.0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(path)?
        } else {
            reader
        };
        let mut info = Security::OBJECT_SECURITY_INFORMATION(0);
        if dacl.is_some() {
            info |=
                Security::DACL_SECURITY_INFORMATION | Security::PROTECTED_DACL_SECURITY_INFORMATION;
        }
        if needs_owner {
            info |= Security::OWNER_SECURITY_INFORMATION;
        }
        // SAFETY: `target`, `user_psid`, and `dacl` stay valid for the SetSecurityInfo call.
        unsafe {
            SetSecurityInfo(
                HANDLE(target.as_raw_handle()),
                SE_FILE_OBJECT,
                info,
                needs_owner.then_some(user_psid),
                None,
                dacl,
                None,
            )
        }
        .ok()?;
        Ok(())
    }

    pub(super) fn protect_directory(path: &Path, recurse: bool) -> anyhow::Result<()> {
        let (user_buf, sid_text) = current_user_sid()?;
        // SAFETY: `user_buf` holds a valid TOKEN_USER for the lifetime of this function.
        let user_psid = unsafe { (*user_buf.as_ptr().cast::<Security::TOKEN_USER>()).User.Sid };
        let sddl: Vec<u16> = format!("D:P(A;OICI;FA;;;{sid_text})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut descriptor = Security::PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is a null-terminated UTF-16 SDDL string.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }?;
        let _desc_guard = LocalAllocGuard(descriptor.0);
        let mut present = windows::core::BOOL::default();
        let mut dacl: *mut Security::ACL = std::ptr::null_mut();
        let mut defaulted = windows::core::BOOL::default();
        // SAFETY: `descriptor` is valid until `_desc_guard` drops.
        unsafe {
            Security::GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        }?;
        anyhow::ensure!(
            present.as_bool() && !dacl.is_null(),
            "missing protected DACL"
        );
        apply_security(path, user_psid, Some(dacl.cast_const()))?;
        if recurse {
            let mut pending = VecDeque::from([path.to_path_buf()]);
            let mut entry_count = 0_usize;
            while let Some(parent) = pending.pop_front() {
                for entry in std::fs::read_dir(parent)? {
                    let entry = entry?;
                    entry_count += 1;
                    anyhow::ensure!(entry_count <= 128, "test storage exceeds ownership limit");
                    let metadata = std::fs::symlink_metadata(entry.path())?;
                    anyhow::ensure!(
                        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
                        "test storage must not contain reparse points"
                    );
                    let entry_path = entry.path();
                    apply_security(&entry_path, user_psid, None)?;
                    if metadata.is_dir() {
                        pending.push_back(entry_path);
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn volume(id: &str, root: PathBuf, limit: u64) -> Volume {
    Volume {
        id: VolumeId::parse(id).unwrap(),
        root,
        roles: vec![VolumeRole::Active, VolumeRole::Export],
        state: VolumeState::Enabled,
        priority: 0,
        capacity_bytes: Some(limit),
        minimum_free_bytes: 0,
        warning_free_bytes: 0,
        critical_free_bytes: 0,
        sources: vec![],
        groups: vec![],
    }
}

fn rule(role: VolumeRole, ids: &[&str], allow_fallback: bool) -> PlacementRule {
    PlacementRule {
        role,
        source: None,
        group: None,
        candidates: ids.iter().map(|id| VolumeId::parse(id).unwrap()).collect(),
        strategy: PlacementStrategy::Priority,
        allow_fallback,
    }
}

fn object() -> Object {
    Object {
        kind: Kind::Export,
        id: uuid::Uuid::new_v4().to_string(),
    }
}

#[test]
fn export_retirement_fences_a_worker_before_it_reserves() -> anyhow::Result<()> {
    let (path, catalog, manager) = fixture(GROWTH_BYTES)?;
    let object = object();
    catalog
        .handle()
        .volume_location(Request::RetireExport(object.id.clone()))?;
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object, 8)
            .is_err()
    );
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(path)?;
    Ok(())
}

#[test]
fn export_retirement_fences_an_open_writer_before_publication() -> anyhow::Result<()> {
    let (path, catalog, manager) = fixture(GROWTH_BYTES)?;
    let object = object();
    let mut writer = manager
        .reserve(VolumeRole::Export, "camera", &[], object.clone(), 8)?
        .unwrap()
        .open()?;
    writer.write_all(&[1; 8])?;
    let evidence = writer.evidence()?;
    catalog
        .handle()
        .volume_location(Request::RetireExport(object.id.clone()))?;
    assert!(writer.publish(evidence).is_err());
    assert_eq!(
        catalog.handle().volume_location(Request::Lookup(object))?,
        Reply::Location(None)
    );
    drop(writer);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(path)?;
    Ok(())
}

#[test]
fn draining_volume_finishes_existing_growth_but_rejects_new_reservations() -> anyhow::Result<()> {
    let (_, catalog, manager) = fixture(2 * GROWTH_BYTES)?;
    let mut writer = manager
        .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
        .expect("initial reservation")
        .open()?;
    writer.write_all(&[1; 8])?;
    let mut configuration = manager.inner.configuration.clone();
    configuration.volumes[0].state = VolumeState::Draining;
    let draining = Manager::new(configuration, catalog.handle())?;
    assert!(
        draining
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)
            .is_err()
    );
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)
            .is_err()
    );
    writer.write_all(&[2])?;
    let evidence = writer.evidence()?;
    assert_eq!(evidence.bytes, 9);
    writer.publish(evidence)?;
    catalog.shutdown();
    Ok(())
}

#[test]
fn operational_drain_preserves_admitted_writer_and_survives_manager_rebind() -> anyhow::Result<()> {
    let (path, catalog, manager) = fixture(2 * GROWTH_BYTES)?;
    let reservation = manager
        .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
        .unwrap();
    manager.set_draining("primary", true)?;
    let rebound = Manager::new(manager.configuration().clone(), catalog.handle())?;
    assert!(rebound.observations()?[0].draining);
    assert!(
        rebound
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)
            .is_err()
    );
    let mut writer = reservation.open()?;
    writer.write_all(b"123456789")?;
    let evidence = writer.evidence()?;
    assert_eq!(evidence.bytes, 9);
    writer.publish(evidence)?;
    rebound.set_draining("primary", false)?;
    assert!(!rebound.observations()?[0].draining);
    assert!(
        rebound
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
            .is_some()
    );
    drop(writer);
    drop(rebound);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(path)?;
    Ok(())
}

#[test]
fn offline_root_recovers_without_restarting_the_manager() -> anyhow::Result<()> {
    let (path, catalog, original) = fixture(GROWTH_BYTES)?;
    let mut configuration = original.inner.configuration.clone();
    configuration.volumes[0].root = path.join("late-volume");
    configuration.volumes[0].id = VolumeId::parse("late")?;
    configuration.placement = vec![rule(VolumeRole::Export, &["late"], false)];
    let manager = Manager::new(configuration, catalog.handle())?;
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)
            .is_err()
    );
    create_root(&path.join("late-volume"))?;
    manager.recover_roots()?;
    let reservation = manager.reserve(VolumeRole::Export, "camera", &[], object(), 8)?;
    let mut writer = reservation.expect("recovered root accepts writes").open()?;
    writer.write_all(&[1; 8])?;
    assert_eq!(writer.evidence()?.bytes, 8);
    catalog.shutdown();
    Ok(())
}

#[test]
fn offline_root_recovery_refuses_a_replacement_directory() -> anyhow::Result<()> {
    let (path, catalog, original) = fixture(GROWTH_BYTES)?;
    let configuration = original.inner.configuration.clone();
    drop(original);
    std::fs::rename(path.join("primary"), path.join("original"))?;
    let manager = Manager::new(configuration, catalog.handle())?;
    create_root(&path.join("primary"))?;
    manager.recover_roots()?;
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)
            .is_err()
    );
    assert!(path.join("original").is_dir());
    std::fs::remove_dir(path.join("primary"))?;
    std::fs::rename(path.join("original"), path.join("primary"))?;
    manager.recover_roots()?;
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
            .is_some()
    );
    catalog.shutdown();
    Ok(())
}

#[test]
fn root_recovery_does_not_activate_disabled_volumes() -> anyhow::Result<()> {
    let (_, catalog, original) = fixture(GROWTH_BYTES)?;
    let mut configuration = original.inner.configuration.clone();
    configuration.volumes[0].state = VolumeState::Disabled;
    let manager = Manager::new(configuration, catalog.handle())?;
    manager.recover_roots()?;
    assert!(manager.inner.root(0).is_err());
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)
            .is_err()
    );
    catalog.shutdown();
    Ok(())
}

#[test]
fn writer_checkpoints_growth_and_rejects_sparse_seeks_and_unknown_ownership() -> anyhow::Result<()>
{
    let (_, catalog, manager) = fixture(2 * GROWTH_BYTES)?;
    let reservation = manager
        .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
        .unwrap();
    let mut file = reservation.open()?;
    file.write_all(&[1; 8])?;
    assert!(file.seek(SeekFrom::Start(9)).is_err());
    assert_eq!(file.stream_position()?, 8);
    file.write_all(&[2])?;
    let Reply::Usage(usage) = catalog.handle().volume_location(Request::Usage)? else {
        panic!("missing usage");
    };
    assert_eq!(usage[0].allocated_bytes, GROWTH_BYTES);
    assert_eq!(usage[0].reserved_bytes, GROWTH_BYTES - 8);
    file.write_all(&vec![3; usize::try_from(GROWTH_BYTES - 9)?])?;
    catalog.shutdown();
    assert!(file.write_all(&[4]).is_err());
    file.rewind()?;
    assert!(file.write_all(&[5]).is_err());
    assert!(file.evidence().is_err());
    Ok(())
}

#[test]
fn reserved_writer_grows_and_refuses_overcap_before_writing() -> anyhow::Result<()> {
    let (_, catalog, manager) = fixture(32)?;
    let reservation = manager
        .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
        .unwrap();
    let path = reservation.path().to_path_buf();
    let mut file = reservation.open()?;
    file.write_all(&[1; 16])?;
    file.write_all(&[2; 16])?;
    assert!(file.write_all(&[3]).is_err());
    assert_eq!(std::fs::metadata(path)?.len(), 32);
    assert!(file.evidence().is_err());
    catalog.shutdown();
    Ok(())
}

#[test]
fn export_publication_requires_evidence_and_seals_writes() -> anyhow::Result<()> {
    let (_, catalog, manager) = fixture(128)?;
    let object = object();
    let reservation = manager
        .reserve(VolumeRole::Export, "camera", &[], object.clone(), 8)?
        .unwrap();
    let mut file = reservation.open()?;
    file.write_all(b"export")?;
    let publication = file.evidence()?;
    let mut forged = publication.clone();
    forged.digest = [0; 32];
    assert!(file.publish(forged).is_err());
    file.publish(publication.clone())?;
    file.publish(publication.clone())?;
    assert!(file.write_all(b"change").is_err());
    let Reply::Location(Some(location)) =
        catalog.handle().volume_location(Request::Lookup(object))?
    else {
        panic!("missing published export");
    };
    assert_eq!(location.bytes, 6);
    assert_eq!(location.digest, publication.digest);
    catalog.shutdown();
    Ok(())
}

#[test]
fn missing_rule_and_offline_destination_reject_admission_without_explicit_fallback()
-> anyhow::Result<()> {
    let (path, catalog, manager) = fixture(128)?;
    assert!(
        manager
            .reserve(
                VolumeRole::Thumbnail,
                "camera",
                &[],
                Object {
                    kind: Kind::Thumbnail,
                    id: uuid::Uuid::new_v4().to_string()
                },
                8
            )
            .is_err()
    );
    let mut configuration = manager.inner.configuration.clone();
    configuration
        .volumes
        .push(volume("missing", path.join("missing"), 128));
    configuration.placement = vec![rule(VolumeRole::Export, &["missing", "primary"], false)];
    let unavailable = Manager::new(configuration.clone(), catalog.handle())?;
    assert!(
        unavailable
            .reserve(VolumeRole::Export, "camera", &[], object(), 8)
            .is_err()
    );
    configuration.placement[0].allow_fallback = true;
    let fallback = Manager::new(configuration, catalog.handle())?;
    let reservation = fallback
        .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
        .unwrap();
    assert!(reservation.path().starts_with(path.join("primary")));
    catalog.shutdown();
    Ok(())
}

#[test]
fn file_never_switches_volume_and_dropped_failures_retain_ownership() -> anyhow::Result<()> {
    let (path, catalog, manager) = fixture(8)?;
    let secondary = path.join("secondary");
    create_root(&secondary)?;
    let mut configuration = manager.inner.configuration.clone();
    configuration
        .volumes
        .push(volume("secondary", secondary.clone(), 128));
    configuration.placement = vec![rule(VolumeRole::Export, &["primary", "secondary"], true)];
    let manager = Manager::new(configuration, catalog.handle())?;
    let reservation = manager
        .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
        .unwrap();
    assert!(reservation.path().starts_with(path.join("primary")));
    let mut file = reservation.open()?;
    assert!(file.write_all(&[1; 9]).is_err());
    assert!(file.write_all(&[2; 8]).is_err());
    assert!(file.evidence().is_err());
    assert_eq!(file.file.file_mut().metadata()?.len(), 0);
    drop(file);
    assert_eq!(std::fs::read_dir(secondary)?.count(), 0);
    let Reply::Usage(usage) = catalog.handle().volume_location(Request::Usage)? else {
        panic!("missing usage");
    };
    assert_eq!(
        usage
            .iter()
            .find(|item| item.volume == "primary")
            .unwrap()
            .reserved_bytes,
        8
    );
    assert_eq!(
        usage
            .iter()
            .find(|item| item.volume == "secondary")
            .unwrap()
            .reserved_bytes,
        0
    );
    catalog.shutdown();
    Ok(())
}

#[test]
fn rounded_growth_retries_exact_need_once_and_drop_keeps_reservation() -> anyhow::Result<()> {
    let (_, catalog, manager) = fixture(2 * GROWTH_BYTES)?;
    let other = manager
        .reserve(
            VolumeRole::Export,
            "camera",
            &[],
            object(),
            2 * GROWTH_BYTES - 20,
        )?
        .unwrap();
    let reservation = manager
        .reserve(VolumeRole::Export, "camera", &[], object(), 10)?
        .unwrap();
    let mut file = reservation.open()?;
    file.write_all(&[7; 15])?;
    assert_eq!(file.evidence()?.bytes, 15);
    drop(file);
    drop(other);
    let Reply::Usage(usage) = catalog.handle().volume_location(Request::Usage)? else {
        panic!("missing usage");
    };
    assert_eq!(usage[0].reserved_bytes, 2 * GROWTH_BYTES - 5);
    catalog.shutdown();
    Ok(())
}

#[test]
fn conflicting_leaf_does_not_overwrite_or_release_committed_reservation() -> anyhow::Result<()> {
    let (_, catalog, manager) = fixture(128)?;
    let reservation = manager
        .reserve(VolumeRole::Export, "camera", &[], object(), 8)?
        .unwrap();
    let path = reservation.path().to_path_buf();
    std::fs::write(&path, b"existing")?;
    assert!(reservation.open().is_err());
    assert_eq!(std::fs::read(path)?, b"existing");
    let Reply::Usage(usage) = catalog.handle().volume_location(Request::Usage)? else {
        panic!("missing usage");
    };
    assert_eq!(usage[0].reserved_bytes, 8);
    catalog.shutdown();
    Ok(())
}

#[test]
fn failed_materialize_during_open_cleans_up_fresh_zero_byte_leaf() -> anyhow::Result<()> {
    let (root, catalog, manager) = fixture(128)?;
    let object = Object {
        kind: Kind::Recording,
        id: uuid::Uuid::new_v4().to_string(),
    };
    let reservation = manager
        .reserve(VolumeRole::Active, "camera", &[], object, 8)?
        .unwrap();
    let path = reservation.path().to_path_buf();
    assert!(!path.exists());
    catalog.shutdown();
    assert!(reservation.open().is_err());
    assert!(
        !path.exists(),
        "failed open checkpoint must remove the freshly created zero-byte file"
    );
    drop(manager);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn chunked_writes_checkpoint_growth_enforce_capacity_and_publish() -> anyhow::Result<()> {
    let (root, catalog, manager) = fixture(GROWTH_BYTES)?;
    let obj = object();
    let reservation = manager
        .reserve(VolumeRole::Export, "camera", &[], obj.clone(), 65_536)?
        .unwrap();
    let mut file = reservation.open()?;
    let chunk = [0x5a_u8; 8_192];
    let chunk_count = 40;
    let total_bytes = chunk.len() * chunk_count;
    assert!(total_bytes > 256 * 1024);
    for _ in 0..chunk_count {
        file.write_all(&chunk)?;
    }

    let Reply::Usage(usage) = catalog.handle().volume_location(Request::Usage)? else {
        panic!("missing usage");
    };
    assert_eq!(usage[0].allocated_bytes, GROWTH_BYTES);
    assert_eq!(usage[0].reserved_bytes, GROWTH_BYTES - 65_536);
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object(), 1)
            .is_err()
    );

    let publication = file.evidence()?;
    assert_eq!(publication.bytes, total_bytes as u64);
    file.publish(publication.clone())?;
    let Reply::Location(Some(location)) = catalog.handle().volume_location(Request::Lookup(obj))?
    else {
        panic!("missing published export");
    };
    assert_eq!(location.bytes, total_bytes as u64);
    assert_eq!(location.digest, publication.digest);

    drop(file);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root)?;
    Ok(())
}
