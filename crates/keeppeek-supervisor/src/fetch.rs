//! SSRF-hardened GitHub Releases fetcher for `release` and `main` (`master`) channels.
//!
//! Uses workspace `ureq` with `max_redirects(0)` and manually validates up to 3 redirect hops
//! against an exact HTTPS port-443 GitHub host allowlist (`api.github.com`, `github.com`,
//! `objects.githubusercontent.com`, `release-assets.githubusercontent.com`).
//! Fetches and verifies manifests (<= 64 KiB) before streaming binaries into a temporary staging
//! file on the supervisor root volume with exact byte-length and SHA-256 checks.

use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;
use url::{Host, Url};

use crate::acl::create_private_dir_all;
use crate::manifest::{
    CURRENT_RUNNER_PROTOCOL_VERSION, ComponentKind, MAX_BINARY_SIZE_BYTES, MAX_MANIFEST_FILE_BYTES,
    ManifestError, SignedReleaseManifest, TrustedSigningKey, check_runner_compatibility,
    encode_hex, pinned_keys_for_channel, verify_manifest,
};
use crate::slots::{
    CachedUpdateCheck, SlotError, SlotStore, StageOptions, StageOutcome, UnsignedMainStageOptions,
};
use crate::version::{ReleaseVersion, SlotId, UpdateChannel, current_supervisor_version};

/// Default GitHub repository owner for core `keeppeek` releases.
pub const DEFAULT_CORE_REPO_OWNER: &str = "xnorpx";

/// Default GitHub repository name for core `keeppeek` releases.
pub const DEFAULT_CORE_REPO_NAME: &str = "keeppeek";

/// Rolling prerelease tag published by `.github/workflows/release.yml` for `main`.
pub const MAIN_PRERELEASE_TAG: &str = "master";

/// Maximum manual redirect hops followed per HTTP request.
pub const MAX_REDIRECT_HOPS: usize = 3;

/// Maximum GitHub Releases API JSON response size (512 KiB).
pub const MAX_RELEASE_API_JSON_BYTES: u64 = 512 * 1024;

/// Maximum `.sha256` sidecar file size (4 KiB).
pub const MAX_SHA256_FILE_BYTES: u64 = 4 * 1024;

const CONNECT_TIMEOUT_SECS: u64 = 10;
const IDLE_RECV_TIMEOUT_SECS: u64 = 30;
const DOWNLOAD_TOTAL_DEADLINE_SECS: u64 = 15 * 60;
const STREAM_BUFFER_BYTES: usize = 64 * 1024;
const ALLOWED_GITHUB_HOSTS: [&str; 4] = [
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

static DOWNLOAD_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

const _: () = {
    assert!(MAX_REDIRECT_HOPS == 3);
    assert!(MAX_RELEASE_API_JSON_BYTES >= MAX_MANIFEST_FILE_BYTES);
    assert!(STREAM_BUFFER_BYTES > 0);
};

/// Identifies a GitHub `<owner>/<repo>` release feed for one supervised component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentReleaseSource {
    /// GitHub repository owner (ASCII alphanumeric, `-`, `_`, `.`).
    pub owner: String,
    /// GitHub repository name (ASCII alphanumeric, `-`, `_`, `.`).
    pub repo: String,
}

impl ComponentReleaseSource {
    /// Returns the default official GitHub repository for `keeppeek` core.
    #[must_use]
    pub fn keeppeek_core() -> Self {
        Self {
            owner: DEFAULT_CORE_REPO_OWNER.to_owned(),
            repo: DEFAULT_CORE_REPO_NAME.to_owned(),
        }
    }

    /// Parses an `owner/repo` string after checking GitHub identifier characters.
    ///
    /// # Errors
    /// Returns [`FetchError::InvalidRepository`] if the input is malformed.
    pub fn parse_owner_repo(input: &str) -> Result<Self, FetchError> {
        let Some((owner, repo)) = input.trim().split_once('/') else {
            return Err(FetchError::InvalidRepository(input.to_owned()));
        };
        if !is_valid_repo_segment(owner) || !is_valid_repo_segment(repo) {
            return Err(FetchError::InvalidRepository(input.to_owned()));
        }
        Ok(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
        })
    }
}

/// Discovery summary returned by [`check_remote_channel`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelCheckReport {
    /// Component inspected.
    pub component: ComponentKind,
    /// Channel inspected (`release` or `main`).
    pub channel: UpdateChannel,
    /// Installed supervisor version used for same-major compatibility checks.
    pub supervisor_version: ReleaseVersion,
    /// True when the GitHub API returned HTTP 304 Not Modified for the cached ETag.
    pub not_modified: bool,
    /// Latest release tag eligible for in-place update on the current major line, if found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible_tag: Option<String>,
    /// Semantic version of `compatible_tag`, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible_version: Option<ReleaseVersion>,
    /// Verified CI build sequence (`Some(run_number)` on `main`), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible_build_seq: Option<u64>,
    /// Verified git commit SHA from the signed manifest, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible_commit_sha: Option<String>,
    /// Verified executable SHA-256 hex digest from the signed manifest, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible_sha256_hex: Option<String>,
    /// True when the release includes a valid Ed25519-signed Manifest v2 for the host platform.
    pub signed_manifest_available: bool,
    /// True when a standalone binary and `.sha256` sidecar exist for the current host platform.
    pub standalone_binary_available: bool,
    /// Highest newer major version observed on GitHub Releases (requires fresh install).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_major_available: Option<ReleaseVersion>,
    /// True when upgrading requires a fresh supervisor install instead of an in-place swap.
    pub requires_fresh_install: bool,
    /// Operator-facing explanation when a fresh installer is required, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breaking_runner_reason: Option<String>,
    /// Platform installer download URL or release HTML URL when a fresh install is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer_url: Option<String>,
    /// Manifest asset download URL for the current host platform, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_asset_url: Option<String>,
    /// Standalone binary download URL for the current host platform, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_asset_url: Option<String>,
    /// SHA-256 sidecar download URL for the current host platform, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256_asset_url: Option<String>,
    /// Updated ETag header returned by GitHub, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

impl ChannelCheckReport {
    /// Converts this discovery report into a persisted [`CachedUpdateCheck`] using the compiled
    /// [`CURRENT_RUNNER_PROTOCOL_VERSION`].
    #[must_use]
    pub fn to_cached_check(&self, checked_at_unix_secs: u64) -> CachedUpdateCheck {
        self.to_cached_check_with_runner_protocol(
            checked_at_unix_secs,
            CURRENT_RUNNER_PROTOCOL_VERSION,
        )
    }

    /// Converts this discovery report into a persisted [`CachedUpdateCheck`] tagged with the
    /// exact `runner_protocol_version` that evaluated compatibility.
    #[must_use]
    pub fn to_cached_check_with_runner_protocol(
        &self,
        checked_at_unix_secs: u64,
        runner_protocol_version: u32,
    ) -> CachedUpdateCheck {
        CachedUpdateCheck {
            channel: self.channel,
            checked_at_unix_secs,
            remote_tag: self.compatible_tag.clone(),
            remote_version: self.compatible_version,
            remote_build_seq: self.compatible_build_seq,
            remote_commit_sha: self.compatible_commit_sha.clone(),
            remote_sha256_hex: self.compatible_sha256_hex.clone(),
            signed_manifest_available: self.signed_manifest_available,
            standalone_binary_available: self.standalone_binary_available,
            requires_fresh_install: self.requires_fresh_install,
            breaking_runner_reason: self.breaking_runner_reason.clone(),
            installer_url: self.installer_url.clone(),
            newer_major_version: self.newer_major_available,
            checked_supervisor_version: Some(self.supervisor_version),
            checked_runner_protocol: Some(runner_protocol_version),
        }
    }
}

/// Options controlling remote channel discovery and manifest verification.
#[derive(Debug, Clone)]
pub struct ChannelCheckOptions {
    /// Component to inspect.
    pub component: ComponentKind,
    /// Remote channel to inspect (`release` or `main`).
    pub channel: UpdateChannel,
    /// GitHub repository source for the component.
    pub source: ComponentReleaseSource,
    /// Target `<os>-<arch>` platform string.
    pub platform: String,
    /// Installed supervisor semantic version used for compatibility checks.
    pub supervisor_version: ReleaseVersion,
    /// Supported runner/supervisor contract revision used for compatibility checks.
    pub runner_protocol_version: u32,
    /// Trusted Ed25519 keys used to verify published manifests.
    pub trusted_keys: Vec<TrustedSigningKey>,
    /// Whole-second Unix timestamp used for expiry validation and cache metadata.
    pub now_unix_secs: u64,
}

/// Normalized HTTP response returned by a [`ReleaseTransport`].
pub struct TransportResponse {
    /// HTTP status code (for example `200`, `304`, or `404`).
    pub status: u16,
    /// Optional `ETag` response header.
    pub etag: Option<String>,
    /// Optional `Content-Length` header value in bytes.
    pub content_length: Option<u64>,
    /// Streaming response body reader.
    pub body: Box<dyn Read + Send>,
}

impl fmt::Debug for TransportResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TransportResponse")
            .field("status", &self.status)
            .field("etag", &self.etag)
            .field("content_length", &self.content_length)
            .finish_non_exhaustive()
    }
}

/// Abstract HTTP transport used by the release fetcher.
///
/// Production code always uses the built-in GitHub HTTPS transport enforcing
/// [`validate_github_download_url`] and bounded manual redirects.
pub trait ReleaseTransport: Send + Sync {
    /// Returns the base URL for GitHub Releases API requests.
    fn api_base(&self) -> &str;

    /// Performs a bounded GET request, following redirects according to transport policy.
    ///
    /// # Errors
    /// Returns [`FetchError`] on disallowed URLs, redirect loops, or transport failures.
    fn get(
        &self,
        url: &str,
        accept: &str,
        if_none_match: Option<&str>,
    ) -> Result<TransportResponse, FetchError>;
}

/// Options controlling remote channel download and staging.
#[derive(Debug, Clone)]
pub struct RemoteUpdateOptions {
    /// Target component (`core` or `vision`).
    pub component: ComponentKind,
    /// Target remote channel (`release` or `main`).
    pub channel: UpdateChannel,
    /// GitHub repository source for the component.
    pub source: ComponentReleaseSource,
    /// Target `<os>-<arch>` platform string.
    pub platform: String,
    /// Installed supervisor semantic version used for major-line compatibility checks.
    pub supervisor_version: ReleaseVersion,
    /// Supported runner/supervisor contract revision enforced against the manifest.
    pub runner_protocol_version: u32,
    /// Trusted Ed25519 keys for signature verification.
    pub trusted_keys: Vec<TrustedSigningKey>,
    /// Permits staging an unsigned standalone `main` binary verified via `.sha256` sidecar.
    ///
    /// Ignored and rejected on the `release` channel, which always requires Ed25519 signatures.
    pub allow_unsigned_sha256: bool,
    /// Permits staging manifests declaring breaking or higher storage schemas.
    pub allow_breaking: bool,
    /// Whole-second Unix timestamp used for expiry validation and ETag cache metadata.
    pub now_unix_secs: u64,
    /// Maximum boot attempts allowed for the staged slot during probation.
    pub max_boot_attempts: u32,
}

