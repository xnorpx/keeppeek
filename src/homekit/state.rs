//! Durable Turso SQLite store for HomeKit accessory identity, ports, and pairings.
//!
//! Stores per-camera accessory identity, Ed25519 signing seeds, setup codes, allocated
//! TCP ports, configuration numbers, lockout counters, and paired controller records in
//! a dedicated `0600` database (`homekit.db`) under `storage_config.long_term_path`.
//! Fails closed on symlinked paths, unsupported schema versions, or corrupt files.

use crate::homekit::config::{MAX_HOMEKIT_PORT_SPAN, MIN_HOMEKIT_PORT};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    fs::OpenOptions,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

/// Database filename stored under `storage_config.long_term_path`.
pub const HOMEKIT_STATE_DB_FILENAME: &str = "homekit.db";
/// Current SQLite `PRAGMA user_version` for the HomeKit state schema.
pub const HOMEKIT_STATE_SCHEMA_VERSION: i64 = 1;
/// Maximum number of paired HomeKit controllers per camera accessory.
pub const MAX_CONTROLLERS_PER_ACCESSORY: usize = 16;
/// Maximum number of accessories persisted in one HomeKit state database.
pub const MAX_ACCESSORIES: usize = 256;
/// Maximum permitted database file size in bytes.
const MAX_HOMEKIT_DB_BYTES: u64 = 16 * 1_024 * 1_024;
/// Maximum HAP configuration number (`c#`) before rolling over to `1`.
const MAX_HAP_CONFIG_NUMBER: u32 = 65_535;
/// Maximum byte length for a persisted controller identifier.
const MAX_CONTROLLER_ID_BYTES: usize = 256;
/// Maximum byte length for a persisted accessory database fingerprint.
const MAX_DB_FINGERPRINT_BYTES: usize = 256;
/// Minimum valid SQLite database header size in bytes.
const SQLITE_HEADER_BYTES: usize = 100;
/// Standard 16-byte SQLite 3 database header prefix.
const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";
/// Maximum random sampling attempts when generating setup credentials.
const MAX_GENERATION_ATTEMPTS: usize = 1_024;
/// HAP R2 §4.2.1.2 banned setup PIN codes.
const BANNED_SETUP_CODES: [&str; 12] = [
    "000-00-000",
    "111-11-111",
    "222-22-222",
    "333-33-333",
    "444-44-444",
    "555-55-555",
    "666-66-666",
    "777-77-777",
    "888-88-888",
    "999-99-999",
    "123-45-678",
    "876-54-321",
];
/// Alphanumeric alphabet for 4-character HAP setup IDs.
const SETUP_ID_ALPHABET: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";

const _: () = {
    assert!(HOMEKIT_STATE_SCHEMA_VERSION == 1);
    assert!(MAX_CONTROLLERS_PER_ACCESSORY > 0);
    assert!(MAX_ACCESSORIES > 0);
    assert!(MAX_HAP_CONFIG_NUMBER == 65_535);
    assert!(SQLITE_HEADER_BYTES >= SQLITE_HEADER_MAGIC.len());
};

/// Errors returned by durable HomeKit identity and pairing state operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeKitStateError {
    /// Input arguments failed boundary or format validation.
    InvalidInput(String),
    /// Requested accessory profile identity was not found.
    NotFound(String),
    /// Port allocation collided or would move an already-paired accessory.
    PortConflict(String),
    /// Existing controller pairing has a different Ed25519 public key.
    AuthenticationFailed,
    /// Accessory already holds [`MAX_CONTROLLERS_PER_ACCESSORY`] pairings.
    MaxPairingsReached,
    /// Database file or parent path is a symlink or invalid file type.
    UnsafePath(String),
    /// Database file uses an unsupported `PRAGMA user_version`.
    UnsupportedSchemaVersion(i64),
    /// Database file is truncated, corrupt, or violates persisted invariants.
    CorruptDatabase(String),
    /// Storage I/O or Turso SQLite execution error.
    Storage(String),
}

impl fmt::Display for HomeKitStateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message)
            | Self::NotFound(message)
            | Self::PortConflict(message)
            | Self::UnsafePath(message)
            | Self::CorruptDatabase(message)
            | Self::Storage(message) => formatter.write_str(message),
            Self::AuthenticationFailed => {
                formatter.write_str("controller public key does not match existing pairing")
            }
            Self::MaxPairingsReached => write!(
                formatter,
                "accessory reached the maximum of {MAX_CONTROLLERS_PER_ACCESSORY} controller pairings"
            ),
            Self::UnsupportedSchemaVersion(version) => write!(
                formatter,
                "unsupported HomeKit state database schema version {version}"
            ),
        }
    }
}

impl std::error::Error for HomeKitStateError {}

/// Durable identity, setup credentials, and runtime counters for one camera accessory.
#[derive(Clone)]
pub struct AccessoryState {
    pub profile_identity: String,
    pub accessory_id: String,
    pub signing_seed: Zeroizing<[u8; 32]>,
    pub setup_code: Zeroizing<String>,
    pub setup_id: String,
    pub allocated_port: u16,
    pub config_number: u32,
    pub db_fingerprint: String,
    pub failed_pair_attempts: u32,
}

impl fmt::Debug for AccessoryState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AccessoryState")
            .field("profile_identity", &self.profile_identity)
            .field("accessory_id", &self.accessory_id)
            .field("signing_seed", &"<redacted>")
            .field("setup_code", &"<redacted>")
            .field("setup_id", &self.setup_id)
            .field("allocated_port", &self.allocated_port)
            .field("config_number", &self.config_number)
            .field("db_fingerprint", &self.db_fingerprint)
            .field("failed_pair_attempts", &self.failed_pair_attempts)
            .finish()
    }
}

/// Durable HomeKit controller pairing record.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingRecord {
    pub controller_id: Vec<u8>,
    pub ltpk: [u8; 32],
    pub is_admin: bool,
}

impl fmt::Debug for PairingRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PairingRecord")
            .field("controller_id_len", &self.controller_id.len())
            .field("is_admin", &self.is_admin)
            .finish_non_exhaustive()
    }
}

/// Outcome returned when inserting or updating a controller pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddPairingOutcome {
    /// A new controller pairing row was inserted.
    Added,
    /// An existing controller with a matching public key had its permissions updated.
    Updated,
}

/// Outcome returned when removing a controller pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemovePairingOutcome {
    /// `true` when the named controller existed before removal.
    pub removed: bool,
    /// `true` when removing the controller left zero admin pairings.
    pub final_admin_removed: bool,
    /// Number of remaining non-admin pairings deleted atomically after final-admin removal.
    pub cleared_remaining_pairings: u32,
}

/// Outcome returned when reconciling an accessory's attribute database fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbFingerprintUpdate {
    /// Current HAP configuration number (`c#`) after reconciliation.
    pub config_number: u32,
    /// `true` when the fingerprint changed and `config_number` incremented.
    pub changed: bool,
}

struct StoreInner {
    connection: turso::Connection,
    path: PathBuf,
}

/// Thread-safe handle to the durable HomeKit identity and pairing SQLite database.
#[derive(Clone)]
pub struct HomeKitStateStore {
    inner: Arc<Mutex<StoreInner>>,
}

