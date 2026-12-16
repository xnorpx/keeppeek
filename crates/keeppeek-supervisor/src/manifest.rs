//! Ed25519 release manifest v2 verification, channel key isolation, and streaming SHA-256 hashing.
//!
//! Binds channel, component, version, CI build sequence, commit SHA, storage schema, platform,
//! binary name, size, SHA-256, and validity window.
//! Verifies the domain-separated v2 Ed25519 signature with `aws-lc-rs`.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::version::{ReleaseVersion, UpdateChannel};

/// Supported schema version for signed release manifests.
pub const MANIFEST_SCHEMA_VERSION_V2: u32 = 2;

/// Runner/supervisor contract revision supported by this supervisor build.
///
/// Increment only when a child executable requires a breaking supervisor or service-host upgrade
/// delivered through a fresh installer.
pub const CURRENT_RUNNER_PROTOCOL_VERSION: u32 = 1;

/// Supported schema version for unsigned slot metadata (`local` and opt-in unsigned `main`).
pub const LOCAL_SLOT_META_SCHEMA_V1: u32 = 1;

/// Default storage schema revision when not explicitly overridden.
pub const DEFAULT_STORAGE_SCHEMA: u32 = 1;

/// Maximum serialized manifest or slot metadata file size accepted from disk.
pub const MAX_MANIFEST_FILE_BYTES: u64 = 64 * 1024;

/// Maximum executable binary size accepted for staging (512 MiB).
pub const MAX_BINARY_SIZE_BYTES: u64 = 512 * 1024 * 1024;

/// Streaming buffer size used while computing SHA-256 digests.
const HASH_BUFFER_BYTES: usize = 64 * 1024;

/// Maximum accepted length of a signing key identifier.
const MAX_KEY_ID_BYTES: usize = 64;

/// Maximum accepted length of a platform identifier.
const MAX_PLATFORM_BYTES: usize = 64;

/// Maximum accepted length of an executable file name.
const MAX_BINARY_NAME_BYTES: usize = 128;

/// Minimum and maximum lowercase hexadecimal commit SHA lengths.
const MIN_COMMIT_SHA_BYTES: usize = 7;
const MAX_COMMIT_SHA_BYTES: usize = 40;

/// Maximum clock skew tolerated when checking `issued_at_unix_secs` (5 minutes).
pub const MAX_CLOCK_SKEW_SECS: u64 = 300;

/// Maximum lifetime allowed between `issued_at_unix_secs` and `expires_at_unix_secs` (365 days).
pub const MAX_MANIFEST_VALIDITY_SECS: u64 = 365 * 24 * 60 * 60;

/// Fixed domain separator prepended before Ed25519 signing and verification.
pub const MANIFEST_DOMAIN_SEPARATOR: &[u8] = b"keeppeek.release-manifest.v2\0";

/// Compiled-in offline release Ed25519 verification keys.
pub const PINNED_RELEASE_KEYS: &[StaticTrustedSigningKey] = &[StaticTrustedSigningKey {
    key_id: "keeppeek-release-2026",
    public_key_bytes: [
        0x4e, 0x91, 0xcb, 0x2c, 0x36, 0xcf, 0x18, 0x00, 0x7a, 0xf3, 0x15, 0x1d, 0xb7, 0x4f, 0x79,
        0xf6, 0xf4, 0x8c, 0xdd, 0x14, 0x22, 0x41, 0xd9, 0xe1, 0xa0, 0x43, 0x9a, 0x31, 0x33, 0x41,
        0xb7, 0xa4,
    ],
}];

/// Compiled-in CI `main` channel Ed25519 verification keys, strictly isolated from `release`.
pub const PINNED_MAIN_KEYS: &[StaticTrustedSigningKey] = &[StaticTrustedSigningKey {
    key_id: "keeppeek-main-2026",
    public_key_bytes: [
        0x28, 0xf7, 0xe0, 0xe3, 0x9d, 0x16, 0x8e, 0x2d, 0xab, 0xfc, 0x91, 0x7c, 0x02, 0x0f, 0x46,
        0x9b, 0xf4, 0x66, 0xf2, 0x4c, 0xba, 0x7f, 0xed, 0x5b, 0x20, 0x30, 0x5d, 0x5a, 0x69, 0x48,
        0x6a, 0xb7,
    ],
}];

const _: () = {
    assert!(MANIFEST_DOMAIN_SEPARATOR.len() == 29);
    assert!(MANIFEST_DOMAIN_SEPARATOR[MANIFEST_DOMAIN_SEPARATOR.len() - 1] == 0);
    assert!(CURRENT_RUNNER_PROTOCOL_VERSION >= 1);
    assert!(HASH_BUFFER_BYTES > 0);
    assert!(MAX_BINARY_SIZE_BYTES > 0);
    assert!(MAX_MANIFEST_VALIDITY_SECS > MAX_CLOCK_SKEW_SECS);
    assert!(!PINNED_RELEASE_KEYS.is_empty());
    assert!(!PINNED_MAIN_KEYS.is_empty());
    assert!(
        PINNED_RELEASE_KEYS[0].public_key_bytes.as_slice().len() == 32
            && PINNED_MAIN_KEYS[0].public_key_bytes.as_slice().len() == 32
    );
};