/// Result returned after downloading, verifying, and staging a remote release or `main` build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUpdateOutcome {
    /// Discovery report from GitHub Releases.
    pub check: ChannelCheckReport,
    /// Slot staging result (`None` on HTTP 304 Not Modified).
    pub staged: Option<StageOutcome>,
}

/// Errors produced while querying, validating, downloading, or staging remote releases.
#[derive(Debug)]
pub enum FetchError {
    /// Remote GitHub fetcher does not support the `local` channel.
    UnsupportedRemoteChannel(UpdateChannel),
    /// Remote repository source was invalid or not configured (for example `keeppeek-vision`).
    InvalidRepository(String),
    /// A URL or redirect target failed the strict HTTPS GitHub host allowlist.
    DisallowedUrl { url: String, detail: String },
    /// Exceeded [`MAX_REDIRECT_HOPS`] redirects.
    TooManyRedirects { url: String },
    /// Network transport or TLS error.
    Transport(String),
    /// Unexpected HTTP response status.
    HttpStatus { url: String, status: u16 },
    /// Response body exceeded its configured byte limit.
    ResponseTooLarge { url: String, max_bytes: u64 },
    /// Declared `Content-Length` did not match manifest `size_bytes`.
    ContentLengthMismatch { expected: u64, actual: u64 },
    /// GitHub API JSON or `.sha256` sidecar parsing failed.
    InvalidResponse(String),
    /// No compatible release or host platform asset exists on the release feed.
    AssetNotFound { detail: String },
    /// Only a higher major release exists. Upgrading requires a fresh supervisor install.
    MajorUpgradeRequiresFreshInstall {
        current_major: u32,
        newer_major: ReleaseVersion,
    },
    /// Release requires a newer supervisor runner protocol or supervisor version via fresh installer.
    RunnerUpgradeRequiresFreshInstall { detail: String },
    /// Remote download was cancelled cleanly because the supervisor is stopping.
    Cancelled,
    /// Signed manifest is missing on `release` (or on `main` without `--allow-unsigned-sha256`).
    UnsignedReleaseRejected { channel: UpdateChannel },
    /// Manifest cryptographic verification failed before binary download.
    Manifest(ManifestError),
    /// Slot staging or state persistence failed.
    Slot(SlotError),
    /// Local temporary file I/O failed.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl fmt::Display for FetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedRemoteChannel(channel) => {
                write!(
                    formatter,
                    "channel `{channel}` is not a remote GitHub channel"
                )
            }
            Self::InvalidRepository(detail) => {
                write!(
                    formatter,
                    "invalid or unconfigured GitHub release repository `{detail}`"
                )
            }
            Self::DisallowedUrl { url, detail } => {
                write!(
                    formatter,
                    "blocked disallowed download URL `{url}`: {detail}"
                )
            }
            Self::TooManyRedirects { url } => {
                write!(
                    formatter,
                    "exceeded {MAX_REDIRECT_HOPS} redirects fetching `{url}`"
                )
            }
            Self::Transport(detail) => write!(formatter, "HTTP transport failure: {detail}"),
            Self::HttpStatus { url, status } => {
                write!(formatter, "unexpected HTTP {status} from `{url}`")
            }
            Self::ResponseTooLarge { url, max_bytes } => {
                write!(
                    formatter,
                    "response from `{url}` exceeded {max_bytes} bytes"
                )
            }
            Self::ContentLengthMismatch { expected, actual } => write!(
                formatter,
                "remote Content-Length {actual} bytes does not match expected {expected} bytes"
            ),
            Self::InvalidResponse(detail) => {
                write!(formatter, "invalid remote release metadata: {detail}")
            }
            Self::AssetNotFound { detail } => {
                write!(formatter, "release asset not found: {detail}")
            }
            Self::MajorUpgradeRequiresFreshInstall {
                current_major,
                newer_major,
            } => write!(
                formatter,
                "latest release {newer_major} crosses major line {current_major}.x; install {newer_major} via a fresh install to upgrade keeppeek-supervisor"
            ),
            Self::RunnerUpgradeRequiresFreshInstall { detail } => formatter.write_str(detail),
            Self::Cancelled => formatter.write_str("remote update cancelled during shutdown"),
            Self::UnsignedReleaseRejected { channel } => write!(
                formatter,
                "channel `{channel}` requires a signed Manifest v2 asset (no valid signed manifest was published)"
            ),
            Self::Manifest(error) => error.fmt(formatter),
            Self::Slot(error) => error.fmt(formatter),
            Self::Io { path, source } => {
                write!(
                    formatter,
                    "download I/O failed at {}: {source}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for FetchError {}

impl From<ManifestError> for FetchError {
    fn from(error: ManifestError) -> Self {
        Self::Manifest(error)
    }
}

impl From<SlotError> for FetchError {
    fn from(error: SlotError) -> Self {
        Self::Slot(error)
    }
}

/// Validates that `raw_url` uses HTTPS on port 443 with no userinfo, no IP literals, and a host
/// on the GitHub release allowlist.
///
/// # Errors
/// Returns [`FetchError::DisallowedUrl`] on any policy violation.
pub fn validate_github_download_url(raw_url: &str) -> Result<Url, FetchError> {
    let parsed = Url::parse(raw_url).map_err(|error| FetchError::DisallowedUrl {
        url: raw_url.to_owned(),
        detail: error.to_string(),
    })?;
    if parsed.scheme() != "https" {
        return Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            detail: "only https:// URLs are permitted".to_owned(),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            detail: "URLs containing credentials are forbidden".to_owned(),
        });
    }
    if let Some(port) = parsed.port()
        && port != 443
    {
        return Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            detail: format!("non-standard port {port} is forbidden"),
        });
    }
    let Some(Host::Domain(domain)) = parsed.host() else {
        return Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            detail: "IP literal hosts are forbidden".to_owned(),
        });
    };
    let lower = domain.to_ascii_lowercase();
    if !ALLOWED_GITHUB_HOSTS.contains(&lower.as_str()) {
        return Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            detail: format!("host `{lower}` is not on the GitHub download allowlist"),
        });
    }
    Ok(parsed)
}

/// Queries GitHub Releases for `channel`, verifies any published Manifest v2, and persists cache
/// metadata.
///
/// # Errors
/// Returns [`FetchError`] on transport, allowlist, or metadata parse failures.
pub fn check_remote_channel(
    store: &SlotStore,
    component: ComponentKind,
    channel: UpdateChannel,
    source: &ComponentReleaseSource,
    platform: &str,
    supervisor_version: ReleaseVersion,
    now_unix_secs: u64,
) -> Result<ChannelCheckReport, FetchError> {
    let client = HttpClient::github_production();
    let options = ChannelCheckOptions {
        component,
        channel,
        source: source.clone(),
        platform: platform.to_owned(),
        supervisor_version,
        runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
        trusted_keys: pinned_keys_for_channel(channel),
        now_unix_secs,
    };
    check_remote_channel_with_transport(&client, store, &options)
}

/// Queries a remote release feed using `transport` and explicit verification policy in `options`.
///
/// Reuses cached ETag and verified manifest metadata on HTTP 304 Not Modified and persists updated
/// metadata into `store`.
///
/// # Errors
/// Returns [`FetchError`] on transport, allowlist, or metadata parse failures.
pub fn check_remote_channel_with_transport(
    transport: &dyn ReleaseTransport,
    store: &SlotStore,
    options: &ChannelCheckOptions,
) -> Result<ChannelCheckReport, FetchError> {
    let state = store.load_state()?;
    let fetch_cache = &state.component(options.component).fetch_cache;
    let cached_check = fetch_cache.cached_check_for(options.channel).cloned();
    // Only reuse `If-None-Match` when cached manifest metadata exists, does not flag a fresh
    // install, and was evaluated by the exact same supervisor version and runner protocol revision
    // so an installer upgrade never gets stuck on a stale HTTP 304 `requires_fresh_install`.
    let can_reuse_etag = cached_check.as_ref().is_some_and(|cached| {
        !cached.requires_fresh_install
            && cached.checked_supervisor_version == Some(options.supervisor_version)
            && cached.checked_runner_protocol == Some(options.runner_protocol_version)
    });
    let cached_etag = can_reuse_etag
        .then(|| fetch_cache.etag_for(options.channel))
        .flatten()
        .map(str::to_owned);
    let (report, _) = inspect_remote_channel(
        transport,
        options,
        cached_etag.as_deref(),
        cached_check.as_ref(),
    )?;
    let cached = report.to_cached_check_with_runner_protocol(
        options.now_unix_secs,
        options.runner_protocol_version,
    );
    let _ = store.record_fetch_check_result(
        options.component,
        options.channel,
        report.etag.clone(),
        cached,
    );
    Ok(report)
}

/// Checks `channel`, verifies the manifest before downloading, and stages the binary into `store`.
///
/// # Errors
/// Returns [`FetchError`] on network, allowlist, signature, digest, runner compatibility, or
/// staging failure.
pub fn fetch_and_stage_remote(
    store: &SlotStore,
    options: &RemoteUpdateOptions,
) -> Result<RemoteUpdateOutcome, FetchError> {
    let client = HttpClient::github_production();
    fetch_and_stage_with_transport(&client, store, options, None)
}