impl HomeKitStateStore {
    /// Opens or initializes the durable HomeKit database at `path`.
    ///
    /// Rejects symlinks, enforces `0600` permissions on Unix, and fails closed on
    /// truncated, corrupt, or unsupported-schema databases.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError`] if path safety, permissions, schema version, or
    /// database integrity checks fail.
    pub fn open(path: &Path) -> Result<Self, HomeKitStateError> {
        let existed_nonempty = prepare_secure_db_path(path)?;
        let path_str = path.to_str().ok_or_else(|| {
            HomeKitStateError::UnsafePath("HomeKit state path is not valid UTF-8".to_owned())
        })?;
        let database = pollster::block_on(turso::Builder::new_local(path_str).build())
            .map_err(|error| classify_open_error(existed_nonempty, &error))?;
        let connection = database
            .connect()
            .map_err(|error| classify_open_error(existed_nonempty, &error))?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;

        initialize_and_verify_schema(&connection, existed_nonempty)?;
        enforce_private_db_permissions(path)?;

        Ok(Self {
            inner: Arc::new(Mutex::new(StoreInner {
                connection,
                path: path.to_path_buf(),
            })),
        })
    }

    /// Returns the filesystem path of the opened database.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .path
            .clone()
    }

    /// Loads or atomically creates a durable accessory record for `profile_identity`.
    ///
    /// Preserves `allocated_port` across restarts and camera reorders. Returns
    /// [`HomeKitStateError::PortConflict`] rather than silently moving a paired accessory.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError`] on invalid inputs, port conflict, or storage error.
    pub fn get_or_create_accessory(
        &self,
        profile_identity: &str,
        explicit_port: Option<u16>,
        port_start: u16,
        port_end: u16,
        initial_db_fingerprint: &str,
    ) -> Result<AccessoryState, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        validate_port_pool(port_start, port_end, explicit_port)?;
        validate_fingerprint(initial_db_fingerprint)?;

        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = with_immediate_tx(&guard.connection, |conn| {
            let existing_all = load_all_accessories(conn)?;
            let mut used_ports: HashMap<u16, String> = HashMap::new();
            let mut used_ids: HashSet<String> = HashSet::new();
            let mut found: Option<AccessoryState> = None;

            for item in existing_all {
                used_ids.insert(item.accessory_id.clone());
                if item.profile_identity == profile_identity {
                    found = Some(item);
                } else {
                    used_ports.insert(item.allocated_port, item.profile_identity);
                }
            }

            if let Some(mut existing) = found {
                let paired = count_pairings(conn, profile_identity)? > 0;
                let resolved_port = resolve_existing_port(
                    profile_identity,
                    existing.allocated_port,
                    paired,
                    explicit_port,
                    port_start,
                    port_end,
                    &used_ports,
                )?;
                if resolved_port != existing.allocated_port {
                    pollster::block_on(conn.execute(
                        "UPDATE homekit_accessories SET allocated_port = ?1 WHERE profile_identity = ?2",
                        turso::params![i64::from(resolved_port), profile_identity],
                    ))
                    .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
                    existing.allocated_port = resolved_port;
                }
                return Ok(existing);
            }

            if used_ids.len() >= MAX_ACCESSORIES {
                return Err(HomeKitStateError::PortConflict(format!(
                    "HomeKit state reached the maximum of {MAX_ACCESSORIES} accessories"
                )));
            }

            let allocated_port = allocate_new_port(
                profile_identity,
                explicit_port,
                port_start,
                port_end,
                &used_ports,
            )?;
            let accessory = AccessoryState {
                profile_identity: profile_identity.to_owned(),
                accessory_id: generate_unique_accessory_id(&used_ids)?,
                signing_seed: generate_signing_seed()?,
                setup_code: generate_setup_code()?,
                setup_id: generate_setup_id()?,
                allocated_port,
                config_number: 1,
                db_fingerprint: initial_db_fingerprint.to_owned(),
                failed_pair_attempts: 0,
            };
            insert_accessory(conn, &accessory)?;
            Ok(accessory)
        })?;
        enforce_private_db_permissions(&guard.path)?;
        Ok(state)
    }

    /// Loads an existing accessory record without creating one.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError`] on invalid input or storage corruption.
    pub fn get_accessory(
        &self,
        profile_identity: &str,
    ) -> Result<Option<AccessoryState>, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_accessory(&guard.connection, profile_identity)
    }

    /// Lists all persisted accessories ordered by `profile_identity`.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError`] on storage or corruption failure.
    pub fn list_accessories(&self) -> Result<Vec<AccessoryState>, HomeKitStateError> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_all_accessories(&guard.connection)
    }

    /// Atomically increments the persisted failed Pair Setup attempt counter.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError::NotFound`] if the accessory does not exist.
    pub fn record_failed_pair_attempt(
        &self,
        profile_identity: &str,
    ) -> Result<u32, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        with_immediate_tx(&guard.connection, |conn| {
            let current = load_accessory(conn, profile_identity)?
                .ok_or_else(|| HomeKitStateError::NotFound(profile_identity.to_owned()))?;
            let next = current.failed_pair_attempts.saturating_add(1);
            pollster::block_on(conn.execute(
                "UPDATE homekit_accessories SET failed_pair_attempts = ?1 WHERE profile_identity = ?2",
                turso::params![i64::from(next), profile_identity],
            ))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
            Ok(next)
        })
    }

    /// Resets the persisted failed Pair Setup attempt counter to zero.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError::NotFound`] if the accessory does not exist.
    pub fn reset_failed_pair_attempts(
        &self,
        profile_identity: &str,
    ) -> Result<(), HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        with_immediate_tx(&guard.connection, |conn| {
            let changed = pollster::block_on(conn.execute(
                "UPDATE homekit_accessories SET failed_pair_attempts = 0 WHERE profile_identity = ?1",
                turso::params![profile_identity],
            ))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
            if changed == 0 {
                return Err(HomeKitStateError::NotFound(profile_identity.to_owned()));
            }
            Ok(())
        })
    }

    /// Atomically adds or updates a controller pairing, verifying key identity and capacity.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError::AuthenticationFailed`] if `controller_id` already exists
    /// with a different `ltpk`, or [`HomeKitStateError::MaxPairingsReached`] when full.
    pub fn add_pairing(
        &self,
        profile_identity: &str,
        controller_id: &[u8],
        ltpk: [u8; 32],
        is_admin: bool,
    ) -> Result<AddPairingOutcome, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        validate_controller_id(controller_id)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        with_immediate_tx(&guard.connection, |conn| {
            ensure_accessory_exists(conn, profile_identity)?;
            if let Some(existing) = load_pairing(conn, profile_identity, controller_id)? {
                if !bool::from(existing.ltpk.ct_eq(&ltpk)) {
                    return Err(HomeKitStateError::AuthenticationFailed);
                }
                pollster::block_on(conn.execute(
                    "UPDATE homekit_pairings SET is_admin = ?1 WHERE profile_identity = ?2 AND controller_id = ?3",
                    turso::params![i64::from(is_admin), profile_identity, controller_id],
                ))
                .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
                return Ok(AddPairingOutcome::Updated);
            }
            let count = count_pairings(conn, profile_identity)?;
            if count >= MAX_CONTROLLERS_PER_ACCESSORY {
                return Err(HomeKitStateError::MaxPairingsReached);
            }
            pollster::block_on(conn.execute(
                "INSERT INTO homekit_pairings(profile_identity, controller_id, ltpk, is_admin) VALUES(?1, ?2, ?3, ?4)",
                turso::params![
                    profile_identity,
                    controller_id,
                    ltpk.as_slice(),
                    i64::from(is_admin)
                ],
            ))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
            Ok(AddPairingOutcome::Added)
        })
    }

    /// Atomically removes a controller pairing and clears all pairings if the last admin leaves.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError::NotFound`] if the accessory does not exist.
    pub fn remove_pairing(
        &self,
        profile_identity: &str,
        controller_id: &[u8],
    ) -> Result<RemovePairingOutcome, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        validate_controller_id(controller_id)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        with_immediate_tx(&guard.connection, |conn| {
            ensure_accessory_exists(conn, profile_identity)?;
            let existing = load_pairing(conn, profile_identity, controller_id)?;
            let Some(existing) = existing else {
                return Ok(RemovePairingOutcome {
                    removed: false,
                    final_admin_removed: false,
                    cleared_remaining_pairings: 0,
                });
            };
            pollster::block_on(conn.execute(
                "DELETE FROM homekit_pairings WHERE profile_identity = ?1 AND controller_id = ?2",
                turso::params![profile_identity, controller_id],
            ))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;

            if existing.is_admin && count_admin_pairings(conn, profile_identity)? == 0 {
                let cleared = pollster::block_on(conn.execute(
                    "DELETE FROM homekit_pairings WHERE profile_identity = ?1",
                    turso::params![profile_identity],
                ))
                .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
                let cleared_remaining_pairings = u32::try_from(cleared).map_err(|_| {
                    HomeKitStateError::CorruptDatabase("pairing count overflow".to_owned())
                })?;
                return Ok(RemovePairingOutcome {
                    removed: true,
                    final_admin_removed: true,
                    cleared_remaining_pairings,
                });
            }

            Ok(RemovePairingOutcome {
                removed: true,
                final_admin_removed: false,
                cleared_remaining_pairings: 0,
            })
        })
    }

    /// Loads one controller pairing by `profile_identity` and `controller_id`.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError`] on invalid input or storage failure.
    pub fn get_pairing(
        &self,
        profile_identity: &str,
        controller_id: &[u8],
    ) -> Result<Option<PairingRecord>, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        validate_controller_id(controller_id)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_pairing(&guard.connection, profile_identity, controller_id)
    }

    /// Lists all controller pairings for `profile_identity`.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError::NotFound`] if the accessory does not exist.
    pub fn list_pairings(
        &self,
        profile_identity: &str,
    ) -> Result<Vec<PairingRecord>, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_accessory_exists(&guard.connection, profile_identity)?;
        load_pairings_for_accessory(&guard.connection, profile_identity)
    }

    /// Clears all pairings and rotates setup credentials for one camera without touching others.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError::NotFound`] if the accessory does not exist.
    pub fn factory_reset_accessory(
        &self,
        profile_identity: &str,
    ) -> Result<AccessoryState, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        with_immediate_tx(&guard.connection, |conn| {
            let mut current = load_accessory(conn, profile_identity)?
                .ok_or_else(|| HomeKitStateError::NotFound(profile_identity.to_owned()))?;
            let new_seed = generate_signing_seed()?;
            let new_setup_code = generate_setup_code_excluding(current.setup_code.as_str())?;
            let new_setup_id = generate_setup_id_excluding(&current.setup_id)?;

            pollster::block_on(conn.execute(
                "DELETE FROM homekit_pairings WHERE profile_identity = ?1",
                turso::params![profile_identity],
            ))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
            pollster::block_on(conn.execute(
                "UPDATE homekit_accessories
                 SET signing_seed = ?1, setup_code = ?2, setup_id = ?3, failed_pair_attempts = 0
                 WHERE profile_identity = ?4",
                turso::params![
                    new_seed.as_slice(),
                    new_setup_code.as_str(),
                    new_setup_id.as_str(),
                    profile_identity
                ],
            ))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;

            current.signing_seed = new_seed;
            current.setup_code = new_setup_code;
            current.setup_id = new_setup_id;
            current.failed_pair_attempts = 0;
            Ok(current)
        })
    }

    /// Updates `db_fingerprint` and increments `config_number` only when the fingerprint changed.
    ///
    /// # Errors
    /// Returns [`HomeKitStateError::NotFound`] if the accessory does not exist.
    pub fn update_db_fingerprint(
        &self,
        profile_identity: &str,
        db_fingerprint: &str,
    ) -> Result<DbFingerprintUpdate, HomeKitStateError> {
        validate_profile_identity(profile_identity)?;
        validate_fingerprint(db_fingerprint)?;
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        with_immediate_tx(&guard.connection, |conn| {
            let current = load_accessory(conn, profile_identity)?
                .ok_or_else(|| HomeKitStateError::NotFound(profile_identity.to_owned()))?;
            if current.db_fingerprint == db_fingerprint {
                return Ok(DbFingerprintUpdate {
                    config_number: current.config_number,
                    changed: false,
                });
            }
            let next_config_number = next_hap_config_number(current.config_number);
            pollster::block_on(conn.execute(
                "UPDATE homekit_accessories
                 SET config_number = ?1, db_fingerprint = ?2
                 WHERE profile_identity = ?3",
                turso::params![
                    i64::from(next_config_number),
                    db_fingerprint,
                    profile_identity
                ],
            ))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
            Ok(DbFingerprintUpdate {
                config_number: next_config_number,
                changed: true,
            })
        })
    }
}