/// Compile-time pinned Ed25519 public verification key bound to a key identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticTrustedSigningKey {
    /// Key identifier matched against `payload.signing_key_id`.
    pub key_id: &'static str,
    /// Raw 32-byte Ed25519 public key.
    pub public_key_bytes: [u8; 32],
}

impl StaticTrustedSigningKey {
    /// Converts a compiled-in key into an owned [`TrustedSigningKey`].
    #[must_use]
    pub fn to_owned_key(self) -> TrustedSigningKey {
        TrustedSigningKey {
            key_id: self.key_id.to_owned(),
            public_key_bytes: self.public_key_bytes,
        }
    }
}

/// Returns the compiled-in trusted signing keys for `channel`.
#[must_use]
pub fn pinned_keys_for_channel(channel: UpdateChannel) -> Vec<TrustedSigningKey> {
    let slice = match channel {
        UpdateChannel::Release => PINNED_RELEASE_KEYS,
        UpdateChannel::Main => PINNED_MAIN_KEYS,
        UpdateChannel::Local => &[],
    };
    slice
        .iter()
        .copied()
        .map(StaticTrustedSigningKey::to_owned_key)
        .collect()
}

/// Identifies a supervised KeepPeek executable component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComponentKind {
    /// Main KeepPeek recorder and media gateway executable.
    #[serde(rename = "keeppeek")]
    Core,
    /// Separate KeepPeek Vision inference executable.
    #[serde(rename = "keeppeek-vision")]
    Vision,
}

impl ComponentKind {
    /// Returns the canonical component identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "keeppeek",
            Self::Vision => "keeppeek-vision",
        }
    }

    /// Returns the subdirectory name holding immutable slots for this component.
    #[must_use]
    pub const fn slot_dir_name(self) -> &'static str {
        match self {
            Self::Core => "versions",
            Self::Vision => "vision",
        }
    }

    /// Returns the expected executable filename for the given target OS.
    #[must_use]
    pub const fn binary_file_name_for_os(self, os: &str) -> &'static str {
        match (self, os.as_bytes()) {
            (Self::Core, b"windows") => "keeppeek.exe",
            (Self::Core, _) => "keeppeek",
            (Self::Vision, b"windows") => "keeppeek-vision.exe",
            (Self::Vision, _) => "keeppeek-vision",
        }
    }

    /// Returns the expected executable filename for the current host OS.
    #[must_use]
    pub const fn current_binary_file_name(self) -> &'static str {
        self.binary_file_name_for_os(std::env::consts::OS)
    }
}

impl fmt::Display for ComponentKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Declares whether a release maintains N-1 rollback compatibility with storage schemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaCompatibility {
    /// Safe for unattended activation and automatic rollback to the previous binary.
    ExpandContract,
    /// Irreversible schema or config bump requiring explicit operator opt-in.
    Breaking,
}

impl SchemaCompatibility {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ExpandContract => "expand_contract",
            Self::Breaking => "breaking",
        }
    }
}

const fn default_runner_protocol_version() -> u32 {
    CURRENT_RUNNER_PROTOCOL_VERSION
}

/// Unsigned metadata covered by the Manifest v2 Ed25519 signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifestPayload {
    /// Manifest format version (must be [`MANIFEST_SCHEMA_VERSION_V2`]).
    pub schema_version: u32,
    /// Release channel bound to this signature (`release` or `main`, never `local`).
    pub channel: UpdateChannel,
    /// Supervised component targeted by this release.
    pub component: ComponentKind,
    /// Canonical semantic release version.
    pub version: ReleaseVersion,
    /// Monotonic CI build sequence (`0` for `release`, positive `run_number` for `main`).
    pub build_seq: u64,
    /// Git commit SHA (7..=40 lowercase hex characters) built into this artifact.
    pub commit_sha: String,
    /// Monotonic storage schema revision. Increases count as breaking for rollback.
    pub storage_schema: u32,
    /// Runner/supervisor contract revision required by this executable (defaults to `1`).
    #[serde(default = "default_runner_protocol_version")]
    pub runner_protocol_version: u32,
    /// Minimum installed supervisor semantic version required to run this executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_supervisor_version: Option<ReleaseVersion>,
    /// Target `<os>-<arch>` platform string (for example `windows-x86_64`).
    pub platform: String,
    /// Executable filename expected inside the immutable version directory.
    pub binary_name: String,
    /// Lowercase 64-character hexadecimal SHA-256 digest of the executable.
    pub sha256_hex: String,
    /// Exact byte length of the executable binary.
    pub size_bytes: u64,
    /// Storage and configuration rollback compatibility classification.
    pub schema_compatibility: SchemaCompatibility,
    /// Whole-second Unix timestamp when signing occurred.
    pub issued_at_unix_secs: u64,
    /// Whole-second Unix timestamp after which staging rejects the manifest.
    pub expires_at_unix_secs: u64,
    /// Identifier selecting the trusted offline or CI Ed25519 verification key.
    pub signing_key_id: String,
}