/// Checks `channel`, verifies the manifest before downloading, and stages the binary using
/// `transport` with optional cooperative cancellation.
///
/// # Errors
/// Returns [`FetchError`] on network, allowlist, signature, digest, runner compatibility,
/// cancellation, or staging failure.
pub fn fetch_and_stage_with_transport(
    transport: &dyn ReleaseTransport,
    store: &SlotStore,
    options: &RemoteUpdateOptions,
    cancel: Option<&AtomicBool>,
) -> Result<RemoteUpdateOutcome, FetchError> {
    if is_cancelled(cancel) {
        return Err(FetchError::Cancelled);
    }
    let check_options = ChannelCheckOptions {
        component: options.component,
        channel: options.channel,
        source: options.source.clone(),
        platform: options.platform.clone(),
        supervisor_version: options.supervisor_version,
        runner_protocol_version: options.runner_protocol_version,
        trusted_keys: options.trusted_keys.clone(),
        now_unix_secs: options.now_unix_secs,
    };
    // Fetch the live feed without `If-None-Match` so prior `check` calls or failed downloads never
    // mask an unstaged release behind HTTP 304.
    let (check, manifest_outcome) = inspect_remote_channel(transport, &check_options, None, None)?;
    if check.compatible_tag.is_none() {
        if let Some(newer_major) = check.newer_major_available {
            let _ = store.record_fetch_check_result(
                options.component,
                options.channel,
                check.etag.clone(),
                check.to_cached_check_with_runner_protocol(
                    options.now_unix_secs,
                    options.runner_protocol_version,
                ),
            );
            return Err(FetchError::MajorUpgradeRequiresFreshInstall {
                current_major: options.supervisor_version.major,
                newer_major,
            });
        }
        let _ = store.record_fetch_check_result(
            options.component,
            options.channel,
            check.etag.clone(),
            check.to_cached_check_with_runner_protocol(
                options.now_unix_secs,
                options.runner_protocol_version,
            ),
        );
        return Err(FetchError::AssetNotFound {
            detail: format!("no published `{}` release found", options.channel),
        });
    }

    let binary_url =
        check
            .binary_asset_url
            .as_deref()
            .ok_or_else(|| FetchError::AssetNotFound {
                detail: format!(
                    "no standalone `{}` binary published for platform `{}`",
                    options.component, options.platform
                ),
            })?;

    match manifest_outcome {
        ManifestInspectOutcome::Verified(manifest) => {
            let staged = stage_verified_signed_release(
                transport, store, options, *manifest, binary_url, cancel,
            )?;
            let _ = store.record_fetch_check_result(
                options.component,
                options.channel,
                check.etag.clone(),
                check.to_cached_check_with_runner_protocol(
                    options.now_unix_secs,
                    options.runner_protocol_version,
                ),
            );
            return Ok(RemoteUpdateOutcome {
                check,
                staged: Some(staged),
            });
        }
        ManifestInspectOutcome::Failed(error) => {
            let _ = store.record_fetch_check_result(
                options.component,
                options.channel,
                check.etag.clone(),
                check.to_cached_check_with_runner_protocol(
                    options.now_unix_secs,
                    options.runner_protocol_version,
                ),
            );
            return Err(error);
        }
        ManifestInspectOutcome::Missing => {}
    }

    if options.channel == UpdateChannel::Release || !options.allow_unsigned_sha256 {
        return Err(FetchError::UnsignedReleaseRejected {
            channel: options.channel,
        });
    }
    let sha256_url =
        check
            .sha256_asset_url
            .as_deref()
            .ok_or_else(|| FetchError::AssetNotFound {
                detail: format!(
                    "missing .sha256 sidecar for unsigned `{}` download on `{}`",
                    options.channel, options.platform
                ),
            })?;
    let staged =
        fetch_and_stage_unsigned_main(transport, store, options, binary_url, sha256_url, cancel)?;
    let _ = store.record_fetch_check_result(
        options.component,
        options.channel,
        check.etag.clone(),
        check.to_cached_check_with_runner_protocol(
            options.now_unix_secs,
            options.runner_protocol_version,
        ),
    );
    Ok(RemoteUpdateOutcome {
        check,
        staged: Some(staged),
    })
}

/// Returns true when the running build already matches or supersedes `report`.
///
/// Always returns `false` when `report.requires_fresh_install` is true so operators see the
/// fresh-installer requirement.
#[must_use]
pub fn is_running_build_up_to_date(
    running_version: ReleaseVersion,
    running_build_seq: Option<u64>,
    running_commit_sha: Option<&str>,
    running_sha256_hex: Option<&str>,
    report: &ChannelCheckReport,
) -> bool {
    compare_build_up_to_date(
        RunningBuildIdentity {
            version: running_version,
            build_seq: running_build_seq,
            commit_sha: running_commit_sha,
            sha256_hex: running_sha256_hex,
        },
        RemoteBuildSummary {
            channel: report.channel,
            requires_fresh_install: report.requires_fresh_install,
            not_modified: report.not_modified,
            compatible_tag_present: report.compatible_tag.is_some(),
            compatible_version: report.compatible_version,
            compatible_build_seq: report.compatible_build_seq,
            compatible_commit_sha: report.compatible_commit_sha.as_deref(),
            compatible_sha256_hex: report.compatible_sha256_hex.as_deref(),
            signed_manifest_available: report.signed_manifest_available,
            standalone_binary_available: report.standalone_binary_available,
        },
    )
}

/// Returns true when the running build matches or supersedes a persisted [`CachedUpdateCheck`].
#[must_use]
pub fn is_cached_check_up_to_date(
    running_version: ReleaseVersion,
    running_build_seq: Option<u64>,
    running_commit_sha: Option<&str>,
    running_sha256_hex: Option<&str>,
    cached: &CachedUpdateCheck,
) -> bool {
    compare_build_up_to_date(
        RunningBuildIdentity {
            version: running_version,
            build_seq: running_build_seq,
            commit_sha: running_commit_sha,
            sha256_hex: running_sha256_hex,
        },
        RemoteBuildSummary {
            channel: cached.channel,
            requires_fresh_install: cached.requires_fresh_install,
            not_modified: false,
            compatible_tag_present: cached.remote_tag.is_some(),
            compatible_version: cached.remote_version,
            compatible_build_seq: cached.remote_build_seq,
            compatible_commit_sha: cached.remote_commit_sha.as_deref(),
            compatible_sha256_hex: cached.remote_sha256_hex.as_deref(),
            signed_manifest_available: cached.signed_manifest_available,
            standalone_binary_available: cached.standalone_binary_available,
        },
    )
}

struct RunningBuildIdentity<'a> {
    version: ReleaseVersion,
    build_seq: Option<u64>,
    commit_sha: Option<&'a str>,
    sha256_hex: Option<&'a str>,
}

struct RemoteBuildSummary<'a> {
    channel: UpdateChannel,
    requires_fresh_install: bool,
    not_modified: bool,
    compatible_tag_present: bool,
    compatible_version: Option<ReleaseVersion>,
    compatible_build_seq: Option<u64>,
    compatible_commit_sha: Option<&'a str>,
    compatible_sha256_hex: Option<&'a str>,
    signed_manifest_available: bool,
    standalone_binary_available: bool,
}

fn compare_build_up_to_date(
    running: RunningBuildIdentity<'_>,
    remote: RemoteBuildSummary<'_>,
) -> bool {
    if remote.requires_fresh_install {
        return false;
    }
    match remote.channel {
        UpdateChannel::Local => true,
        UpdateChannel::Main => compare_main_build_up_to_date(running, remote),
        UpdateChannel::Release => compare_release_build_up_to_date(running, remote),
    }
}

fn compare_main_build_up_to_date(
    running: RunningBuildIdentity<'_>,
    remote: RemoteBuildSummary<'_>,
) -> bool {
    if !remote.compatible_tag_present {
        return true;
    }
    if remote.compatible_sha256_hex.is_none()
        && remote.compatible_commit_sha.is_none()
        && remote.compatible_build_seq.is_none()
    {
        if !remote.signed_manifest_available && !remote.standalone_binary_available {
            return true;
        }
        return remote.not_modified;
    }
    if let (Some(run_sha), Some(rem_sha)) = (
        normalize_hex_digest(running.sha256_hex),
        normalize_hex_digest(remote.compatible_sha256_hex),
    ) {
        return hex_prefix_or_exact_match(&run_sha, &rem_sha);
    }
    if let (Some(run_commit), Some(rem_commit)) = (
        normalize_commit_sha(running.commit_sha),
        normalize_commit_sha(remote.compatible_commit_sha),
    ) {
        return hex_prefix_or_exact_match(&run_commit, &rem_commit);
    }
    if let (Some(run_seq), Some(rem_seq)) = (running.build_seq, remote.compatible_build_seq) {
        return run_seq >= rem_seq;
    }
    false
}

fn compare_release_build_up_to_date(
    running: RunningBuildIdentity<'_>,
    remote: RemoteBuildSummary<'_>,
) -> bool {
    let Some(remote_version) = remote.compatible_version else {
        return true;
    };
    if running.version > remote_version {
        return true;
    }
    if running.version < remote_version {
        return false;
    }
    if let (Some(run_sha), Some(rem_sha)) = (
        normalize_hex_digest(running.sha256_hex),
        normalize_hex_digest(remote.compatible_sha256_hex),
    ) {
        return hex_prefix_or_exact_match(&run_sha, &rem_sha);
    }
    if let (Some(run_commit), Some(rem_commit)) = (
        normalize_commit_sha(running.commit_sha),
        normalize_commit_sha(remote.compatible_commit_sha),
    ) {
        return hex_prefix_or_exact_match(&run_commit, &rem_commit);
    }
    true
}

fn normalize_hex_digest(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    if trimmed.len() < 16 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(trimmed)
}

fn normalize_commit_sha(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim().to_ascii_lowercase();
    if trimmed.len() < 7 || trimmed == "unknown" || !trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    Some(trimmed)
}

fn hex_prefix_or_exact_match(left: &str, right: &str) -> bool {
    if left.len() <= right.len() {
        right.starts_with(left)
    } else {
        left.starts_with(right)
    }
}

/// Internal HTTP transport supporting strict production GitHub allowlisting and loopback mock tests.
#[derive(Debug, Clone)]
pub(crate) struct HttpClient {
    api_base: String,
    allow_loopback_http_for_tests: bool,
}

impl HttpClient {
    pub(crate) fn github_production() -> Self {
        Self {
            api_base: "https://api.github.com".to_owned(),
            allow_loopback_http_for_tests: false,
        }
    }

    #[cfg(test)]
    pub(crate) const fn for_loopback_test(api_base: String) -> Self {
        Self {
            api_base,
            allow_loopback_http_for_tests: true,
        }
    }

    fn validate_url(&self, raw_url: &str) -> Result<Url, FetchError> {
        if self.allow_loopback_http_for_tests {
            let parsed = Url::parse(raw_url).map_err(|error| FetchError::DisallowedUrl {
                url: raw_url.to_owned(),
                detail: error.to_string(),
            })?;
            if parsed.scheme() == "http"
                && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost"))
            {
                return Ok(parsed);
            }
        }
        validate_github_download_url(raw_url)
    }

    fn build_agent() -> ureq::Agent {
        ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_connect(Some(Duration::from_secs(CONNECT_TIMEOUT_SECS)))
                .timeout_per_read(Some(Duration::from_secs(IDLE_RECV_TIMEOUT_SECS)))
                .timeout_global(Some(Duration::from_secs(DOWNLOAD_TOTAL_DEADLINE_SECS)))
                .max_redirects(0)
                .http_status_as_error(false)
                .tls_config(
                    ureq::tls::TlsConfig::builder()
                        .provider(ureq::tls::TlsProvider::NativeTls)
                        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                        .build(),
                )
                .build(),
        )
    }

    fn get_with_manual_redirects(
        &self,
        initial_url: &str,
        accept: &str,
        if_none_match: Option<&str>,
    ) -> Result<TransportResponse, FetchError> {
        let agent = Self::build_agent();
        let mut current = self.validate_url(initial_url)?;
        let user_agent = format!("keeppeek-supervisor/{}", current_supervisor_version());

        for hop in 0..=MAX_REDIRECT_HOPS {
            let mut request = agent
                .get(current.as_str())
                .header("Accept", accept)
                .header("User-Agent", &user_agent);
            if hop == 0
                && let Some(etag) = if_none_match
            {
                request = request.header("If-None-Match", etag);
            }
            let response = request
                .call()
                .map_err(|error| FetchError::Transport(error.to_string()))?;
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_REDIRECT_HOPS {
                    return Err(FetchError::TooManyRedirects {
                        url: initial_url.to_owned(),
                    });
                }
                let Some(location) = response
                    .headers()
                    .get("location")
                    .and_then(|value| value.to_str().ok())
                else {
                    return Err(FetchError::InvalidResponse(format!(
                        "HTTP {status} redirect missing Location header"
                    )));
                };
                let next = current
                    .join(location)
                    .map_err(|error| FetchError::DisallowedUrl {
                        url: location.to_owned(),
                        detail: error.to_string(),
                    })?;
                current = self.validate_url(next.as_str())?;
                continue;
            }
            let etag = response
                .headers()
                .get("etag")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let content_length = response
                .headers()
                .get("content-length")
                .and_then(|value| value.to_str().ok())
                .and_then(|raw| raw.parse::<u64>().ok());
            return Ok(TransportResponse {
                status,
                etag,
                content_length,
                body: Box::new(response.into_body().into_reader()),
            });
        }
        Err(FetchError::TooManyRedirects {
            url: initial_url.to_owned(),
        })
    }
}