const fn next_hap_config_number(current: u32) -> u32 {
    if current == 0 || current >= MAX_HAP_CONFIG_NUMBER {
        1
    } else {
        current + 1
    }
}

fn prepare_secure_db_path(path: &Path) -> Result<bool, HomeKitStateError> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| {
            HomeKitStateError::UnsafePath(
                "HomeKit state path must include a parent directory".to_owned(),
            )
        })?;
    if let Ok(meta) = std::fs::symlink_metadata(parent) {
        if meta.file_type().is_symlink() {
            return Err(HomeKitStateError::UnsafePath(
                "HomeKit state parent directory cannot be a symlink".to_owned(),
            ));
        }
        if !meta.is_dir() {
            return Err(HomeKitStateError::UnsafePath(
                "HomeKit state parent path is not a directory".to_owned(),
            ));
        }
    } else {
        std::fs::create_dir_all(parent)
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
    }

    reject_symlink_sidecars(path)?;

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(HomeKitStateError::UnsafePath(
                    "HomeKit state database path cannot be a symlink".to_owned(),
                ));
            }
            if !meta.is_file() {
                return Err(HomeKitStateError::UnsafePath(
                    "HomeKit state database path must be a regular file".to_owned(),
                ));
            }
            if meta.len() > MAX_HOMEKIT_DB_BYTES {
                return Err(HomeKitStateError::CorruptDatabase(
                    "HomeKit state database exceeds maximum permitted size".to_owned(),
                ));
            }
            if meta.len() == 0 {
                return Ok(false);
            }
            validate_sqlite_header(path, meta.len())?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            create_private_empty_file(path)?;
            Ok(false)
        }
        Err(error) => Err(HomeKitStateError::Storage(error.to_string())),
    }
}