/// Signed release manifest distributed alongside a release or `main` binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReleaseManifest {
    /// Signed release metadata.
    pub payload: ReleaseManifestPayload,
    /// Lowercase 128-character hexadecimal Ed25519 signature over canonical v2 transcript bytes.
    pub signature_hex: String,
}

/// On-disk metadata recorded for unsigned slots (`local` and explicit opt-in unsigned `main`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnsignedSlotMetadata {
    /// Metadata schema version (must be [`LOCAL_SLOT_META_SCHEMA_V1`]).
    pub schema_version: u32,
    /// Channel (`local` or `main`, never `release`).
    pub channel: UpdateChannel,
    /// Supervised component stored in this slot.
    pub component: ComponentKind,
    /// Package semantic version of the staged executable.
    pub version: ReleaseVersion,
    /// Optional CI build sequence (`Some` for unsigned `main`, `None` for `local`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_seq: Option<u64>,
    /// Executable filename inside the slot directory.
    pub binary_name: String,
    /// Lowercase 64-character hexadecimal SHA-256 digest of the executable.
    pub sha256_hex: String,
    /// Exact byte length of the executable binary.
    pub size_bytes: u64,
    /// Whole-second Unix timestamp when staging occurred.
    pub staged_at_unix_secs: u64,
}

/// Trusted Ed25519 verification key bound to a key identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedSigningKey {
    /// Key identifier matched against `payload.signing_key_id`.
    pub key_id: String,
    /// Raw 32-byte Ed25519 public key.
    pub public_key_bytes: [u8; 32],
}