impl ReleaseTransport for HttpClient {
    fn api_base(&self) -> &str {
        &self.api_base
    }

    fn get(
        &self,
        url: &str,
        accept: &str,
        if_none_match: Option<&str>,
    ) -> Result<TransportResponse, FetchError> {
        self.get_with_manual_redirects(url, accept, if_none_match)
    }
}

fn get_bounded_bytes(
    transport: &dyn ReleaseTransport,
    url: &str,
    accept: &str,
    if_none_match: Option<&str>,
    max_bytes: u64,
) -> Result<(u16, Option<String>, Vec<u8>), FetchError> {
    let response = transport.get(url, accept, if_none_match)?;
    if response.status == 304 {
        return Ok((304, response.etag, Vec::new()));
    }
    if response.status != 200 {
        return Err(FetchError::HttpStatus {
            url: url.to_owned(),
            status: response.status,
        });
    }
    if let Some(declared) = response.content_length
        && declared > max_bytes
    {
        return Err(FetchError::ResponseTooLarge {
            url: url.to_owned(),
            max_bytes,
        });
    }
    let mut bytes = Vec::new();
    response
        .body
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| FetchError::Transport(error.to_string()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(FetchError::ResponseTooLarge {
            url: url.to_owned(),
            max_bytes,
        });
    }
    Ok((response.status, response.etag, bytes))
}

fn download_binary_to_file(
    transport: &dyn ReleaseTransport,
    url: &str,
    dest: &Path,
    expected_size_bytes: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, String), FetchError> {
    if is_cancelled(cancel) {
        return Err(FetchError::Cancelled);
    }
    let response = transport.get(url, "application/octet-stream", None)?;
    if response.status != 200 {
        return Err(FetchError::HttpStatus {
            url: url.to_owned(),
            status: response.status,
        });
    }
    let max_bytes = expected_size_bytes.map_or(MAX_BINARY_SIZE_BYTES, |size| {
        size.min(MAX_BINARY_SIZE_BYTES)
    });
    if let (Some(expected), Some(declared)) = (expected_size_bytes, response.content_length)
        && declared != expected
    {
        return Err(FetchError::ContentLengthMismatch {
            expected,
            actual: declared,
        });
    }
    if let Some(declared) = response.content_length
        && declared > MAX_BINARY_SIZE_BYTES
    {
        return Err(FetchError::ResponseTooLarge {
            url: url.to_owned(),
            max_bytes: MAX_BINARY_SIZE_BYTES,
        });
    }
    stream_response_to_file(response.body, url, dest, max_bytes, cancel)
}