fn reject_symlink_sidecars(path: &Path) -> Result<(), HomeKitStateError> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_os_string();
        os.push(suffix);
        let sidecar = PathBuf::from(os);
        match std::fs::symlink_metadata(&sidecar) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(HomeKitStateError::UnsafePath(format!(
                    "HomeKit database sidecar {suffix} cannot be a symlink or special file"
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(HomeKitStateError::Storage(error.to_string())),
        }
    }
    Ok(())
}

fn validate_sqlite_header(path: &Path, len: u64) -> Result<(), HomeKitStateError> {
    if len < SQLITE_HEADER_BYTES as u64 {
        return Err(HomeKitStateError::CorruptDatabase(
            "HomeKit state database is truncated below the SQLite header size".to_owned(),
        ));
    }
    let mut file = open_regular_readonly(path)?;
    let mut header = [0_u8; SQLITE_HEADER_BYTES];
    file.read_exact(&mut header).map_err(|error| {
        HomeKitStateError::CorruptDatabase(format!(
            "HomeKit state database header could not be read: {error}"
        ))
    })?;
    if &header[..SQLITE_HEADER_MAGIC.len()] != SQLITE_HEADER_MAGIC {
        return Err(HomeKitStateError::CorruptDatabase(
            "HomeKit state database does not contain a valid SQLite header".to_owned(),
        ));
    }
    Ok(())
}

fn open_regular_readonly(path: &Path) -> Result<std::fs::File, HomeKitStateError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options.open(path).map_err(|error| {
        HomeKitStateError::UnsafePath(format!("unable to open HomeKit database safely: {error}"))
    })
}

fn create_private_empty_file(path: &Path) -> Result<(), HomeKitStateError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let _file = options
        .open(path)
        .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
    enforce_private_db_permissions(path)
}

#[cfg(unix)]
fn enforce_private_db_permissions(path: &Path) -> Result<(), HomeKitStateError> {
    use std::os::unix::fs::PermissionsExt as _;

    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut os = path.as_os_str().to_os_string();
        os.push(suffix);
        let candidate = PathBuf::from(os);
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(HomeKitStateError::UnsafePath(
                        "HomeKit state file became a symlink".to_owned(),
                    ));
                }
                std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o600))
                    .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(HomeKitStateError::Storage(error.to_string())),
        }
    }
    Ok(())
}

#[cfg(not(unix))]
const fn enforce_private_db_permissions(_path: &Path) -> Result<(), HomeKitStateError> {
    Ok(())
}

fn classify_open_error(existed_nonempty: bool, error: &turso::Error) -> HomeKitStateError {
    if existed_nonempty {
        HomeKitStateError::CorruptDatabase(format!(
            "failed to open existing HomeKit state database: {error}"
        ))
    } else {
        HomeKitStateError::Storage(error.to_string())
    }
}

fn initialize_and_verify_schema(
    connection: &turso::Connection,
    existed_nonempty: bool,
) -> Result<(), HomeKitStateError> {
    let version = query_scalar_i64(connection, "PRAGMA user_version")
        .map_err(|error| classify_corrupt_or_storage(existed_nonempty, error))?;

    if version == 0 {
        if existed_nonempty {
            let objects = query_scalar_i64(
                connection,
                "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table', 'index')",
            )
            .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
            if objects != 0 {
                return Err(HomeKitStateError::CorruptDatabase(
                    "existing HomeKit database has schema version 0 with unexpected objects"
                        .to_owned(),
                ));
            }
        }
        with_immediate_tx(connection, |conn| {
            pollster::block_on(conn.execute_batch(
                "CREATE TABLE homekit_accessories (
                    profile_identity TEXT PRIMARY KEY,
                    accessory_id TEXT NOT NULL UNIQUE,
                    signing_seed BLOB NOT NULL CHECK(length(signing_seed) = 32),
                    setup_code TEXT NOT NULL,
                    setup_id TEXT NOT NULL,
                    allocated_port INTEGER NOT NULL UNIQUE CHECK(allocated_port >= 1024 AND allocated_port <= 65535),
                    config_number INTEGER NOT NULL CHECK(config_number >= 1 AND config_number <= 65535),
                    db_fingerprint TEXT NOT NULL,
                    failed_pair_attempts INTEGER NOT NULL CHECK(failed_pair_attempts >= 0)
                );
                CREATE TABLE homekit_pairings (
                    profile_identity TEXT NOT NULL,
                    controller_id BLOB NOT NULL,
                    ltpk BLOB NOT NULL CHECK(length(ltpk) = 32),
                    is_admin INTEGER NOT NULL CHECK(is_admin IN (0, 1)),
                    PRIMARY KEY (profile_identity, controller_id)
                );
                PRAGMA user_version = 1;",
            ))
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
            Ok(())
        })?;
        return Ok(());
    }

    if version != HOMEKIT_STATE_SCHEMA_VERSION {
        return Err(HomeKitStateError::UnsupportedSchemaVersion(version));
    }

    verify_existing_database(connection)
}

fn verify_existing_database(connection: &turso::Connection) -> Result<(), HomeKitStateError> {
    let integrity = pollster::block_on(async {
        let mut rows = connection.query("PRAGMA integrity_check", ()).await?;
        rows.next()
            .await?
            .ok_or(turso::Error::QueryReturnedNoRows)?
            .get::<String>(0)
    })
    .map_err(|error| {
        HomeKitStateError::CorruptDatabase(format!(
            "HomeKit database integrity check failed: {error}"
        ))
    })?;
    if !integrity.eq_ignore_ascii_case("ok") {
        return Err(HomeKitStateError::CorruptDatabase(format!(
            "HomeKit database failed integrity check: {integrity}"
        )));
    }

    let accessories = load_all_accessories(connection)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let mut known_profiles = HashSet::with_capacity(accessories.len());
    for accessory in &accessories {
        known_profiles.insert(accessory.profile_identity.clone());
    }

    let pairing_rows: Result<(), HomeKitStateError> = pollster::block_on(async {
        let mut rows = connection
            .query(
                "SELECT profile_identity, controller_id, ltpk, is_admin FROM homekit_pairings",
                (),
            )
            .await
            .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
        let mut counts: HashMap<String, usize> = HashMap::new();
        while let Some(row) = rows
            .next()
            .await
            .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?
        {
            let profile: String = row
                .get(0)
                .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
            let controller_id: Vec<u8> = row
                .get(1)
                .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
            let ltpk: Vec<u8> = row
                .get(2)
                .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
            let is_admin: i64 = row
                .get(3)
                .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
            if !known_profiles.contains(&profile)
                || controller_id.is_empty()
                || controller_id.len() > MAX_CONTROLLER_ID_BYTES
                || ltpk.len() != 32
                || !matches!(is_admin, 0 | 1)
            {
                return Err(HomeKitStateError::CorruptDatabase(
                    "persisted HomeKit pairing row failed invariant check".to_owned(),
                ));
            }
            let entry = counts.entry(profile).or_insert(0);
            *entry += 1;
            if *entry > MAX_CONTROLLERS_PER_ACCESSORY {
                return Err(HomeKitStateError::CorruptDatabase(
                    "persisted HomeKit pairings exceed maximum controllers per accessory"
                        .to_owned(),
                ));
            }
        }
        Ok(())
    });
    pairing_rows
}