/// Validation or cryptographic failure while verifying a release manifest or binary.
#[derive(Debug)]
pub enum ManifestError {
    /// Manifest schema version is unsupported.
    UnsupportedSchemaVersion(u32),
    /// A string or semantic field failed validation.
    InvalidField { field: &'static str, detail: String },
    /// Manifest channel did not match the expected channel (prevents cross-channel replay).
    ChannelMismatch {
        expected: UpdateChannel,
        actual: UpdateChannel,
    },
    /// Manifest timestamps are inverted, future-dated, over-long, or expired at staging time.
    ExpiredOrInvalidWindow {
        issued_at_unix_secs: u64,
        expires_at_unix_secs: u64,
        now_unix_secs: u64,
    },
    /// Manifest platform did not match the expected host platform.
    PlatformMismatch { expected: String, actual: String },
    /// Binary filename did not match the expected component filename for the platform.
    BinaryNameMismatch { expected: String, actual: String },
    /// Binary size was zero or exceeded [`MAX_BINARY_SIZE_BYTES`].
    InvalidBinarySize { size_bytes: u64 },
    /// No trusted signing key matched `signing_key_id`.
    UnknownSigningKey(String),
    /// Hex encoding for key, seed, digest, or signature was malformed.
    InvalidHex { field: &'static str },
    /// `aws-lc-rs` rejected the Ed25519 signing seed.
    InvalidSigningSeed,
    /// Ed25519 signature verification failed.
    InvalidSignature,
    /// Staged binary byte length did not match the signed manifest.
    SizeMismatch {
        expected_bytes: u64,
        actual_bytes: u64,
    },
    /// Staged binary SHA-256 digest did not match the signed manifest.
    DigestMismatch { expected: String, actual: String },
    /// Manifest or metadata file exceeded [`MAX_MANIFEST_FILE_BYTES`].
    ManifestTooLarge { size_bytes: u64 },
    /// Manifest JSON parsing failed.
    ParseJson(serde_json::Error),
    /// Filesystem I/O failed while reading the manifest or binary.
    Io(std::io::Error),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSchemaVersion(version) => {
                write!(
                    formatter,
                    "unsupported release manifest schema version {version}"
                )
            }
            Self::InvalidField { field, detail } => {
                write!(formatter, "invalid manifest field `{field}`: {detail}")
            }
            Self::ChannelMismatch { expected, actual } => write!(
                formatter,
                "release manifest channel `{actual}` does not match expected `{expected}`"
            ),
            Self::ExpiredOrInvalidWindow {
                issued_at_unix_secs,
                expires_at_unix_secs,
                now_unix_secs,
            } => write!(
                formatter,
                "release manifest window [{issued_at_unix_secs}, {expires_at_unix_secs}] is invalid at {now_unix_secs}"
            ),
            Self::PlatformMismatch { expected, actual } => write!(
                formatter,
                "release manifest platform `{actual}` does not match host `{expected}`"
            ),
            Self::BinaryNameMismatch { expected, actual } => write!(
                formatter,
                "release manifest binary_name `{actual}` does not match expected `{expected}`"
            ),
            Self::InvalidBinarySize { size_bytes } => write!(
                formatter,
                "release binary size {size_bytes} bytes is outside 1..={MAX_BINARY_SIZE_BYTES}"
            ),
            Self::UnknownSigningKey(key_id) => {
                write!(formatter, "untrusted release signing key id `{key_id}`")
            }
            Self::InvalidHex { field } => {
                write!(formatter, "invalid hexadecimal encoding in `{field}`")
            }
            Self::InvalidSigningSeed => formatter.write_str("invalid Ed25519 signing key seed"),
            Self::InvalidSignature => {
                formatter.write_str("release manifest Ed25519 signature verification failed")
            }
            Self::SizeMismatch {
                expected_bytes,
                actual_bytes,
            } => write!(
                formatter,
                "release binary length {actual_bytes} bytes does not match manifest {expected_bytes} bytes"
            ),
            Self::DigestMismatch { expected, actual } => write!(
                formatter,
                "release binary SHA-256 `{actual}` does not match manifest `{expected}`"
            ),
            Self::ManifestTooLarge { size_bytes } => write!(
                formatter,
                "release manifest is {size_bytes} bytes, exceeding {MAX_MANIFEST_FILE_BYTES} bytes"
            ),
            Self::ParseJson(error) => write!(formatter, "invalid release manifest JSON: {error}"),
            Self::Io(error) => write!(formatter, "release verification I/O error: {error}"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Returns the canonical `<os>-<arch>` platform string for the current host.
#[must_use]
pub fn current_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Derives a raw 32-byte Ed25519 public key from a 32-byte seed.
///
/// # Errors
/// Returns [`ManifestError::InvalidSigningSeed`] if `aws-lc-rs` rejects the seed.
pub fn public_key_from_seed(seed: &[u8; 32]) -> Result<[u8; 32], ManifestError> {
    let key_pair =
        Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| ManifestError::InvalidSigningSeed)?;
    let raw = key_pair.public_key().as_ref();
    raw.try_into()
        .map_err(|_| ManifestError::InvalidSigningSeed)
}

/// Signs `payload` with a 32-byte Ed25519 seed using the Manifest v2 transcript.
///
/// # Errors
/// Returns [`ManifestError`] when `payload` fails validation or `aws-lc-rs` rejects `seed`.
pub fn sign_manifest(
    payload: ReleaseManifestPayload,
    seed: &[u8; 32],
) -> Result<SignedReleaseManifest, ManifestError> {
    validate_payload_structure(&payload)?;
    let key_pair =
        Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| ManifestError::InvalidSigningSeed)?;
    let transcript = canonical_transcript(&payload);
    let signature = key_pair.sign(&transcript);
    Ok(SignedReleaseManifest {
        payload,
        signature_hex: encode_hex(signature.as_ref()),
    })
}

/// Reads and parses a [`SignedReleaseManifest`] from disk up to [`MAX_MANIFEST_FILE_BYTES`].
///
/// # Errors
/// Returns [`ManifestError`] on I/O failure, oversized files, or invalid JSON.
pub fn read_manifest_file(path: &Path) -> Result<SignedReleaseManifest, ManifestError> {
    let bytes = read_bounded_json_file(path)?;
    serde_json::from_slice(&bytes).map_err(ManifestError::ParseJson)
}

/// Reads and parses [`UnsignedSlotMetadata`] from disk up to [`MAX_MANIFEST_FILE_BYTES`].
///
/// # Errors
/// Returns [`ManifestError`] on I/O failure, oversized files, invalid JSON, or invalid fields.
pub fn read_unsigned_slot_metadata(path: &Path) -> Result<UnsignedSlotMetadata, ManifestError> {
    let bytes = read_bounded_json_file(path)?;
    let meta: UnsignedSlotMetadata =
        serde_json::from_slice(&bytes).map_err(ManifestError::ParseJson)?;
    if meta.schema_version != LOCAL_SLOT_META_SCHEMA_V1 {
        return Err(ManifestError::UnsupportedSchemaVersion(meta.schema_version));
    }
    if meta.channel == UpdateChannel::Release {
        return Err(ManifestError::InvalidField {
            field: "channel",
            detail: "release channel cannot use unsigned slot metadata".to_owned(),
        });
    }
    validate_safe_file_name(&meta.binary_name)?;
    validate_sha256_hex(&meta.sha256_hex)?;
    if meta.size_bytes == 0 || meta.size_bytes > MAX_BINARY_SIZE_BYTES {
        return Err(ManifestError::InvalidBinarySize {
            size_bytes: meta.size_bytes,
        });
    }
    Ok(meta)
}

/// Verifies manifest structure, channel, platform, and Ed25519 signature without checking expiry.
///
/// Called at child launch time so an active slot keeps booting after its 365-day staging window
/// expires while enforcing authenticity against pinned channel keys.
///
/// # Errors
/// Returns [`ManifestError`] when structure, channel, platform, key, or signature fails.
pub fn verify_manifest_signature(
    manifest: &SignedReleaseManifest,
    trusted_keys: &[TrustedSigningKey],
    expected_channel: UpdateChannel,
    expected_platform: &str,
) -> Result<(), ManifestError> {
    let payload = &manifest.payload;
    validate_payload_structure(payload)?;
    if payload.channel != expected_channel {
        return Err(ManifestError::ChannelMismatch {
            expected: expected_channel,
            actual: payload.channel,
        });
    }
    if payload.platform != expected_platform {
        return Err(ManifestError::PlatformMismatch {
            expected: expected_platform.to_owned(),
            actual: payload.platform.clone(),
        });
    }
    let expected_os = expected_platform.split('-').next().unwrap_or("");
    let expected_binary = payload.component.binary_file_name_for_os(expected_os);
    if payload.binary_name != expected_binary {
        return Err(ManifestError::BinaryNameMismatch {
            expected: expected_binary.to_owned(),
            actual: payload.binary_name.clone(),
        });
    }
    let trusted = trusted_keys
        .iter()
        .find(|key| key.key_id == payload.signing_key_id)
        .ok_or_else(|| ManifestError::UnknownSigningKey(payload.signing_key_id.clone()))?;
    let sig_bytes = decode_hex_fixed::<64>(&manifest.signature_hex, "signature_hex")?;
    let transcript = canonical_transcript(payload);
    let verifier = UnparsedPublicKey::new(&ED25519, &trusted.public_key_bytes);
    verifier
        .verify(&transcript, &sig_bytes)
        .map_err(|_| ManifestError::InvalidSignature)
}

/// Verifies manifest issuance skew, validity span, and expiration relative to `now_unix_secs`.
///
/// # Errors
/// Returns [`ManifestError::ExpiredOrInvalidWindow`] when timestamps are invalid or expired.
pub const fn verify_manifest_window(
    manifest: &SignedReleaseManifest,
    now_unix_secs: u64,
) -> Result<(), ManifestError> {
    let payload = &manifest.payload;
    let max_issued = now_unix_secs.saturating_add(MAX_CLOCK_SKEW_SECS);
    let validity_span = payload
        .expires_at_unix_secs
        .saturating_sub(payload.issued_at_unix_secs);
    if payload.issued_at_unix_secs > payload.expires_at_unix_secs
        || payload.issued_at_unix_secs > max_issued
        || now_unix_secs > payload.expires_at_unix_secs
        || validity_span > MAX_MANIFEST_VALIDITY_SECS
    {
        return Err(ManifestError::ExpiredOrInvalidWindow {
            issued_at_unix_secs: payload.issued_at_unix_secs,
            expires_at_unix_secs: payload.expires_at_unix_secs,
            now_unix_secs,
        });
    }
    Ok(())
}

/// Verifies manifest structure, channel, platform, expiry window, and Ed25519 signature.
///
/// # Errors
/// Returns [`ManifestError`] when any structural, temporal, channel, platform, key, or signature
/// check fails.
pub fn verify_manifest(
    manifest: &SignedReleaseManifest,
    trusted_keys: &[TrustedSigningKey],
    expected_channel: UpdateChannel,
    expected_platform: &str,
    now_unix_secs: u64,
) -> Result<(), ManifestError> {
    verify_manifest_signature(manifest, trusted_keys, expected_channel, expected_platform)?;
    verify_manifest_window(manifest, now_unix_secs)
}

/// Checks whether `payload` is compatible with the installed supervisor version and runner protocol.
///
/// Returns an operator-facing explanation when a major increment, newer runner protocol, or higher
/// minimum supervisor version requires a fresh installer instead of an in-place slot swap.
///
/// # Errors
/// Returns a human-readable incompatibility reason when a fresh installer is required.
pub fn check_runner_compatibility(
    payload: &ReleaseManifestPayload,
    supervisor_version: ReleaseVersion,
    current_runner_protocol: u32,
) -> Result<(), String> {
    if payload.component == ComponentKind::Core
        && !supervisor_version.supports_in_place_upgrade_to(payload.version)
    {
        return Err(format!(
            "Update {} crosses major line {}.x; run the latest installer to upgrade keeppeek-supervisor.",
            payload.version, supervisor_version.major
        ));
    }
    if payload.runner_protocol_version > current_runner_protocol {
        return Err(format!(
            "Update requires supervisor runner protocol v{} (installed: v{}); run the latest installer to upgrade keeppeek-supervisor.",
            payload.runner_protocol_version, current_runner_protocol
        ));
    }
    if let Some(min_version) = payload.min_supervisor_version
        && supervisor_version < min_version
    {
        return Err(format!(
            "Update requires keeppeek-supervisor >= {min_version} (installed: {supervisor_version}); run the latest installer to upgrade keeppeek-supervisor."
        ));
    }
    Ok(())
}

/// Computes byte length and lowercase SHA-256 hex digest of `path` via streaming I/O.
///
/// # Errors
/// Returns [`ManifestError::Io`] on read failure, or [`ManifestError::InvalidBinarySize`].
/// Rejects empty files or files over [`MAX_BINARY_SIZE_BYTES`].
pub fn hash_binary_file(path: &Path) -> Result<(u64, String), ManifestError> {
    let mut file = File::open(path).map_err(ManifestError::Io)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; HASH_BUFFER_BYTES];
    let mut total_bytes: u64 = 0;

    loop {
        let read_count = file.read(&mut buffer).map_err(ManifestError::Io)?;
        if read_count == 0 {
            break;
        }
        total_bytes = total_bytes
            .checked_add(u64::try_from(read_count).unwrap_or(u64::MAX))
            .ok_or(ManifestError::InvalidBinarySize {
                size_bytes: u64::MAX,
            })?;
        if total_bytes > MAX_BINARY_SIZE_BYTES {
            return Err(ManifestError::InvalidBinarySize {
                size_bytes: total_bytes,
            });
        }
        hasher.update(&buffer[..read_count]);
    }
    if total_bytes == 0 {
        return Err(ManifestError::InvalidBinarySize { size_bytes: 0 });
    }
    let digest = hasher.finalize();
    Ok((total_bytes, encode_hex(&digest)))
}

/// Verifies a signed manifest and checks that `binary_path` matches its size and SHA-256 digest.
///
/// # Errors
/// Returns [`ManifestError`] when manifest or binary digest verification fails.
pub fn verify_manifest_and_file(
    manifest: &SignedReleaseManifest,
    binary_path: &Path,
    trusted_keys: &[TrustedSigningKey],
    expected_channel: UpdateChannel,
    expected_platform: &str,
    now_unix_secs: u64,
) -> Result<(), ManifestError> {
    verify_manifest(
        manifest,
        trusted_keys,
        expected_channel,
        expected_platform,
        now_unix_secs,
    )?;
    let (actual_bytes, actual_hex) = hash_binary_file(binary_path)?;
    if actual_bytes != manifest.payload.size_bytes {
        return Err(ManifestError::SizeMismatch {
            expected_bytes: manifest.payload.size_bytes,
            actual_bytes,
        });
    }
    if actual_hex != manifest.payload.sha256_hex {
        return Err(ManifestError::DigestMismatch {
            expected: manifest.payload.sha256_hex.clone(),
            actual: actual_hex,
        });
    }
    Ok(())
}

/// Decodes a 64-character hex Ed25519 public key into a 32-byte array.
///
/// # Errors
/// Returns [`ManifestError::InvalidHex`] if `hex_str` is not 64 hex characters.
pub fn decode_public_key_hex(hex_str: &str) -> Result<[u8; 32], ManifestError> {
    decode_hex_fixed::<32>(hex_str.trim(), "public_key_hex")
}

/// Decodes a 64-character hex Ed25519 private signing seed into a 32-byte array.
///
/// # Errors
/// Returns [`ManifestError::InvalidHex`] if `hex_str` is not 64 hex characters.
pub fn decode_seed_hex(hex_str: &str) -> Result<[u8; 32], ManifestError> {
    decode_hex_fixed::<32>(hex_str.trim(), "signing_seed_hex")
}

/// Encodes `bytes` as lowercase hexadecimal text.
#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

fn read_bounded_json_file(path: &Path) -> Result<Vec<u8>, ManifestError> {
    let file = File::open(path).map_err(ManifestError::Io)?;
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(ManifestError::Io)?;
    let read_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if read_len > MAX_MANIFEST_FILE_BYTES {
        return Err(ManifestError::ManifestTooLarge {
            size_bytes: read_len,
        });
    }
    Ok(bytes)
}

fn validate_payload_structure(payload: &ReleaseManifestPayload) -> Result<(), ManifestError> {
    if payload.schema_version != MANIFEST_SCHEMA_VERSION_V2 {
        return Err(ManifestError::UnsupportedSchemaVersion(
            payload.schema_version,
        ));
    }
    if payload.channel == UpdateChannel::Local {
        return Err(ManifestError::InvalidField {
            field: "channel",
            detail: "signed manifests must target `release` or `main`".to_owned(),
        });
    }
    if payload.channel == UpdateChannel::Main && payload.build_seq == 0 {
        return Err(ManifestError::InvalidField {
            field: "build_seq",
            detail: "`main` channel manifests require a positive build_seq".to_owned(),
        });
    }
    validate_commit_sha(&payload.commit_sha)?;
    if payload.storage_schema == 0 {
        return Err(ManifestError::InvalidField {
            field: "storage_schema",
            detail: "must be >= 1".to_owned(),
        });
    }
    if payload.runner_protocol_version == 0 {
        return Err(ManifestError::InvalidField {
            field: "runner_protocol_version",
            detail: "must be >= 1".to_owned(),
        });
    }
    validate_identifier("platform", &payload.platform, MAX_PLATFORM_BYTES)?;
    validate_safe_file_name(&payload.binary_name)?;
    validate_identifier("signing_key_id", &payload.signing_key_id, MAX_KEY_ID_BYTES)?;
    if payload.size_bytes == 0 || payload.size_bytes > MAX_BINARY_SIZE_BYTES {
        return Err(ManifestError::InvalidBinarySize {
            size_bytes: payload.size_bytes,
        });
    }
    validate_sha256_hex(&payload.sha256_hex)
}

fn validate_commit_sha(commit_sha: &str) -> Result<(), ManifestError> {
    if !(MIN_COMMIT_SHA_BYTES..=MAX_COMMIT_SHA_BYTES).contains(&commit_sha.len())
        || !commit_sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(ManifestError::InvalidField {
            field: "commit_sha",
            detail: "must be 7..=40 lowercase hexadecimal characters".to_owned(),
        });
    }
    Ok(())
}