fn stream_response_to_file(
    mut reader: Box<dyn Read + Send>,
    url: &str,
    dest: &Path,
    max_bytes: u64,
    cancel: Option<&AtomicBool>,
) -> Result<(u64, String), FetchError> {
    let mut writer = File::create(dest).map_err(|source| FetchError::Io {
        path: dest.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; STREAM_BUFFER_BYTES];
    let mut total_bytes: u64 = 0;
    let deadline = Instant::now() + Duration::from_secs(DOWNLOAD_TOTAL_DEADLINE_SECS);

    loop {
        if is_cancelled(cancel) {
            drop(writer);
            let _ = fs::remove_file(dest);
            return Err(FetchError::Cancelled);
        }
        if Instant::now() > deadline {
            drop(writer);
            let _ = fs::remove_file(dest);
            return Err(FetchError::Transport(
                "binary download exceeded 15-minute total deadline".to_owned(),
            ));
        }
        let read_count = reader
            .read(&mut buffer)
            .map_err(|error| FetchError::Transport(error.to_string()))?;
        if read_count == 0 {
            break;
        }
        total_bytes = total_bytes.saturating_add(u64::try_from(read_count).unwrap_or(u64::MAX));
        if total_bytes > max_bytes {
            drop(writer);
            let _ = fs::remove_file(dest);
            return Err(FetchError::ResponseTooLarge {
                url: url.to_owned(),
                max_bytes,
            });
        }
        hasher.update(&buffer[..read_count]);
        writer
            .write_all(&buffer[..read_count])
            .map_err(|source| FetchError::Io {
                path: dest.to_path_buf(),
                source,
            })?;
    }
    if total_bytes == 0 {
        drop(writer);
        let _ = fs::remove_file(dest);
        return Err(FetchError::Manifest(ManifestError::InvalidBinarySize {
            size_bytes: 0,
        }));
    }
    writer.sync_all().map_err(|source| FetchError::Io {
        path: dest.to_path_buf(),
        source,
    })?;
    Ok((total_bytes, encode_hex(&hasher.finalize())))
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

enum ManifestInspectOutcome {
    Verified(Box<SignedReleaseManifest>),
    Failed(FetchError),
    Missing,
}

fn inspect_remote_channel(
    transport: &dyn ReleaseTransport,
    options: &ChannelCheckOptions,
    cached_etag: Option<&str>,
    cached_check: Option<&CachedUpdateCheck>,
) -> Result<(ChannelCheckReport, ManifestInspectOutcome), FetchError> {
    match options.channel {
        UpdateChannel::Release => {
            check_release_channel(transport, options, cached_etag, cached_check)
        }
        UpdateChannel::Main => check_main_channel(transport, options, cached_etag, cached_check),
        UpdateChannel::Local => Err(FetchError::UnsupportedRemoteChannel(options.channel)),
    }
}

fn fetch_and_verify_manifest(
    transport: &dyn ReleaseTransport,
    manifest_url: &str,
    options: &ChannelCheckOptions,
    expected_release_version: Option<ReleaseVersion>,
) -> ManifestInspectOutcome {
    let bytes = match get_bounded_bytes(
        transport,
        manifest_url,
        "application/json",
        None,
        MAX_MANIFEST_FILE_BYTES,
    ) {
        Ok((_, _, bytes)) => bytes,
        Err(error) => return ManifestInspectOutcome::Failed(error),
    };
    let manifest: SignedReleaseManifest = match serde_json::from_slice(&bytes) {
        Ok(manifest) => manifest,
        Err(error) => {
            return ManifestInspectOutcome::Failed(FetchError::Manifest(ManifestError::ParseJson(
                error,
            )));
        }
    };
    if let Err(error) = verify_manifest(
        &manifest,
        &options.trusted_keys,
        options.channel,
        &options.platform,
        options.now_unix_secs,
    ) {
        return ManifestInspectOutcome::Failed(FetchError::Manifest(error));
    }
    if manifest.payload.component != options.component {
        return ManifestInspectOutcome::Failed(FetchError::Manifest(ManifestError::InvalidField {
            field: "component",
            detail: format!(
                "manifest targets `{}` instead of `{}`",
                manifest.payload.component, options.component
            ),
        }));
    }
    if let Some(expected_version) = expected_release_version
        && manifest.payload.version != expected_version
    {
        return ManifestInspectOutcome::Failed(FetchError::Manifest(ManifestError::InvalidField {
            field: "version",
            detail: format!(
                "manifest version {} does not match release tag {expected_version}",
                manifest.payload.version
            ),
        }));
    }
    ManifestInspectOutcome::Verified(Box::new(manifest))
}

struct VerifiedManifestFields {
    signed_manifest_available: bool,
    version: Option<ReleaseVersion>,
    build_seq: Option<u64>,
    commit_sha: Option<String>,
    sha256_hex: Option<String>,
    breaking_runner_reason: Option<String>,
    newer_major_from_manifest: Option<ReleaseVersion>,
}

fn summarize_manifest_outcome(
    outcome: &ManifestInspectOutcome,
    options: &ChannelCheckOptions,
    fallback_version: Option<ReleaseVersion>,
) -> VerifiedManifestFields {
    match outcome {
        ManifestInspectOutcome::Verified(manifest) => {
            let payload = &manifest.payload;
            let breaking_runner_reason = check_runner_compatibility(
                payload,
                options.supervisor_version,
                options.runner_protocol_version,
            )
            .err();
            let newer_major_from_manifest = (payload.component == ComponentKind::Core
                && payload.version.major > options.supervisor_version.major)
                .then_some(payload.version);
            VerifiedManifestFields {
                signed_manifest_available: true,
                version: Some(payload.version),
                build_seq: (payload.build_seq > 0).then_some(payload.build_seq),
                commit_sha: Some(payload.commit_sha.clone()),
                sha256_hex: Some(payload.sha256_hex.clone()),
                breaking_runner_reason,
                newer_major_from_manifest,
            }
        }
        ManifestInspectOutcome::Failed(error) => {
            warn!(
                channel = options.channel.as_str(),
                component = options.component.as_str(),
                %error,
                "manifest verification failed during channel check; failing closed"
            );
            VerifiedManifestFields {
                signed_manifest_available: false,
                version: fallback_version,
                build_seq: None,
                commit_sha: None,
                sha256_hex: None,
                breaking_runner_reason: None,
                newer_major_from_manifest: None,
            }
        }
        ManifestInspectOutcome::Missing => VerifiedManifestFields {
            signed_manifest_available: false,
            version: fallback_version,
            build_seq: None,
            commit_sha: None,
            sha256_hex: None,
            breaking_runner_reason: None,
            newer_major_from_manifest: None,
        },
    }
}

fn pick_release_installer_url(
    options: &ChannelCheckOptions,
    compat_release: Option<&GitHubRelease>,
    newer_major_release: Option<&GitHubRelease>,
    has_breaking_reason: bool,
) -> Option<String> {
    let target = if has_breaking_reason {
        compat_release.or(newer_major_release)
    } else {
        newer_major_release.or(compat_release)
    };
    target.and_then(|release| {
        resolve_installer_url(
            &options.source,
            release,
            options.component,
            &options.platform,
        )
    })
}

fn check_release_channel(
    transport: &dyn ReleaseTransport,
    options: &ChannelCheckOptions,
    cached_etag: Option<&str>,
    cached_check: Option<&CachedUpdateCheck>,
) -> Result<(ChannelCheckReport, ManifestInspectOutcome), FetchError> {
    let url = format!(
        "{}/repos/{}/{}/releases?per_page=20",
        transport.api_base(),
        options.source.owner,
        options.source.repo
    );
    let (status, etag, bytes) = get_bounded_bytes(
        transport,
        &url,
        "application/vnd.github+json",
        cached_etag,
        MAX_RELEASE_API_JSON_BYTES,
    )?;
    if status == 304 {
        return Ok((
            not_modified_report(
                options,
                etag.or_else(|| cached_etag.map(str::to_owned)),
                cached_check,
            ),
            ManifestInspectOutcome::Missing,
        ));
    }
    let releases: Vec<GitHubRelease> = serde_json::from_slice(&bytes)
        .map_err(|error| FetchError::InvalidResponse(error.to_string()))?;
    let selected = select_best_releases(&releases, options.supervisor_version);
    let compat_release = selected.best_compatible.map(|(_, release)| release);
    let compat_tag_version = selected.best_compatible.map(|(version, _)| version);
    let (manifest_url, binary_url, sha256_url) = compat_release.map_or((None, None, None), |rel| {
        find_platform_assets(rel, options.component, &rel.tag_name, &options.platform)
    });
    let manifest_outcome = manifest_url
        .as_deref()
        .map_or(ManifestInspectOutcome::Missing, |url| {
            fetch_and_verify_manifest(transport, url, options, compat_tag_version)
        });
    let mut fields = summarize_manifest_outcome(&manifest_outcome, options, compat_tag_version);
    let newer_major_version = selected.best_newer_major.map(|(version, _)| version);
    if fields.breaking_runner_reason.is_none()
        && compat_release.is_none()
        && let Some(newer_major) = newer_major_version
    {
        fields.breaking_runner_reason = Some(format!(
            "Latest release {newer_major} crosses major line {}.x; run the latest installer to upgrade keeppeek-supervisor.",
            options.supervisor_version.major
        ));
    }
    let installer_url = pick_release_installer_url(
        options,
        compat_release,
        selected.best_newer_major.map(|(_, release)| release),
        fields.breaking_runner_reason.is_some(),
    );
    Ok((
        ChannelCheckReport {
            component: options.component,
            channel: UpdateChannel::Release,
            supervisor_version: options.supervisor_version,
            not_modified: false,
            compatible_tag: compat_release.map(|release| release.tag_name.clone()),
            compatible_version: fields.version,
            compatible_build_seq: fields.build_seq,
            compatible_commit_sha: fields.commit_sha,
            compatible_sha256_hex: fields.sha256_hex,
            signed_manifest_available: fields.signed_manifest_available,
            standalone_binary_available: binary_url.is_some() && sha256_url.is_some(),
            newer_major_available: newer_major_version,
            requires_fresh_install: fields.breaking_runner_reason.is_some()
                || newer_major_version.is_some(),
            breaking_runner_reason: fields.breaking_runner_reason,
            installer_url,
            manifest_asset_url: manifest_url,
            binary_asset_url: binary_url,
            sha256_asset_url: sha256_url,
            etag,
        },
        manifest_outcome,
    ))
}

struct SelectedReleases<'a> {
    best_compatible: Option<(ReleaseVersion, &'a GitHubRelease)>,
    best_newer_major: Option<(ReleaseVersion, &'a GitHubRelease)>,
}

fn select_best_releases(
    releases: &[GitHubRelease],
    supervisor_version: ReleaseVersion,
) -> SelectedReleases<'_> {
    let mut best_compatible: Option<(ReleaseVersion, &GitHubRelease)> = None;
    let mut best_newer_major: Option<(ReleaseVersion, &GitHubRelease)> = None;

    for release in releases {
        if release.draft || release.prerelease {
            continue;
        }
        let Ok(version) = ReleaseVersion::from_str(release.tag_name.trim()) else {
            continue;
        };
        if supervisor_version.supports_in_place_upgrade_to(version) {
            if best_compatible.is_none_or(|(best, _)| version > best) {
                best_compatible = Some((version, release));
            }
        } else if version.major > supervisor_version.major
            && best_newer_major.is_none_or(|(best, _)| version > best)
        {
            best_newer_major = Some((version, release));
        }
    }
    SelectedReleases {
        best_compatible,
        best_newer_major,
    }
}

fn check_main_channel(
    transport: &dyn ReleaseTransport,
    options: &ChannelCheckOptions,
    cached_etag: Option<&str>,
    cached_check: Option<&CachedUpdateCheck>,
) -> Result<(ChannelCheckReport, ManifestInspectOutcome), FetchError> {
    let url = format!(
        "{}/repos/{}/{}/releases/tags/{MAIN_PRERELEASE_TAG}",
        transport.api_base(),
        options.source.owner,
        options.source.repo
    );
    let (status, etag, bytes) = get_bounded_bytes(
        transport,
        &url,
        "application/vnd.github+json",
        cached_etag,
        MAX_RELEASE_API_JSON_BYTES,
    )?;
    if status == 304 {
        return Ok((
            not_modified_report(
                options,
                etag.or_else(|| cached_etag.map(str::to_owned)),
                cached_check,
            ),
            ManifestInspectOutcome::Missing,
        ));
    }
    let release: GitHubRelease = serde_json::from_slice(&bytes)
        .map_err(|error| FetchError::InvalidResponse(error.to_string()))?;
    let (manifest_url, binary_url, sha256_url) = find_platform_assets(
        &release,
        options.component,
        MAIN_PRERELEASE_TAG,
        &options.platform,
    );
    let manifest_outcome = manifest_url
        .as_deref()
        .map_or(ManifestInspectOutcome::Missing, |url| {
            fetch_and_verify_manifest(transport, url, options, None)
        });
    let fields = summarize_manifest_outcome(&manifest_outcome, options, None);
    let requires_fresh_install =
        fields.breaking_runner_reason.is_some() || fields.newer_major_from_manifest.is_some();
    let installer_url = resolve_installer_url(
        &options.source,
        &release,
        options.component,
        &options.platform,
    );
    Ok((
        ChannelCheckReport {
            component: options.component,
            channel: UpdateChannel::Main,
            supervisor_version: options.supervisor_version,
            not_modified: false,
            compatible_tag: Some(release.tag_name),
            compatible_version: fields.version,
            compatible_build_seq: fields.build_seq,
            compatible_commit_sha: fields.commit_sha,
            compatible_sha256_hex: fields.sha256_hex,
            signed_manifest_available: fields.signed_manifest_available,
            standalone_binary_available: binary_url.is_some() && sha256_url.is_some(),
            newer_major_available: fields.newer_major_from_manifest,
            requires_fresh_install,
            breaking_runner_reason: fields.breaking_runner_reason,
            installer_url,
            manifest_asset_url: manifest_url,
            binary_asset_url: binary_url,
            sha256_asset_url: sha256_url,
            etag,
        },
        manifest_outcome,
    ))
}

fn check_manifest_runner_policy(
    manifest: &SignedReleaseManifest,
    options: &RemoteUpdateOptions,
) -> Result<(), FetchError> {
    if options.component == ComponentKind::Core
        && !options
            .supervisor_version
            .supports_in_place_upgrade_to(manifest.payload.version)
    {
        return Err(FetchError::MajorUpgradeRequiresFreshInstall {
            current_major: options.supervisor_version.major,
            newer_major: manifest.payload.version,
        });
    }
    if let Err(detail) = check_runner_compatibility(
        &manifest.payload,
        options.supervisor_version,
        options.runner_protocol_version,
    ) {
        return Err(FetchError::RunnerUpgradeRequiresFreshInstall { detail });
    }
    Ok(())
}

fn stage_verified_signed_release(
    transport: &dyn ReleaseTransport,
    store: &SlotStore,
    options: &RemoteUpdateOptions,
    manifest: SignedReleaseManifest,
    binary_url: &str,
    cancel: Option<&AtomicBool>,
) -> Result<StageOutcome, FetchError> {
    check_manifest_runner_policy(&manifest, options)?;
    let build_seq = (options.channel == UpdateChannel::Main).then_some(manifest.payload.build_seq);
    let slot_id = SlotId::new(
        options.channel,
        manifest.payload.version,
        build_seq,
        &manifest.payload.sha256_hex,
    )
    .map_err(|error| FetchError::InvalidResponse(error.to_string()))?;
    let existing = store.load_state()?;
    let comp = existing.component(options.component);
    if comp.active.as_ref() == Some(&slot_id)
        || comp
            .pending
            .as_ref()
            .is_some_and(|pending| pending.slot == slot_id)
    {
        return Ok(StageOutcome {
            slot_id,
            state: existing,
            changed: false,
        });
    }

    let temp_binary = allocate_download_temp_path(store.root(), options.component)?;
    let (actual_bytes, actual_hex) = match download_binary_to_file(
        transport,
        binary_url,
        &temp_binary,
        Some(manifest.payload.size_bytes),
        cancel,
    ) {
        Ok(stats) => stats,
        Err(error) => {
            let _ = fs::remove_file(&temp_binary);
            return Err(error);
        }
    };
    if actual_bytes != manifest.payload.size_bytes {
        let _ = fs::remove_file(&temp_binary);
        return Err(FetchError::Manifest(ManifestError::SizeMismatch {
            expected_bytes: manifest.payload.size_bytes,
            actual_bytes,
        }));
    }
    if actual_hex != manifest.payload.sha256_hex {
        let _ = fs::remove_file(&temp_binary);
        return Err(FetchError::Manifest(ManifestError::DigestMismatch {
            expected: manifest.payload.sha256_hex,
            actual: actual_hex,
        }));
    }

    let stage_opts = StageOptions {
        expected_channel: options.channel,
        expected_platform: options.platform.clone(),
        supervisor_version: options.supervisor_version,
        runner_protocol_version: options.runner_protocol_version,
        now_unix_secs: options.now_unix_secs,
        allow_breaking: options.allow_breaking,
        max_boot_attempts: options.max_boot_attempts,
    };
    let outcome =
        store.stage_signed_binary(&manifest, &temp_binary, &options.trusted_keys, &stage_opts);
    let _ = fs::remove_file(&temp_binary);
    Ok(outcome?)
}

fn fetch_and_stage_unsigned_main(
    transport: &dyn ReleaseTransport,
    store: &SlotStore,
    options: &RemoteUpdateOptions,
    binary_url: &str,
    sha256_url: &str,
    cancel: Option<&AtomicBool>,
) -> Result<StageOutcome, FetchError> {
    let (_, _, sha_bytes) = get_bounded_bytes(
        transport,
        sha256_url,
        "text/plain",
        None,
        MAX_SHA256_FILE_BYTES,
    )?;
    let sha_text = std::str::from_utf8(&sha_bytes)
        .map_err(|error| FetchError::InvalidResponse(error.to_string()))?;
    let expected_hex = parse_sha256_sidecar(sha_text)?;

    let temp_binary = allocate_download_temp_path(store.root(), options.component)?;
    let download_res = download_binary_to_file(transport, binary_url, &temp_binary, None, cancel);
    let (_, actual_hex) = match download_res {
        Ok(stats) => stats,
        Err(error) => {
            let _ = fs::remove_file(&temp_binary);
            return Err(error);
        }
    };
    if actual_hex != expected_hex {
        let _ = fs::remove_file(&temp_binary);
        return Err(FetchError::Manifest(ManifestError::DigestMismatch {
            expected: expected_hex,
            actual: actual_hex,
        }));
    }
    let stage_opts = UnsignedMainStageOptions {
        component: options.component,
        version: options.supervisor_version,
        build_seq: options.now_unix_secs,
        expected_sha256_hex: &expected_hex,
        supervisor_version: options.supervisor_version,
        now_unix_secs: options.now_unix_secs,
        max_boot_attempts: options.max_boot_attempts,
    };
    let outcome = store.stage_unsigned_main_binary(&temp_binary, &stage_opts);
    let _ = fs::remove_file(&temp_binary);
    Ok(outcome?)
}

/// Parses `<64-lower-hex>  <filename>` checksum sidecar content.
pub(crate) fn parse_sha256_sidecar(content: &str) -> Result<String, FetchError> {
    let token = content
        .split_whitespace()
        .next()
        .ok_or_else(|| FetchError::InvalidResponse("empty .sha256 sidecar".to_owned()))?;
    if token.len() != 64
        || !token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(FetchError::InvalidResponse(
            "invalid 64-char lowercase SHA-256 hex in .sha256 sidecar".to_owned(),
        ));
    }
    Ok(token.to_owned())
}

fn find_platform_assets(
    release: &GitHubRelease,
    component: ComponentKind,
    tag_name: &str,
    platform: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let ext = if platform.starts_with("windows-") {
        ".exe"
    } else {
        ""
    };
    let base = format!("{}-{tag_name}-{platform}", component.as_str());
    let manifest_name = format!("{base}.manifest.json");
    let binary_name = format!("{base}{ext}");
    let sha256_name = format!("{binary_name}.sha256");

    let mut manifest_url = None;
    let mut binary_url = None;
    let mut sha256_url = None;
    for asset in &release.assets {
        if asset.name == manifest_name {
            manifest_url = Some(asset.browser_download_url.clone());
        } else if asset.name == binary_name {
            binary_url = Some(asset.browser_download_url.clone());
        } else if asset.name == sha256_name {
            sha256_url = Some(asset.browser_download_url.clone());
        }
    }
    (manifest_url, binary_url, sha256_url)
}

fn allocate_download_temp_path(
    root: &Path,
    component: ComponentKind,
) -> Result<PathBuf, FetchError> {
    create_private_dir_all(root).map_err(|source| FetchError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let dir = root.join(component.slot_dir_name());
    create_private_dir_all(&dir).map_err(|source| FetchError::Io {
        path: dir.clone(),
        source,
    })?;
    let seq = DOWNLOAD_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(dir.join(format!(
        ".download-{}-{}-{seq}.tmp",
        component.as_str(),
        std::process::id()
    )))
}

fn resolve_installer_url(
    source: &ComponentReleaseSource,
    release: &GitHubRelease,
    component: ComponentKind,
    platform: &str,
) -> Option<String> {
    if component == ComponentKind::Core {
        let installer_name = if platform.starts_with("windows-") {
            Some(format!(
                "keeppeek-{}-{platform}-installer.exe",
                release.tag_name
            ))
        } else if platform.starts_with("macos-") {
            Some(format!("keeppeek-{}-{platform}.dmg", release.tag_name))
        } else if platform.starts_with("linux-") {
            Some(format!("keeppeek-{}-{platform}.tar.gz", release.tag_name))
        } else {
            None
        };
        if let Some(expected_name) = installer_name
            && let Some(asset) = release
                .assets
                .iter()
                .find(|asset| asset.name == expected_name)
        {
            return validate_github_download_url(&asset.browser_download_url)
                .is_ok()
                .then(|| asset.browser_download_url.clone());
        }
    }
    if let Some(html_url) = release.html_url.as_deref() {
        return validate_github_download_url(html_url)
            .is_ok()
            .then(|| html_url.to_owned());
    }
    let fallback = format!(
        "https://github.com/{}/{}/releases/tag/{}",
        source.owner, source.repo, release.tag_name
    );
    validate_github_download_url(&fallback)
        .is_ok()
        .then_some(fallback)
}

fn not_modified_report(
    options: &ChannelCheckOptions,
    etag: Option<String>,
    cached: Option<&CachedUpdateCheck>,
) -> ChannelCheckReport {
    match cached {
        Some(prev) => ChannelCheckReport {
            component: options.component,
            channel: options.channel,
            supervisor_version: options.supervisor_version,
            not_modified: true,
            compatible_tag: prev.remote_tag.clone(),
            compatible_version: prev.remote_version,
            compatible_build_seq: prev.remote_build_seq,
            compatible_commit_sha: prev.remote_commit_sha.clone(),
            compatible_sha256_hex: prev.remote_sha256_hex.clone(),
            signed_manifest_available: prev.signed_manifest_available,
            standalone_binary_available: prev.standalone_binary_available,
            newer_major_available: prev.newer_major_version,
            requires_fresh_install: prev.requires_fresh_install,
            breaking_runner_reason: prev.breaking_runner_reason.clone(),
            installer_url: prev.installer_url.clone(),
            manifest_asset_url: None,
            binary_asset_url: None,
            sha256_asset_url: None,
            etag,
        },
        None => ChannelCheckReport {
            component: options.component,
            channel: options.channel,
            supervisor_version: options.supervisor_version,
            not_modified: true,
            compatible_tag: None,
            compatible_version: None,
            compatible_build_seq: None,
            compatible_commit_sha: None,
            compatible_sha256_hex: None,
            signed_manifest_available: false,
            standalone_binary_available: false,
            newer_major_available: None,
            requires_fresh_install: false,
            breaking_runner_reason: None,
            installer_url: None,
            manifest_asset_url: None,
            binary_asset_url: None,
            sha256_asset_url: None,
            etag,
        },
    }
}

fn is_valid_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 100
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;

    use crate::manifest::{
        DEFAULT_STORAGE_SCHEMA, MANIFEST_SCHEMA_VERSION_V2, ReleaseManifestPayload,
        SchemaCompatibility, current_platform, public_key_from_seed, sign_manifest,
    };

    use super::*;

    type MockRoute = (u16, Vec<(String, String)>, Vec<u8>);

    fn spawn_bound_mock_server(
        listener: TcpListener,
        routes: HashMap<String, MockRoute>,
        expected_requests: usize,
    ) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            for _ in 0..expected_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(&stream);
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                let path = req_line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut if_none_match = None;
                loop {
                    let mut line = String::new();
                    let read = reader.read_line(&mut line).unwrap_or(0);
                    if read == 0 || line == "\r\n" || line == "\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("if-none-match")
                    {
                        if_none_match = Some(v.trim().to_owned());
                    }
                }
                let (mut status, headers, mut body) = routes
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| (404, Vec::new(), b"not found".to_vec()));
                if let Some(tag) = if_none_match
                    && headers
                        .iter()
                        .any(|(k, v)| k.eq_ignore_ascii_case("etag") && v == &tag)
                {
                    status = 304;
                    body.clear();
                }
                let mut resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        })
    }

    #[test]
    fn url_allowlist_blocks_ssrf_http_ip_credentials_and_foreign_hosts() {
        for allowed in [
            "https://api.github.com/repos/xnorpx/keeppeek/releases?per_page=20",
            "https://github.com/xnorpx/keeppeek/releases/download/0.2.0/keeppeek-0.2.0-linux-x86_64",
            "https://objects.githubusercontent.com/github-production-release-asset/123",
            "https://release-assets.githubusercontent.com/asset/456",
        ] {
            assert!(
                validate_github_download_url(allowed).is_ok(),
                "expected allowed GitHub URL: {allowed}"
            );
        }

        for blocked in [
            "http://github.com/xnorpx/keeppeek/releases",
            "https://github.com:8443/xnorpx/keeppeek/releases",
            "https://user:pass@github.com/xnorpx/keeppeek",
            "https://127.0.0.1/repos/xnorpx/keeppeek",
            "https://169.254.169.254/latest/meta-data/",
            "https://[::1]/releases",
            "https://evil.example/github.com/asset",
            "https://github.com.evil.example/asset",
            "file:///etc/passwd",
        ] {
            assert!(
                matches!(
                    validate_github_download_url(blocked),
                    Err(FetchError::DisallowedUrl { .. })
                ),
                "expected blocked URL: {blocked}"
            );
        }
    }

    #[test]
    fn release_discovery_selects_same_major_and_flags_newer_major_and_stages_signed() {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-fetch-test-{}-{}",
            std::process::id(),
            DOWNLOAD_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::create_dir_all(&dir);
        let binary_bytes = b"keeppeek-release-binary-payload-v0.2.0".to_vec();
        let sha = encode_hex(&Sha256::digest(&binary_bytes));
        let seed = [0x55_u8; 32];
        let pub_key = public_key_from_seed(&seed).unwrap();
        let trusted = TrustedSigningKey {
            key_id: "release-key-1".to_owned(),
            public_key_bytes: pub_key,
        };
        let platform = current_platform();
        let ext = if platform.starts_with("windows-") {
            ".exe"
        } else {
            ""
        };
        let manifest = sign_manifest(
            ReleaseManifestPayload {
                schema_version: MANIFEST_SCHEMA_VERSION_V2,
                channel: UpdateChannel::Release,
                component: ComponentKind::Core,
                version: ReleaseVersion::new(0, 2, 0),
                build_seq: 0,
                commit_sha: "abcdef1234567".to_owned(),
                storage_schema: DEFAULT_STORAGE_SCHEMA,
                runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
                min_supervisor_version: None,
                platform: platform.clone(),
                binary_name: ComponentKind::Core.current_binary_file_name().to_owned(),
                sha256_hex: sha,
                size_bytes: u64::try_from(binary_bytes.len()).unwrap(),
                schema_compatibility: SchemaCompatibility::ExpandContract,
                issued_at_unix_secs: 1_750_000_000,
                expires_at_unix_secs: 1_760_000_000,
                signing_key_id: "release-key-1".to_owned(),
            },
            &seed,
        )
        .unwrap();
        let manifest_json = serde_json::to_vec(&manifest).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let releases_json = serde_json::json!([
            {
                "tag_name": "1.0.0",
                "draft": false,
                "prerelease": false,
                "assets": []
            },
            {
                "tag_name": "0.2.0",
                "draft": false,
                "prerelease": false,
                "assets": [
                    { "name": format!("keeppeek-0.2.0-{platform}.manifest.json"), "browser_download_url": format!("{base}/manifest") },
                    { "name": format!("keeppeek-0.2.0-{platform}{ext}"), "browser_download_url": format!("{base}/bin-redirect") }
                ]
            }
        ]);
        let mut routes = HashMap::new();
        routes.insert(
            "/repos/xnorpx/keeppeek/releases?per_page=20".to_owned(),
            (
                200,
                vec![("ETag".to_owned(), "\"etag-v1\"".to_owned())],
                serde_json::to_vec(&releases_json).unwrap(),
            ),
        );
        routes.insert("/manifest".to_owned(), (200, Vec::new(), manifest_json));
        routes.insert(
            "/bin-redirect".to_owned(),
            (
                302,
                vec![("Location".to_owned(), format!("{base}/bin-final"))],
                Vec::new(),
            ),
        );
        routes.insert("/bin-final".to_owned(), (200, Vec::new(), binary_bytes));
        let server_thread = spawn_bound_mock_server(listener, routes, 10);

        let client = HttpClient::for_loopback_test(base);
        let store = SlotStore::new(&dir);
        let options = RemoteUpdateOptions {
            component: ComponentKind::Core,
            channel: UpdateChannel::Release,
            source: ComponentReleaseSource::keeppeek_core(),
            platform: platform.clone(),
            supervisor_version: ReleaseVersion::new(0, 1, 0),
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            trusted_keys: vec![trusted.clone()],
            allow_unsigned_sha256: false,
            allow_breaking: false,
            now_unix_secs: 1_750_000_000,
            max_boot_attempts: 2,
        };
        let check_options = ChannelCheckOptions {
            component: ComponentKind::Core,
            channel: UpdateChannel::Release,
            source: options.source.clone(),
            platform,
            supervisor_version: options.supervisor_version,
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            trusted_keys: vec![trusted],
            now_unix_secs: options.now_unix_secs,
        };

        // Because `1.0.0` sets `requires_fresh_install = true`, S1 skips `If-None-Match` on `check2`
        // so an installer upgrade never gets stuck on a stale HTTP 304 fresh-install state.
        let check1 = check_remote_channel_with_transport(&client, &store, &check_options).unwrap();
        assert!(!check1.not_modified);
        assert!(check1.signed_manifest_available);
        assert!(check1.requires_fresh_install);
        assert_eq!(
            check1.compatible_commit_sha.as_deref(),
            Some("abcdef1234567")
        );
        let check2 = check_remote_channel_with_transport(&client, &store, &check_options).unwrap();
        assert!(!check2.not_modified);
        assert_eq!(
            check2.compatible_version,
            Some(ReleaseVersion::new(0, 2, 0))
        );
        assert_eq!(
            check2.compatible_commit_sha.as_deref(),
            Some("abcdef1234567")
        );
        assert!(check2.signed_manifest_available);

        // `update` ignores the cached ETag so `check` -> `update` never silently no-ops.
        let outcome = fetch_and_stage_with_transport(&client, &store, &options, None).unwrap();
        assert_eq!(
            outcome.check.compatible_version,
            Some(ReleaseVersion::new(0, 2, 0))
        );
        assert_eq!(
            outcome.check.newer_major_available,
            Some(ReleaseVersion::new(1, 0, 0))
        );
        assert!(outcome.check.requires_fresh_install);
        assert!(outcome.staged.as_ref().is_some_and(|item| item.changed));

        // Repeat update is idempotent (manifest verifies, binary skips download, changed = false).
        let second = fetch_and_stage_with_transport(&client, &store, &options, None).unwrap();
        assert!(second.staged.as_ref().is_some_and(|item| !item.changed));

        server_thread.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redirect_loop_disallowed_redirect_and_unsigned_release_fail_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let mut routes = HashMap::new();
        routes.insert(
            "/loop".to_owned(),
            (
                302,
                vec![("Location".to_owned(), format!("{base}/loop"))],
                Vec::new(),
            ),
        );
        routes.insert(
            "/evil-redirect".to_owned(),
            (
                302,
                vec![(
                    "Location".to_owned(),
                    "https://evil.example/payload".to_owned(),
                )],
                Vec::new(),
            ),
        );
        let server_thread = spawn_bound_mock_server(listener, routes, 5);
        let client = HttpClient::for_loopback_test(base.clone());

        assert!(matches!(
            get_bounded_bytes(
                &client,
                &format!("{base}/loop"),
                "application/json",
                None,
                1024
            ),
            Err(FetchError::TooManyRedirects { .. })
        ));
        assert!(matches!(
            get_bounded_bytes(
                &client,
                &format!("{base}/evil-redirect"),
                "application/json",
                None,
                1024
            ),
            Err(FetchError::DisallowedUrl { .. })
        ));
        server_thread.join().unwrap();
    }

    #[test]
    fn main_channel_check_verifies_manifest_preserves_304_metadata_and_detects_breaking_runner() {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-main-check-{}-{}",
            std::process::id(),
            DOWNLOAD_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::create_dir_all(&dir);
        let binary_bytes = b"keeppeek-master-build-seq-88".to_vec();
        let sha = encode_hex(&Sha256::digest(&binary_bytes));
        let seed = [0x66_u8; 32];
        let trusted = TrustedSigningKey {
            key_id: "main-test-key".to_owned(),
            public_key_bytes: public_key_from_seed(&seed).unwrap(),
        };
        let platform = current_platform();
        let ext = if platform.starts_with("windows-") {
            ".exe"
        } else {
            ""
        };
        let installer_name = if platform.starts_with("windows-") {
            format!("keeppeek-master-{platform}-installer.exe")
        } else if platform.starts_with("macos-") {
            format!("keeppeek-master-{platform}.dmg")
        } else {
            format!("keeppeek-master-{platform}.tar.gz")
        };

        let make_manifest = |proto: u32, min_sup: Option<ReleaseVersion>| {
            let m = sign_manifest(
                ReleaseManifestPayload {
                    schema_version: MANIFEST_SCHEMA_VERSION_V2,
                    channel: UpdateChannel::Main,
                    component: ComponentKind::Core,
                    version: ReleaseVersion::new(0, 1, 0),
                    build_seq: 88,
                    commit_sha: "deadbeef12345678".to_owned(),
                    storage_schema: DEFAULT_STORAGE_SCHEMA,
                    runner_protocol_version: proto,
                    min_supervisor_version: min_sup,
                    platform: platform.clone(),
                    binary_name: ComponentKind::Core.current_binary_file_name().to_owned(),
                    sha256_hex: sha.clone(),
                    size_bytes: u64::try_from(binary_bytes.len()).unwrap(),
                    schema_compatibility: SchemaCompatibility::ExpandContract,
                    issued_at_unix_secs: 1_750_000_000,
                    expires_at_unix_secs: 1_760_000_000,
                    signing_key_id: "main-test-key".to_owned(),
                },
                &seed,
            )
            .unwrap();
            serde_json::to_vec(&m).unwrap()
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let master_release = serde_json::json!({
            "tag_name": "master",
            "html_url": "https://github.com/xnorpx/keeppeek/releases/tag/master",
            "draft": false,
            "prerelease": true,
            "assets": [
                { "name": format!("keeppeek-master-{platform}.manifest.json"), "browser_download_url": format!("{base}/manifest") },
                { "name": format!("keeppeek-master-{platform}{ext}"), "browser_download_url": format!("{base}/bin") },
                { "name": installer_name, "browser_download_url": "https://github.com/xnorpx/keeppeek/releases/download/master/installer.exe" }
            ]
        });
        let mut routes = HashMap::new();
        routes.insert(
            "/repos/xnorpx/keeppeek/releases/tags/master".to_owned(),
            (
                200,
                vec![("ETag".to_owned(), "\"master-etag-88\"".to_owned())],
                serde_json::to_vec(&master_release).unwrap(),
            ),
        );
        routes.insert(
            "/manifest".to_owned(),
            (
                200,
                Vec::new(),
                make_manifest(CURRENT_RUNNER_PROTOCOL_VERSION, None),
            ),
        );
        let server_thread = spawn_bound_mock_server(listener, routes, 4);

        let client = HttpClient::for_loopback_test(base);
        let store = SlotStore::new(&dir);
        let check_opts = ChannelCheckOptions {
            component: ComponentKind::Core,
            channel: UpdateChannel::Main,
            source: ComponentReleaseSource::keeppeek_core(),
            platform: platform.clone(),
            supervisor_version: ReleaseVersion::new(0, 1, 0),
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            trusted_keys: vec![trusted.clone()],
            now_unix_secs: 1_750_000_000,
        };
        let first = check_remote_channel_with_transport(&client, &store, &check_opts).unwrap();
        assert!(!first.not_modified);
        assert!(first.signed_manifest_available);
        assert_eq!(first.compatible_build_seq, Some(88));
        assert_eq!(
            first.compatible_commit_sha.as_deref(),
            Some("deadbeef12345678")
        );
        assert_eq!(first.compatible_sha256_hex.as_deref(), Some(sha.as_str()));
        assert_eq!(
            first.installer_url.as_deref(),
            Some("https://github.com/xnorpx/keeppeek/releases/download/master/installer.exe")
        );
        assert!(!first.requires_fresh_install);

        // Repeat check hits HTTP 304 and preserves exact cached manifest metadata!
        let second = check_remote_channel_with_transport(&client, &store, &check_opts).unwrap();
        assert!(second.not_modified);
        assert!(second.signed_manifest_available);
        assert_eq!(second.compatible_build_seq, Some(88));
        assert_eq!(
            second.compatible_commit_sha.as_deref(),
            Some("deadbeef12345678")
        );
        assert_eq!(second.compatible_sha256_hex.as_deref(), Some(sha.as_str()));

        // Untrusted key fails closed (`signed_manifest_available = false`).
        let mut wrong_key_opts = check_opts;
        wrong_key_opts.trusted_keys = Vec::new();
        let store_untrusted = SlotStore::new(dir.join("untrusted"));
        let untrusted =
            check_remote_channel_with_transport(&client, &store_untrusted, &wrong_key_opts)
                .unwrap();
        assert!(!untrusted.signed_manifest_available);
        assert_eq!(untrusted.compatible_build_seq, None);
        assert_eq!(untrusted.compatible_commit_sha, None);
        server_thread.join().unwrap();

        // Breaking runner protocol v2 flags requires_fresh_install and blocks download before fetching binary.
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let base2 = format!(
            "http://127.0.0.1:{}",
            listener2.local_addr().unwrap().port()
        );
        let master_breaking = serde_json::json!({
            "tag_name": "master",
            "draft": false,
            "prerelease": true,
            "assets": [
                { "name": format!("keeppeek-master-{platform}.manifest.json"), "browser_download_url": format!("{base2}/manifest") },
                { "name": format!("keeppeek-master-{platform}{ext}"), "browser_download_url": format!("{base2}/bin") }
            ]
        });
        let mut routes2 = HashMap::new();
        routes2.insert(
            "/repos/xnorpx/keeppeek/releases/tags/master".to_owned(),
            (
                200,
                Vec::new(),
                serde_json::to_vec(&master_breaking).unwrap(),
            ),
        );
        routes2.insert(
            "/manifest".to_owned(),
            (
                200,
                Vec::new(),
                make_manifest(CURRENT_RUNNER_PROTOCOL_VERSION + 1, None),
            ),
        );
        let server2 = spawn_bound_mock_server(listener2, routes2, 4);
        let client2 = HttpClient::for_loopback_test(base2);
        let store2 = SlotStore::new(dir.join("breaking"));
        let breaking_opts = ChannelCheckOptions {
            component: ComponentKind::Core,
            channel: UpdateChannel::Main,
            source: ComponentReleaseSource::keeppeek_core(),
            platform: platform.clone(),
            supervisor_version: ReleaseVersion::new(0, 1, 0),
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            trusted_keys: vec![trusted.clone()],
            now_unix_secs: 1_750_000_000,
        };
        let report_breaking =
            check_remote_channel_with_transport(&client2, &store2, &breaking_opts).unwrap();
        assert!(report_breaking.requires_fresh_install);
        assert!(
            report_breaking
                .breaking_runner_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("runner protocol v2"))
        );
        let stage_err = fetch_and_stage_with_transport(
            &client2,
            &store2,
            &RemoteUpdateOptions {
                component: ComponentKind::Core,
                channel: UpdateChannel::Main,
                source: ComponentReleaseSource::keeppeek_core(),
                platform,
                supervisor_version: ReleaseVersion::new(0, 1, 0),
                runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
                trusted_keys: vec![trusted],
                allow_unsigned_sha256: false,
                allow_breaking: false,
                now_unix_secs: 1_750_000_000,
                max_boot_attempts: 2,
            },
            None,
        );
        assert!(matches!(
            stage_err,
            Err(FetchError::RunnerUpgradeRequiresFreshInstall { .. })
        ));
        server2.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_running_build_up_to_date_handles_main_release_and_breaking_runner() {
        let base_main = ChannelCheckReport {
            component: ComponentKind::Core,
            channel: UpdateChannel::Main,
            supervisor_version: ReleaseVersion::new(0, 1, 0),
            not_modified: false,
            compatible_tag: Some("master".to_owned()),
            compatible_version: Some(ReleaseVersion::new(0, 1, 0)),
            compatible_build_seq: Some(50),
            compatible_commit_sha: Some("abcdef0123456789".to_owned()),
            compatible_sha256_hex: Some("11".repeat(32)),
            signed_manifest_available: true,
            standalone_binary_available: true,
            newer_major_available: None,
            requires_fresh_install: false,
            breaking_runner_reason: None,
            installer_url: None,
            manifest_asset_url: None,
            binary_asset_url: None,
            sha256_asset_url: None,
            etag: None,
        };
        let v010 = ReleaseVersion::new(0, 1, 0);
        // SHA-256 exact or 16-char prefix match wins on Main.
        assert!(is_running_build_up_to_date(
            v010,
            Some(10),
            None,
            Some(&"11".repeat(32)),
            &base_main
        ));
        assert!(is_running_build_up_to_date(
            v010,
            None,
            None,
            Some(&"11".repeat(8)),
            &base_main
        ));
        assert!(!is_running_build_up_to_date(
            v010,
            Some(50),
            Some("abcdef0123456789"),
            Some(&"22".repeat(32)),
            &base_main
        ));
        // Falls back to commit SHA (case-insensitive prefix) when running SHA-256 is unknown.
        assert!(is_running_build_up_to_date(
            v010,
            None,
            Some("ABCDEF0123"),
            None,
            &base_main
        ));
        assert!(!is_running_build_up_to_date(
            v010,
            None,
            Some("9999999999"),
            None,
            &base_main
        ));
        // Falls back to build_seq when commit SHA is "unknown" or None.
        assert!(is_running_build_up_to_date(
            v010,
            Some(50),
            Some("unknown"),
            None,
            &base_main
        ));
        assert!(!is_running_build_up_to_date(
            v010,
            Some(49),
            None,
            None,
            &base_main
        ));

        // Breaking runner / requires_fresh_install is NEVER up to date.
        let mut breaking = base_main;
        breaking.requires_fresh_install = true;
        assert!(!is_running_build_up_to_date(
            v010,
            Some(50),
            Some("abcdef0123456789"),
            Some(&"11".repeat(32)),
            &breaking
        ));

        // Release channel compares semantic version, then SHA-256 / commit when equal.
        let release_report = ChannelCheckReport {
            component: ComponentKind::Core,
            channel: UpdateChannel::Release,
            supervisor_version: v010,
            not_modified: false,
            compatible_tag: Some("0.2.0".to_owned()),
            compatible_version: Some(ReleaseVersion::new(0, 2, 0)),
            compatible_build_seq: None,
            compatible_commit_sha: Some("fedcba987654".to_owned()),
            compatible_sha256_hex: Some("aa".repeat(32)),
            signed_manifest_available: true,
            standalone_binary_available: true,
            newer_major_available: None,
            requires_fresh_install: false,
            breaking_runner_reason: None,
            installer_url: None,
            manifest_asset_url: None,
            binary_asset_url: None,
            sha256_asset_url: None,
            etag: None,
        };
        assert!(!is_running_build_up_to_date(
            v010,
            None,
            None,
            None,
            &release_report
        ));
        assert!(is_running_build_up_to_date(
            ReleaseVersion::new(0, 2, 0),
            None,
            None,
            None,
            &release_report
        ));
        assert!(!is_running_build_up_to_date(
            ReleaseVersion::new(0, 2, 0),
            None,
            None,
            Some(&"bb".repeat(32)),
            &release_report
        ));
        assert!(is_running_build_up_to_date(
            ReleaseVersion::new(0, 3, 0),
            None,
            None,
            Some(&"bb".repeat(32)),
            &release_report
        ));
    }

    #[test]
    fn upgraded_supervisor_bypasses_stale_304_requires_fresh_install_and_validates_installer_url() {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-upgraded-304-{}-{}",
            std::process::id(),
            DOWNLOAD_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::create_dir_all(&dir);
        let platform = current_platform();
        let ext = if platform.starts_with("windows-") {
            ".exe"
        } else {
            ""
        };
        let installer_name = if platform.starts_with("windows-") {
            format!("keeppeek-master-{platform}-installer.exe")
        } else if platform.starts_with("macos-") {
            format!("keeppeek-master-{platform}.dmg")
        } else {
            format!("keeppeek-master-{platform}.tar.gz")
        };
        let binary_bytes = b"upgraded-runner-v2-binary";
        let sha = encode_hex(&Sha256::digest(binary_bytes));
        let seed = [0x93_u8; 32];
        let trusted = TrustedSigningKey {
            key_id: "upgrade-304-key".to_owned(),
            public_key_bytes: public_key_from_seed(&seed).unwrap(),
        };
        let manifest_v2 = serde_json::to_vec(
            &sign_manifest(
                ReleaseManifestPayload {
                    schema_version: MANIFEST_SCHEMA_VERSION_V2,
                    channel: UpdateChannel::Main,
                    component: ComponentKind::Core,
                    version: ReleaseVersion::new(0, 2, 0),
                    build_seq: 120,
                    commit_sha: "cafebabe1234".to_owned(),
                    storage_schema: DEFAULT_STORAGE_SCHEMA,
                    runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION + 1,
                    min_supervisor_version: Some(ReleaseVersion::new(0, 2, 0)),
                    platform: platform.clone(),
                    binary_name: ComponentKind::Core.current_binary_file_name().to_owned(),
                    sha256_hex: sha,
                    size_bytes: u64::try_from(binary_bytes.len()).unwrap(),
                    schema_compatibility: SchemaCompatibility::ExpandContract,
                    issued_at_unix_secs: 1_750_000_000,
                    expires_at_unix_secs: 1_760_000_000,
                    signing_key_id: "upgrade-304-key".to_owned(),
                },
                &seed,
            )
            .unwrap(),
        )
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let master_release = serde_json::json!({
            "tag_name": "master",
            "html_url": "https://github.com/xnorpx/keeppeek/releases/tag/master",
            "draft": false,
            "prerelease": true,
            "assets": [
                { "name": format!("keeppeek-master-{platform}.manifest.json"), "browser_download_url": format!("{base}/manifest") },
                { "name": format!("keeppeek-master-{platform}{ext}"), "browser_download_url": format!("{base}/bin") },
                { "name": installer_name, "browser_download_url": "https://evil.example/fake-installer.exe" }
            ]
        });
        let mut routes = HashMap::new();
        routes.insert(
            "/repos/xnorpx/keeppeek/releases/tags/master".to_owned(),
            (
                200,
                vec![("ETag".to_owned(), "\"same-etag-v2\"".to_owned())],
                serde_json::to_vec(&master_release).unwrap(),
            ),
        );
        routes.insert("/manifest".to_owned(), (200, Vec::new(), manifest_v2));
        // 1st check (old supervisor: 2 reqs), 2nd check (upgraded supervisor: 2 reqs, no 304),
        // 3rd check (same upgraded supervisor: 1 req, 304!), 4th check (minor bump: 2 reqs, no 304).
        let server_thread = spawn_bound_mock_server(listener, routes, 7);

        let client = HttpClient::for_loopback_test(base);
        let store = SlotStore::new(&dir);
        let old_opts = ChannelCheckOptions {
            component: ComponentKind::Core,
            channel: UpdateChannel::Main,
            source: ComponentReleaseSource::keeppeek_core(),
            platform,
            supervisor_version: ReleaseVersion::new(0, 1, 0),
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            trusted_keys: vec![trusted],
            now_unix_secs: 1_750_000_000,
        };
        let before_upgrade =
            check_remote_channel_with_transport(&client, &store, &old_opts).unwrap();
        assert!(!before_upgrade.not_modified);
        assert!(before_upgrade.requires_fresh_install);
        assert!(before_upgrade.breaking_runner_reason.is_some());
        assert_eq!(
            before_upgrade.installer_url, None,
            "poisoned non-GitHub installer URL must be rejected at source"
        );
        let persisted_old = store
            .load_state()
            .unwrap()
            .core
            .fetch_cache
            .main_last_check
            .unwrap();
        assert_eq!(
            persisted_old.checked_supervisor_version,
            Some(ReleaseVersion::new(0, 1, 0))
        );
        assert_eq!(
            persisted_old.checked_runner_protocol,
            Some(CURRENT_RUNNER_PROTOCOL_VERSION)
        );

        // After installer upgrades host supervisor to 0.2.0 / protocol v2, same ETag MUST NOT 304.
        let mut upgraded_opts = old_opts;
        upgraded_opts.supervisor_version = ReleaseVersion::new(0, 2, 0);
        upgraded_opts.runner_protocol_version = CURRENT_RUNNER_PROTOCOL_VERSION + 1;
        let after_upgrade =
            check_remote_channel_with_transport(&client, &store, &upgraded_opts).unwrap();
        assert!(!after_upgrade.not_modified);
        assert!(!after_upgrade.requires_fresh_install);
        assert_eq!(after_upgrade.breaking_runner_reason, None);
        assert_eq!(after_upgrade.compatible_build_seq, Some(120));

        // Now that the upgraded supervisor cached a compatible result, repeat check CAN use 304.
        let steady_304 =
            check_remote_channel_with_transport(&client, &store, &upgraded_opts).unwrap();
        assert!(steady_304.not_modified);
        assert!(!steady_304.requires_fresh_install);
        assert_eq!(steady_304.compatible_build_seq, Some(120));

        // Another supervisor version bump skips ETag reuse cleanly.
        upgraded_opts.supervisor_version = ReleaseVersion::new(0, 2, 1);
        let bumped = check_remote_channel_with_transport(&client, &store, &upgraded_opts).unwrap();
        assert!(!bumped.not_modified);
        assert!(!bumped.requires_fresh_install);

        server_thread.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn https_agent_uses_native_tls_without_panicking() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_thread = thread::spawn(move || {
            let _ = listener.accept();
        });

        let agent = HttpClient::build_agent();
        let result = agent.get(&format!("https://127.0.0.1:{port}/")).call();
        let error = result.expect_err(
            "closing loopback TCP listener must fail TLS handshake cleanly without panicking",
        );
        assert!(
            !matches!(error, ureq::Error::StatusCode(_)),
            "expected transport or TLS error from closed listener, got {error:?}"
        );
        server_thread.join().unwrap();
    }
}