fn classify_corrupt_or_storage(
    existed_nonempty: bool,
    error: HomeKitStateError,
) -> HomeKitStateError {
    if existed_nonempty {
        HomeKitStateError::CorruptDatabase(error.to_string())
    } else {
        error
    }
}

fn with_immediate_tx<T>(
    connection: &turso::Connection,
    body: impl FnOnce(&turso::Connection) -> Result<T, HomeKitStateError>,
) -> Result<T, HomeKitStateError> {
    pollster::block_on(connection.execute_batch("BEGIN IMMEDIATE"))
        .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
    match body(connection) {
        Ok(value) => {
            if let Err(error) = pollster::block_on(connection.execute_batch("COMMIT")) {
                let _ = pollster::block_on(connection.execute_batch("ROLLBACK"));
                return Err(HomeKitStateError::Storage(error.to_string()));
            }
            Ok(value)
        }
        Err(error) => {
            let _ = pollster::block_on(connection.execute_batch("ROLLBACK"));
            Err(error)
        }
    }
}

fn query_scalar_i64(connection: &turso::Connection, sql: &str) -> Result<i64, HomeKitStateError> {
    pollster::block_on(async {
        let mut rows = connection.query(sql, ()).await?;
        rows.next()
            .await?
            .ok_or(turso::Error::QueryReturnedNoRows)?
            .get::<i64>(0)
    })
    .map_err(|error| HomeKitStateError::Storage(error.to_string()))
}

fn insert_accessory(
    connection: &turso::Connection,
    accessory: &AccessoryState,
) -> Result<(), HomeKitStateError> {
    pollster::block_on(connection.execute(
        "INSERT INTO homekit_accessories(
            profile_identity, accessory_id, signing_seed, setup_code, setup_id,
            allocated_port, config_number, db_fingerprint, failed_pair_attempts
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        turso::params![
            accessory.profile_identity.as_str(),
            accessory.accessory_id.as_str(),
            accessory.signing_seed.as_slice(),
            accessory.setup_code.as_str(),
            accessory.setup_id.as_str(),
            i64::from(accessory.allocated_port),
            i64::from(accessory.config_number),
            accessory.db_fingerprint.as_str(),
            i64::from(accessory.failed_pair_attempts),
        ],
    ))
    .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
    Ok(())
}

fn load_accessory(
    connection: &turso::Connection,
    profile_identity: &str,
) -> Result<Option<AccessoryState>, HomeKitStateError> {
    pollster::block_on(async {
        let mut rows = connection
            .query(
                "SELECT profile_identity, accessory_id, signing_seed, setup_code, setup_id,
                        allocated_port, config_number, db_fingerprint, failed_pair_attempts
                 FROM homekit_accessories WHERE profile_identity = ?1",
                turso::params![profile_identity],
            )
            .await
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
        rows.next()
            .await
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?
            .map(|row| decode_accessory_row(&row))
            .transpose()
    })
}

fn load_all_accessories(
    connection: &turso::Connection,
) -> Result<Vec<AccessoryState>, HomeKitStateError> {
    pollster::block_on(async {
        let limit = i64::try_from(MAX_ACCESSORIES + 1)
            .map_err(|_| HomeKitStateError::Storage("accessory limit overflow".to_owned()))?;
        let mut rows = connection
            .query(
                "SELECT profile_identity, accessory_id, signing_seed, setup_code, setup_id,
                        allocated_port, config_number, db_fingerprint, failed_pair_attempts
                 FROM homekit_accessories ORDER BY profile_identity LIMIT ?1",
                turso::params![limit],
            )
            .await
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
        let mut items = Vec::new();
        while let Some(row) = rows
            .next()
            .await
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?
        {
            if items.len() >= MAX_ACCESSORIES {
                return Err(HomeKitStateError::CorruptDatabase(
                    "HomeKit database exceeds maximum accessory count".to_owned(),
                ));
            }
            items.push(decode_accessory_row(&row)?);
        }
        Ok(items)
    })
}

fn decode_accessory_row(row: &turso::Row) -> Result<AccessoryState, HomeKitStateError> {
    let profile_identity: String = row
        .get(0)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let accessory_id: String = row
        .get(1)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let seed_vec: Vec<u8> = row
        .get(2)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let seed_arr: [u8; 32] = seed_vec.try_into().map_err(|_| {
        HomeKitStateError::CorruptDatabase("persisted signing_seed must be 32 bytes".to_owned())
    })?;
    let setup_code: String = row
        .get(3)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let setup_id: String = row
        .get(4)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let port_raw: i64 = row
        .get(5)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let config_raw: i64 = row
        .get(6)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let db_fingerprint: String = row
        .get(7)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let failed_raw: i64 = row
        .get(8)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;

    let allocated_port = u16::try_from(port_raw)
        .ok()
        .filter(|port| *port >= MIN_HOMEKIT_PORT)
        .ok_or_else(|| {
            HomeKitStateError::CorruptDatabase(
                "persisted allocated_port is out of range".to_owned(),
            )
        })?;
    let config_number = u32::try_from(config_raw)
        .ok()
        .filter(|num| (1..=MAX_HAP_CONFIG_NUMBER).contains(num))
        .ok_or_else(|| {
            HomeKitStateError::CorruptDatabase("persisted config_number is out of range".to_owned())
        })?;
    let failed_pair_attempts = u32::try_from(failed_raw).map_err(|_| {
        HomeKitStateError::CorruptDatabase(
            "persisted failed_pair_attempts is out of range".to_owned(),
        )
    })?;

    if !is_valid_accessory_id(&accessory_id)
        || !is_valid_setup_code(&setup_code)
        || !is_valid_setup_id(&setup_id)
        || db_fingerprint.len() > MAX_DB_FINGERPRINT_BYTES
    {
        return Err(HomeKitStateError::CorruptDatabase(
            "persisted HomeKit accessory row failed format validation".to_owned(),
        ));
    }

    Ok(AccessoryState {
        profile_identity,
        accessory_id,
        signing_seed: Zeroizing::new(seed_arr),
        setup_code: Zeroizing::new(setup_code),
        setup_id,
        allocated_port,
        config_number,
        db_fingerprint,
        failed_pair_attempts,
    })
}

fn ensure_accessory_exists(
    connection: &turso::Connection,
    profile_identity: &str,
) -> Result<(), HomeKitStateError> {
    let exists = pollster::block_on(async {
        let mut rows = connection
            .query(
                "SELECT 1 FROM homekit_accessories WHERE profile_identity = ?1",
                turso::params![profile_identity],
            )
            .await?;
        Ok::<bool, turso::Error>(rows.next().await?.is_some())
    })
    .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
    if !exists {
        return Err(HomeKitStateError::NotFound(profile_identity.to_owned()));
    }
    Ok(())
}