fn validate_sha256_hex(hex: &str) -> Result<(), ManifestError> {
    let _ = decode_hex_fixed::<32>(hex, "sha256_hex")?;
    if hex.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return Err(ManifestError::InvalidField {
            field: "sha256_hex",
            detail: "digest must use lowercase hex".to_owned(),
        });
    }
    Ok(())
}

fn validate_identifier(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), ManifestError> {
    if value.is_empty() || value.len() > max_bytes {
        return Err(ManifestError::InvalidField {
            field,
            detail: format!("length must be between 1 and {max_bytes} bytes"),
        });
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(ManifestError::InvalidField {
            field,
            detail: "must contain only ASCII letters, digits, '-', '_', or '.'".to_owned(),
        });
    }
    Ok(())
}

fn validate_safe_file_name(name: &str) -> Result<(), ManifestError> {
    if name.is_empty() || name.len() > MAX_BINARY_NAME_BYTES {
        return Err(ManifestError::InvalidField {
            field: "binary_name",
            detail: format!("length must be between 1 and {MAX_BINARY_NAME_BYTES} bytes"),
        });
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(ManifestError::InvalidField {
            field: "binary_name",
            detail: "must be a single filename without path separators".to_owned(),
        });
    }
    validate_identifier("binary_name", name, MAX_BINARY_NAME_BYTES)
}