fn load_pairing(
    connection: &turso::Connection,
    profile_identity: &str,
    controller_id: &[u8],
) -> Result<Option<PairingRecord>, HomeKitStateError> {
    pollster::block_on(async {
        let mut rows = connection
            .query(
                "SELECT controller_id, ltpk, is_admin
                 FROM homekit_pairings
                 WHERE profile_identity = ?1 AND controller_id = ?2",
                turso::params![profile_identity, controller_id],
            )
            .await
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
        rows.next()
            .await
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?
            .map(|row| decode_pairing_row(&row))
            .transpose()
    })
}

fn load_pairings_for_accessory(
    connection: &turso::Connection,
    profile_identity: &str,
) -> Result<Vec<PairingRecord>, HomeKitStateError> {
    pollster::block_on(async {
        let limit = i64::try_from(MAX_CONTROLLERS_PER_ACCESSORY + 1)
            .map_err(|_| HomeKitStateError::Storage("pairing limit overflow".to_owned()))?;
        let mut rows = connection
            .query(
                "SELECT controller_id, ltpk, is_admin
                 FROM homekit_pairings
                 WHERE profile_identity = ?1
                 ORDER BY controller_id
                 LIMIT ?2",
                turso::params![profile_identity, limit],
            )
            .await
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
        let mut records = Vec::new();
        while let Some(row) = rows
            .next()
            .await
            .map_err(|error| HomeKitStateError::Storage(error.to_string()))?
        {
            if records.len() >= MAX_CONTROLLERS_PER_ACCESSORY {
                return Err(HomeKitStateError::CorruptDatabase(
                    "persisted pairings exceed maximum per accessory".to_owned(),
                ));
            }
            records.push(decode_pairing_row(&row)?);
        }
        Ok(records)
    })
}

fn decode_pairing_row(row: &turso::Row) -> Result<PairingRecord, HomeKitStateError> {
    let controller_id: Vec<u8> = row
        .get(0)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let ltpk_vec: Vec<u8> = row
        .get(1)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let ltpk: [u8; 32] = ltpk_vec.try_into().map_err(|_| {
        HomeKitStateError::CorruptDatabase("persisted pairing ltpk must be 32 bytes".to_owned())
    })?;
    let is_admin_raw: i64 = row
        .get(2)
        .map_err(|error| HomeKitStateError::CorruptDatabase(error.to_string()))?;
    let is_admin = match is_admin_raw {
        0 => false,
        1 => true,
        _ => {
            return Err(HomeKitStateError::CorruptDatabase(
                "persisted pairing is_admin must be 0 or 1".to_owned(),
            ));
        }
    };
    Ok(PairingRecord {
        controller_id,
        ltpk,
        is_admin,
    })
}

fn count_pairings(
    connection: &turso::Connection,
    profile_identity: &str,
) -> Result<usize, HomeKitStateError> {
    let raw = pollster::block_on(async {
        let mut rows = connection
            .query(
                "SELECT COUNT(*) FROM homekit_pairings WHERE profile_identity = ?1",
                turso::params![profile_identity],
            )
            .await?;
        rows.next()
            .await?
            .ok_or(turso::Error::QueryReturnedNoRows)?
            .get::<i64>(0)
    })
    .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
    usize::try_from(raw)
        .map_err(|_| HomeKitStateError::CorruptDatabase("negative pairing count".to_owned()))
}

fn count_admin_pairings(
    connection: &turso::Connection,
    profile_identity: &str,
) -> Result<usize, HomeKitStateError> {
    let raw = pollster::block_on(async {
        let mut rows = connection
            .query(
                "SELECT COUNT(*) FROM homekit_pairings WHERE profile_identity = ?1 AND is_admin = 1",
                turso::params![profile_identity],
            )
            .await?;
        rows.next()
            .await?
            .ok_or(turso::Error::QueryReturnedNoRows)?
            .get::<i64>(0)
    })
    .map_err(|error| HomeKitStateError::Storage(error.to_string()))?;
    usize::try_from(raw)
        .map_err(|_| HomeKitStateError::CorruptDatabase("negative admin count".to_owned()))
}

fn resolve_existing_port(
    profile_identity: &str,
    current_port: u16,
    paired: bool,
    explicit_port: Option<u16>,
    port_start: u16,
    port_end: u16,
    used_ports: &HashMap<u16, String>,
) -> Result<u16, HomeKitStateError> {
    if let Some(requested) = explicit_port {
        if requested == current_port {
            return Ok(current_port);
        }
        if let Some(owner) = used_ports.get(&requested) {
            return Err(HomeKitStateError::PortConflict(format!(
                "HomeKit camera '{profile_identity}' requested port {requested}, which is already allocated to '{owner}'"
            )));
        }
        if paired {
            return Err(HomeKitStateError::PortConflict(format!(
                "HomeKit camera '{profile_identity}' is already paired on port {current_port}; unpair or factory reset it before moving to port {requested}"
            )));
        }
        return Ok(requested);
    }

    if (port_start..=port_end).contains(&current_port) {
        if let Some(owner) = used_ports.get(&current_port) {
            return Err(HomeKitStateError::PortConflict(format!(
                "HomeKit camera '{profile_identity}' port {current_port} collides with '{owner}'"
            )));
        }
        return Ok(current_port);
    }

    if paired {
        return Err(HomeKitStateError::PortConflict(format!(
            "HomeKit camera '{profile_identity}' is paired on port {current_port}, which is outside configured range {port_start}..={port_end}; restore the port range or factory reset the accessory"
        )));
    }
    allocate_new_port(profile_identity, None, port_start, port_end, used_ports)
}

fn allocate_new_port(
    profile_identity: &str,
    explicit_port: Option<u16>,
    port_start: u16,
    port_end: u16,
    used_ports: &HashMap<u16, String>,
) -> Result<u16, HomeKitStateError> {
    if let Some(requested) = explicit_port {
        if let Some(owner) = used_ports.get(&requested) {
            return Err(HomeKitStateError::PortConflict(format!(
                "HomeKit camera '{profile_identity}' requested port {requested}, which is already allocated to '{owner}'"
            )));
        }
        return Ok(requested);
    }
    for port in port_start..=port_end {
        if !used_ports.contains_key(&port) {
            return Ok(port);
        }
    }
    Err(HomeKitStateError::PortConflict(format!(
        "HomeKit port range {port_start}..={port_end} has no free port for camera '{profile_identity}'"
    )))
}

fn validate_profile_identity(profile_identity: &str) -> Result<(), HomeKitStateError> {
    let trimmed = profile_identity.trim();
    if trimmed.is_empty()
        || trimmed != profile_identity
        || trimmed.len() > crate::homekit::config::MAX_HOMEKIT_PROFILE_IDENTITY_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(HomeKitStateError::InvalidInput(
            "HomeKit profile_identity must be a non-empty printable key".to_owned(),
        ));
    }
    Ok(())
}

fn validate_port_pool(
    port_start: u16,
    port_end: u16,
    explicit_port: Option<u16>,
) -> Result<(), HomeKitStateError> {
    if port_start < MIN_HOMEKIT_PORT || port_end < port_start {
        return Err(HomeKitStateError::InvalidInput(format!(
            "HomeKit port range {port_start}..={port_end} is invalid"
        )));
    }
    let span = u32::from(port_end) - u32::from(port_start) + 1;
    if span > MAX_HOMEKIT_PORT_SPAN {
        return Err(HomeKitStateError::InvalidInput(format!(
            "HomeKit port range cannot exceed {MAX_HOMEKIT_PORT_SPAN} ports"
        )));
    }
    if let Some(port) = explicit_port
        && port < MIN_HOMEKIT_PORT
    {
        return Err(HomeKitStateError::InvalidInput(format!(
            "HomeKit explicit port {port} must be at least {MIN_HOMEKIT_PORT}"
        )));
    }
    Ok(())
}

fn validate_controller_id(controller_id: &[u8]) -> Result<(), HomeKitStateError> {
    if controller_id.is_empty() || controller_id.len() > MAX_CONTROLLER_ID_BYTES {
        return Err(HomeKitStateError::InvalidInput(format!(
            "controller_id must contain 1 to {MAX_CONTROLLER_ID_BYTES} bytes"
        )));
    }
    Ok(())
}

fn validate_fingerprint(fingerprint: &str) -> Result<(), HomeKitStateError> {
    if fingerprint.len() > MAX_DB_FINGERPRINT_BYTES {
        return Err(HomeKitStateError::InvalidInput(format!(
            "db_fingerprint cannot exceed {MAX_DB_FINGERPRINT_BYTES} bytes"
        )));
    }
    Ok(())
}

fn fill_random(dest: &mut [u8]) -> Result<(), HomeKitStateError> {
    aws_lc_rs::rand::fill(dest).map_err(|_| {
        HomeKitStateError::Storage("CSPRNG failed to generate random bytes".to_owned())
    })
}

fn generate_signing_seed() -> Result<Zeroizing<[u8; 32]>, HomeKitStateError> {
    let mut seed = Zeroizing::new([0_u8; 32]);
    fill_random(&mut seed[..])?;
    Ok(seed)
}

fn generate_unique_accessory_id(used_ids: &HashSet<String>) -> Result<String, HomeKitStateError> {
    for _ in 0..MAX_GENERATION_ATTEMPTS {
        let mut bytes = [0_u8; 6];
        fill_random(&mut bytes)?;
        // Set locally administered bit (0x02) and clear multicast bit (0x01).
        bytes[0] = (bytes[0] | 0x02) & 0xfe;
        let candidate = format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
        );
        if !used_ids.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(HomeKitStateError::Storage(
        "failed to generate a unique HomeKit accessory ID".to_owned(),
    ))
}

fn generate_setup_code() -> Result<Zeroizing<String>, HomeKitStateError> {
    generate_setup_code_excluding("")
}

fn generate_setup_code_excluding(excluded: &str) -> Result<Zeroizing<String>, HomeKitStateError> {
    for _ in 0..MAX_GENERATION_ATTEMPTS {
        let mut raw = [0_u8; 8];
        fill_random(&mut raw)?;
        let digits: [u8; 8] = raw.map(|byte| byte % 10);
        let candidate = Zeroizing::new(format!(
            "{}{}{}-{}{}-{}{}{}",
            digits[0], digits[1], digits[2], digits[3], digits[4], digits[5], digits[6], digits[7]
        ));
        if is_valid_setup_code(&candidate) && candidate.as_str() != excluded {
            return Ok(candidate);
        }
    }
    Err(HomeKitStateError::Storage(
        "failed to generate a valid HomeKit setup code".to_owned(),
    ))
}

fn generate_setup_id() -> Result<String, HomeKitStateError> {
    generate_setup_id_excluding("")
}

fn generate_setup_id_excluding(excluded: &str) -> Result<String, HomeKitStateError> {
    for _ in 0..MAX_GENERATION_ATTEMPTS {
        let mut raw = [0_u8; 4];
        fill_random(&mut raw)?;
        let mut candidate = String::with_capacity(4);
        for byte in raw {
            candidate.push(char::from(
                SETUP_ID_ALPHABET[usize::from(byte) % SETUP_ID_ALPHABET.len()],
            ));
        }
        if is_valid_setup_id(&candidate) && candidate != excluded {
            return Ok(candidate);
        }
    }
    Err(HomeKitStateError::Storage(
        "failed to generate a valid HomeKit setup ID".to_owned(),
    ))
}

fn is_valid_accessory_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 17 {
        return false;
    }
    for (index, &byte) in bytes.iter().enumerate() {
        if index % 3 == 2 {
            if byte != b':' {
                return false;
            }
        } else if !matches!(byte, b'0'..=b'9' | b'A'..=b'F') {
            return false;
        }
    }
    let Ok(first_octet) = u8::from_str_radix(&value[0..2], 16) else {
        return false;
    };
    (first_octet & 0x03) == 0x02
}

fn is_valid_setup_code(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[3] != b'-' || bytes[6] != b'-' {
        return false;
    }
    if !bytes
        .iter()
        .enumerate()
        .all(|(index, &byte)| index == 3 || index == 6 || byte.is_ascii_digit())
    {
        return false;
    }
    !BANNED_SETUP_CODES.contains(&value)
}