fn canonical_transcript(payload: &ReleaseManifestPayload) -> Vec<u8> {
    let mut transcript = Vec::with_capacity(320);
    transcript.extend_from_slice(MANIFEST_DOMAIN_SEPARATOR);
    push_field(&mut transcript, &payload.schema_version.to_string());
    push_field(&mut transcript, payload.channel.as_str());
    push_field(&mut transcript, payload.component.as_str());
    push_field(&mut transcript, &payload.version.to_string());
    push_field(&mut transcript, &payload.build_seq.to_string());
    push_field(&mut transcript, &payload.commit_sha);
    push_field(&mut transcript, &payload.storage_schema.to_string());
    push_field(
        &mut transcript,
        &payload.runner_protocol_version.to_string(),
    );
    push_field(
        &mut transcript,
        &payload
            .min_supervisor_version
            .map_or_else(String::new, |version| version.to_string()),
    );
    push_field(&mut transcript, &payload.platform);
    push_field(&mut transcript, &payload.binary_name);
    push_field(&mut transcript, &payload.sha256_hex);
    push_field(&mut transcript, &payload.size_bytes.to_string());
    push_field(&mut transcript, payload.schema_compatibility.as_str());
    push_field(&mut transcript, &payload.issued_at_unix_secs.to_string());
    push_field(&mut transcript, &payload.expires_at_unix_secs.to_string());
    push_field(&mut transcript, &payload.signing_key_id);
    transcript
}