fn is_valid_setup_id(value: &str) -> bool {
    value.len() == 4
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'A'..=b'Z'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db_path(label: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-homekit-state-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join(HOMEKIT_STATE_DB_FILENAME);
        (dir, db)
    }

    #[test]
    fn persists_identity_and_ports_across_restart_and_camera_reorder() {
        let (dir, db_path) = temp_db_path("restart");
        let store = HomeKitStateStore::open(&db_path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let cam_a = store
            .get_or_create_accessory("profile-a", None, 32_000, 32_010, "fp-1")
            .unwrap();
        let cam_b = store
            .get_or_create_accessory("profile-b", None, 32_000, 32_010, "fp-1")
            .unwrap();
        assert_eq!(cam_a.allocated_port, 32_000);
        assert_eq!(cam_b.allocated_port, 32_001);
        assert_eq!(cam_a.config_number, 1);
        assert!(is_valid_accessory_id(&cam_a.accessory_id));
        assert!(is_valid_setup_code(&cam_a.setup_code));
        assert!(is_valid_setup_id(&cam_a.setup_id));

        drop(store);

        let reopened = HomeKitStateStore::open(&db_path).unwrap();
        // Query in reverse order to prove camera reorder does not move ports or identity.
        let reloaded_b = reopened
            .get_or_create_accessory("profile-b", None, 32_000, 32_010, "fp-ignored")
            .unwrap();
        let reloaded_a = reopened
            .get_or_create_accessory("profile-a", None, 32_000, 32_010, "fp-ignored")
            .unwrap();

        assert_eq!(reloaded_a.accessory_id, cam_a.accessory_id);
        assert_eq!(*reloaded_a.signing_seed, *cam_a.signing_seed);
        assert_eq!(*reloaded_a.setup_code, *cam_a.setup_code);
        assert_eq!(reloaded_a.setup_id, cam_a.setup_id);
        assert_eq!(reloaded_a.allocated_port, 32_000);
        assert_eq!(reloaded_b.allocated_port, 32_001);

        let unchanged = reopened.update_db_fingerprint("profile-a", "fp-1").unwrap();
        assert!(!unchanged.changed);
        assert_eq!(unchanged.config_number, 1);

        let bumped = reopened.update_db_fingerprint("profile-a", "fp-2").unwrap();
        assert!(bumped.changed);
        assert_eq!(bumped.config_number, 2);

        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_conflicts_and_paired_accessory_port_moves_return_actionable_errors() {
        let (dir, db_path) = temp_db_path("port-conflict");
        let store = HomeKitStateStore::open(&db_path).unwrap();

        let cam_a = store
            .get_or_create_accessory("profile-a", Some(33_000), 32_000, 32_010, "fp-1")
            .unwrap();
        assert_eq!(cam_a.allocated_port, 33_000);

        let collision = store
            .get_or_create_accessory("profile-b", Some(33_000), 32_000, 32_010, "fp-1")
            .unwrap_err();
        assert!(matches!(collision, HomeKitStateError::PortConflict(_)));

        store
            .add_pairing("profile-a", b"admin-1", [0x11; 32], true)
            .unwrap();
        let paired_move = store
            .get_or_create_accessory("profile-a", Some(33_005), 32_000, 32_010, "fp-1")
            .unwrap_err();
        assert!(matches!(paired_move, HomeKitStateError::PortConflict(_)));

        let range_move = store
            .get_or_create_accessory("profile-a", None, 32_000, 32_010, "fp-1")
            .unwrap_err();
        assert!(matches!(range_move, HomeKitStateError::PortConflict(_)));

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fails_closed_on_corrupt_truncated_unsupported_schema_and_symlink_db() {
        let (dir, db_path) = temp_db_path("corrupt");

        std::fs::write(&db_path, b"short").unwrap();
        assert!(matches!(
            HomeKitStateStore::open(&db_path),
            Err(HomeKitStateError::CorruptDatabase(_))
        ));

        std::fs::write(&db_path, vec![0xaa; 512]).unwrap();
        assert!(matches!(
            HomeKitStateStore::open(&db_path),
            Err(HomeKitStateError::CorruptDatabase(_))
        ));

        let future_path = dir.join("future.db");
        let db =
            pollster::block_on(turso::Builder::new_local(future_path.to_str().unwrap()).build())
                .unwrap();
        let conn = db.connect().unwrap();
        pollster::block_on(conn.execute_batch("PRAGMA user_version = 99;")).unwrap();
        drop(conn);
        drop(db);
        assert!(matches!(
            HomeKitStateStore::open(&future_path),
            Err(HomeKitStateError::UnsupportedSchemaVersion(99))
        ));

        #[cfg(unix)]
        {
            let target = dir.join("target.db");
            let link = dir.join("link.db");
            std::fs::write(&target, b"").unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(matches!(
                HomeKitStateStore::open(&link),
                Err(HomeKitStateError::UnsafePath(_))
            ));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_pairing_ltpk_match_capacity_final_admin_and_factory_reset_isolation() {
        let (dir, db_path) = temp_db_path("pairings");
        let store = HomeKitStateStore::open(&db_path).unwrap();

        let cam_a = store
            .get_or_create_accessory("profile-a", None, 32_000, 32_010, "fp-a")
            .unwrap();
        let cam_b = store
            .get_or_create_accessory("profile-b", None, 32_000, 32_010, "fp-b")
            .unwrap();

        assert_eq!(
            store
                .add_pairing("profile-a", b"ctrl-admin", [0x22; 32], true)
                .unwrap(),
            AddPairingOutcome::Added
        );
        assert_eq!(
            store
                .add_pairing("profile-a", b"ctrl-admin", [0x22; 32], true)
                .unwrap(),
            AddPairingOutcome::Updated
        );
        assert_eq!(
            store
                .add_pairing("profile-a", b"ctrl-admin", [0x99; 32], true)
                .unwrap_err(),
            HomeKitStateError::AuthenticationFailed
        );

        for index in 1..MAX_CONTROLLERS_PER_ACCESSORY {
            let id = format!("ctrl-user-{index}");
            store
                .add_pairing("profile-a", id.as_bytes(), [index as u8; 32], false)
                .unwrap();
        }
        assert_eq!(
            store
                .add_pairing("profile-a", b"ctrl-overflow", [0xee; 32], false)
                .unwrap_err(),
            HomeKitStateError::MaxPairingsReached
        );

        let removed = store.remove_pairing("profile-a", b"ctrl-admin").unwrap();
        assert!(removed.removed);
        assert!(removed.final_admin_removed);
        assert_eq!(
            removed.cleared_remaining_pairings as usize,
            MAX_CONTROLLERS_PER_ACCESSORY - 1
        );
        assert!(store.list_pairings("profile-a").unwrap().is_empty());

        store
            .add_pairing("profile-a", b"a-ctrl", [0x31; 32], true)
            .unwrap();
        store
            .add_pairing("profile-b", b"b-ctrl", [0x41; 32], true)
            .unwrap();
        assert_eq!(store.record_failed_pair_attempt("profile-a").unwrap(), 1);
        assert_eq!(store.record_failed_pair_attempt("profile-a").unwrap(), 2);

        let reset_a = store.factory_reset_accessory("profile-a").unwrap();
        assert!(store.list_pairings("profile-a").unwrap().is_empty());
        assert_eq!(reset_a.failed_pair_attempts, 0);
        assert_eq!(reset_a.allocated_port, cam_a.allocated_port);
        assert_ne!(*reset_a.setup_code, *cam_a.setup_code);
        assert_ne!(reset_a.setup_id, cam_a.setup_id);
        assert_ne!(*reset_a.signing_seed, *cam_a.signing_seed);

        let cam_b_after = store.get_accessory("profile-b").unwrap().unwrap();
        assert_eq!(*cam_b_after.setup_code, *cam_b.setup_code);
        assert_eq!(cam_b_after.setup_id, cam_b.setup_id);
        assert_eq!(store.list_pairings("profile-b").unwrap().len(), 1);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accessory_debug_redacts_setup_code_and_signing_seed() {
        let state = AccessoryState {
            profile_identity: "cam-secret".to_owned(),
            accessory_id: "02:11:22:33:44:55".to_owned(),
            signing_seed: Zeroizing::new([0x5a; 32]),
            setup_code: Zeroizing::new("642-81-937".to_owned()),
            setup_id: "ABCD".to_owned(),
            allocated_port: 32_000,
            config_number: 1,
            db_fingerprint: "fp-1".to_owned(),
            failed_pair_attempts: 0,
        };
        let rendered = format!("{state:?}");
        assert!(rendered.contains("<redacted>"));
        assert!(!rendered.contains("642-81-937"));
        assert!(!rendered.contains("90, 90, 90"));
        assert!(!rendered.contains("5a5a"));
    }
}