fn push_field(buffer: &mut Vec<u8>, value: &str) {
    let length = u32::try_from(value.len()).expect("validated manifest field length fits u32");
    buffer.extend_from_slice(&length.to_be_bytes());
    buffer.extend_from_slice(value.as_bytes());
}

fn decode_hex_fixed<const N: usize>(
    hex_str: &str,
    field: &'static str,
) -> Result<[u8; N], ManifestError> {
    if hex_str.len() != N * 2 {
        return Err(ManifestError::InvalidHex { field });
    }
    let mut output = [0_u8; N];
    let bytes = hex_str.as_bytes();
    for index in 0..N {
        let high = hex_nibble(bytes[index * 2]).ok_or(ManifestError::InvalidHex { field })?;
        let low = hex_nibble(bytes[index * 2 + 1]).ok_or(ManifestError::InvalidHex { field })?;
        output[index] = (high << 4) | low;
    }
    Ok(output)
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload(
        channel: UpdateChannel,
        version: ReleaseVersion,
        key_id: &str,
    ) -> ReleaseManifestPayload {
        ReleaseManifestPayload {
            schema_version: MANIFEST_SCHEMA_VERSION_V2,
            channel,
            component: ComponentKind::Core,
            version,
            build_seq: u64::from(channel == UpdateChannel::Main) * 42,
            commit_sha: "0123456789abcdef".to_owned(),
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            min_supervisor_version: None,
            platform: current_platform(),
            binary_name: ComponentKind::Core.current_binary_file_name().to_owned(),
            sha256_hex: "ab".repeat(32),
            size_bytes: 1024,
            schema_compatibility: SchemaCompatibility::ExpandContract,
            issued_at_unix_secs: 1_750_000_000,
            expires_at_unix_secs: 1_760_000_000,
            signing_key_id: key_id.to_owned(),
        }
    }

    #[test]
    fn pinned_channel_keys_are_isolated_and_reject_wrong_keys_and_signatures() {
        let main_keys = pinned_keys_for_channel(UpdateChannel::Main);
        let release_keys = pinned_keys_for_channel(UpdateChannel::Release);
        assert_eq!(main_keys.len(), 1);
        assert_eq!(release_keys.len(), 1);
        assert_eq!(main_keys[0].key_id, "keeppeek-main-2026");
        assert_eq!(release_keys[0].key_id, "keeppeek-release-2026");
        assert_ne!(
            main_keys[0].public_key_bytes,
            release_keys[0].public_key_bytes
        );
        assert!(pinned_keys_for_channel(UpdateChannel::Local).is_empty());

        // Signing with an arbitrary seed under the pinned key ID must fail signature verification.
        let fake_seed = [0x11_u8; 32];
        let fake_main = sign_manifest(
            sample_payload(
                UpdateChannel::Main,
                ReleaseVersion::new(0, 1, 0),
                "keeppeek-main-2026",
            ),
            &fake_seed,
        )
        .unwrap();
        assert!(matches!(
            verify_manifest(
                &fake_main,
                &main_keys,
                UpdateChannel::Main,
                &current_platform(),
                1_750_000_000,
            ),
            Err(ManifestError::InvalidSignature)
        ));
        // Cross-channel key ID must fail with UnknownSigningKey on the opposite channel.
        let fake_release = sign_manifest(
            sample_payload(
                UpdateChannel::Release,
                ReleaseVersion::new(0, 1, 0),
                "keeppeek-main-2026",
            ),
            &fake_seed,
        )
        .unwrap();
        assert!(matches!(
            verify_manifest(
                &fake_release,
                &release_keys,
                UpdateChannel::Release,
                &current_platform(),
                1_750_000_000,
            ),
            Err(ManifestError::UnknownSigningKey(id)) if id == "keeppeek-main-2026"
        ));
    }

    #[test]
    fn runner_compatibility_and_signature_binding_enforce_fresh_installer_rules() {
        let seed = [0x33_u8; 32];
        let trusted = TrustedSigningKey {
            key_id: "synthetic-test-key".to_owned(),
            public_key_bytes: public_key_from_seed(&seed).unwrap(),
        };
        let supervisor = ReleaseVersion::new(0, 1, 0);

        let compatible = sample_payload(
            UpdateChannel::Main,
            ReleaseVersion::new(0, 2, 0),
            "synthetic-test-key",
        );
        assert!(
            check_runner_compatibility(&compatible, supervisor, CURRENT_RUNNER_PROTOCOL_VERSION)
                .is_ok()
        );

        let mut higher_proto = compatible.clone();
        higher_proto.runner_protocol_version = CURRENT_RUNNER_PROTOCOL_VERSION + 1;
        let proto_err =
            check_runner_compatibility(&higher_proto, supervisor, CURRENT_RUNNER_PROTOCOL_VERSION)
                .unwrap_err();
        assert!(proto_err.contains("runner protocol v2"));

        let mut higher_min_sup = compatible.clone();
        higher_min_sup.min_supervisor_version = Some(ReleaseVersion::new(0, 2, 0));
        let min_err = check_runner_compatibility(
            &higher_min_sup,
            supervisor,
            CURRENT_RUNNER_PROTOCOL_VERSION,
        )
        .unwrap_err();
        assert!(min_err.contains("keeppeek-supervisor >= 0.2.0"));

        let major_bump = sample_payload(
            UpdateChannel::Release,
            ReleaseVersion::new(1, 0, 0),
            "synthetic-test-key",
        );
        let major_err =
            check_runner_compatibility(&major_bump, supervisor, CURRENT_RUNNER_PROTOCOL_VERSION)
                .unwrap_err();
        assert!(major_err.contains("major line 0.x"));

        // Ed25519 signature binds runner_protocol_version and min_supervisor_version.
        let mut signed = sign_manifest(compatible, &seed).unwrap();
        verify_manifest(
            &signed,
            std::slice::from_ref(&trusted),
            UpdateChannel::Main,
            &current_platform(),
            1_750_000_000,
        )
        .unwrap();
        signed.payload.runner_protocol_version = 2;
        assert!(matches!(
            verify_manifest(
                &signed,
                std::slice::from_ref(&trusted),
                UpdateChannel::Main,
                &current_platform(),
                1_750_000_000,
            ),
            Err(ManifestError::InvalidSignature)
        ));

        // Legacy JSON omitting runner_protocol_version and min_supervisor_version defaults safely.
        let legacy_json = serde_json::json!({
            "schema_version": MANIFEST_SCHEMA_VERSION_V2,
            "channel": "release",
            "component": "keeppeek",
            "version": "0.1.0",
            "build_seq": 0,
            "commit_sha": "0123456789abcdef",
            "storage_schema": DEFAULT_STORAGE_SCHEMA,
            "platform": current_platform(),
            "binary_name": ComponentKind::Core.current_binary_file_name(),
            "sha256_hex": "ab".repeat(32),
            "size_bytes": 1024,
            "schema_compatibility": "expand_contract",
            "issued_at_unix_secs": 1_750_000_000_u64,
            "expires_at_unix_secs": 1_760_000_000_u64,
            "signing_key_id": "synthetic-test-key"
        });
        let parsed: ReleaseManifestPayload = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(parsed.runner_protocol_version, 1);
        assert_eq!(parsed.min_supervisor_version, None);
    }
}
