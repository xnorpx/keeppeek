//! Compact HTTPS transport and background worker for Keeppeek Service event signals.
//!
//! Sends exact 109-byte Ed25519-signed `application/octet-stream` payloads or bounded
//! bearer-authenticated `application/json` signals (v1 `<= 256` bytes or E2EE v2 `<= 80 KiB`)
//! to `POST /api/v1/nvr/events` on the hardcoded `KEEPPEEK_PUSH_RELAY_ORIGIN`.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rand::RngExt as _;
use sha2::{Digest as _, Sha256};
use url::{Host, Url};
use uuid::Uuid;

use crate::config::{
    self,
    cloud_notifications::{
        KEEPPEEK_PUSH_RELAY_ORIGIN, PairingAuth, PairingReference, RelayBearerToken, Settings,
        SigningSeed, effective_relay_token_expires_at, extract_jwt_exp,
    },
    secrets_store::SecretsFileFingerprint,
};

use super::{
    cloud_e2ee::{
        E2eeMetadataPlaintext, E2eeRecipient, MAX_SNAPSHOT_JPEG_BYTES, NvrE2eePrivateKey,
        PushAadContext, encode_bounded_jpeg_thumbnail, generate_synthetic_test_jpeg,
        seal_push_payload,
    },
    cloud_limits::{CloudFailureCode, PaceDecision, parse_retry_after_ms},
    cloud_protocol::{
        CANONICAL_BODY_BYTES, MAX_V2_RELAY_SIGNAL_BYTES, SignalEnvelope, encode_json_relay_signal,
        encode_json_relay_signal_v2, sign_signal,
    },
    cloud_state::{
        ClaimedPayload, CloudEventAlias, CloudStateStore, CloudStatusSnapshot, EnqueueOutcome,
        PairingIdentity, PendingCloudContext, PendingCloudIntent, SignalDeliveryOutcome,
        SigningMaterial, StagedAliasInput,
    },
};

/// Path appended to the hardcoded Keeppeek Service origin.
pub const SIGNAL_ENDPOINT_PATH: &str = "/api/v1/nvr/events";

/// Global HTTP timeout for one outbound Keeppeek Service request.
pub const CLOUD_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum response body bytes read and discarded from Keeppeek Service.
pub const CLOUD_MAX_RESPONSE_BYTES: u64 = 4 * 1_024;

/// Maximum sleep between idle worker checks when waiting on the wakeup condvar.
const CLOUD_WORKER_MAX_WAIT: Duration = Duration::from_secs(5);

/// Abstract outbound transport so production HTTPS and deterministic fakes share one worker path.
pub trait SignalTransport: Send + Sync {
    fn send_signal(
        &self,
        service_origin: &str,
        body: &[u8; CANONICAL_BODY_BYTES],
    ) -> SignalDeliveryOutcome;

    /// Sends one bearer-authenticated v1 or E2EE v2 JSON relay signal.
    fn send_bearer_json_signal(
        &self,
        _service_origin: &str,
        _bearer_token: &RelayBearerToken,
        _body: &[u8],
    ) -> SignalDeliveryOutcome {
        SignalDeliveryOutcome::BadRequest
    }
}

/// Production HTTPS transport using `ureq` with zero redirects and strict timeout/response caps.
#[derive(Clone)]
pub struct HttpsSignalTransport {
    agent: ureq::Agent,
    allow_insecure_test_origin: bool,
}

impl HttpsSignalTransport {
    /// Creates a production HTTPS transport locked to `KEEPPEEK_PUSH_RELAY_ORIGIN`.
    pub fn new() -> Self {
        Self::with_timeout(CLOUD_REQUEST_TIMEOUT, false)
    }

    /// Creates a transport with a custom timeout and optional loopback HTTP override for tests.
    pub fn with_timeout(timeout: Duration, allow_insecure_test_origin: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::NativeTls)
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
            allow_insecure_test_origin,
        }
    }

    fn origin_allowed(&self, origin: &str) -> bool {
        if !self.allow_insecure_test_origin {
            return origin == KEEPPEEK_PUSH_RELAY_ORIGIN;
        }
        let Ok(parsed) = Url::parse(origin) else {
            return false;
        };
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return false;
        }
        match parsed.host() {
            Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
    }
}

impl Default for HttpsSignalTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl SignalTransport for HttpsSignalTransport {
    fn send_signal(
        &self,
        service_origin: &str,
        body: &[u8; CANONICAL_BODY_BYTES],
    ) -> SignalDeliveryOutcome {
        if !self.origin_allowed(service_origin) {
            return SignalDeliveryOutcome::BadRequest;
        }
        let endpoint = format!("{service_origin}{SIGNAL_ENDPOINT_PATH}");
        let response = self
            .agent
            .post(&endpoint)
            .header("Content-Type", "application/octet-stream")
            .send(body.as_slice());
        classify_http_result(response)
    }

    fn send_bearer_json_signal(
        &self,
        service_origin: &str,
        bearer_token: &RelayBearerToken,
        body: &[u8],
    ) -> SignalDeliveryOutcome {
        if !self.origin_allowed(service_origin)
            || body.is_empty()
            || body.len() > MAX_V2_RELAY_SIGNAL_BYTES
        {
            return SignalDeliveryOutcome::BadRequest;
        }
        let endpoint = format!("{service_origin}{SIGNAL_ENDPOINT_PATH}");
        let response = self
            .agent
            .post(&endpoint)
            .header("Content-Type", "application/json")
            .header(
                "Authorization",
                &format!("Bearer {}", bearer_token.as_str()),
            )
            .send(body);
        classify_http_result(response)
    }
}

fn classify_http_result(
    response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> SignalDeliveryOutcome {
    response.map_or(SignalDeliveryOutcome::DependencyFailure, |mut response| {
        let status = response.status().as_u16();
        let retry_after_ms = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after_ms);
        // Drain at most CLOUD_MAX_RESPONSE_BYTES and discard raw text to avoid storing provider text.
        let _ = response
            .body_mut()
            .with_config()
            .limit(CLOUD_MAX_RESPONSE_BYTES)
            .read_to_vec();
        classify_http_status(status, retry_after_ms)
    })
}

/// Maps HTTP status codes to the closed Keeppeek Service outcome set.
pub const fn classify_http_status(
    status: u16,
    retry_after_ms: Option<u64>,
) -> SignalDeliveryOutcome {
    match status {
        202 => SignalDeliveryOutcome::Accepted,
        400 => SignalDeliveryOutcome::BadRequest,
        401 | 403 => SignalDeliveryOutcome::CredentialRejected,
        409 => SignalDeliveryOutcome::IntegrityConflict,
        429 => SignalDeliveryOutcome::RateLimited { retry_after_ms },
        503 => SignalDeliveryOutcome::ServiceUnavailable { retry_after_ms },
        _ => SignalDeliveryOutcome::DependencyFailure,
    }
}

/// Outcome returned from an explicit administrator test signal request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestSignalOutcome {
    pub accepted: bool,
    pub cloud_event_id: Option<String>,
    pub next_eligible_at_ms: Option<i64>,
    pub failure: CloudFailureCode,
}

/// Optional camera context and pre-captured JPEG for an E2EE test notification.
#[derive(Clone, Debug, Default)]
pub struct TestSignalContext {
    pub camera_name: Option<String>,
    pub label: Option<String>,
    pub jpeg_bytes: Option<Vec<u8>>,
}

/// Optional resolver returning a bounded JPEG snapshot (`<= MAX_SNAPSHOT_JPEG_BYTES`) for an event.
pub type EventSnapshotResolver = Arc<dyn Fn(&str, &str) -> Option<Vec<u8>> + Send + Sync>;

/// Optional plaintext notification context encrypted end-to-end before leaving the NVR.
#[derive(Clone, Debug, Default)]
pub struct StagedCloudContext {
    pub camera_name: Option<String>,
    pub label: Option<String>,
    pub score: Option<f64>,
    pub attachment_path: Option<String>,
    pub suppress_snapshot: bool,
}

struct PreloadedSnapshot {
    event_id: String,
    source_id: String,
    jpeg_bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
struct StagedCloudEvent {
    logical_id: String,
    rule_id: String,
    event_id: String,
    source_id: String,
    event_revision: u64,
    now_ms: i64,
    coalesced_replacements: u32,
    context: StagedCloudContext,
}

struct CachedBearerToken {
    token_reference: String,
    fingerprint: Option<SecretsFileFingerprint>,
    token: RelayBearerToken,
    jwt_exp: Option<i64>,
}

/// Shared coordinator binding durable cloud state, live configuration, and outbound transport.
#[derive(Clone)]
pub struct CloudSignalRuntime {
    config_path: Arc<PathBuf>,
    settings: Arc<RwLock<Settings>>,
    active_gate: Arc<AtomicBool>,
    // Serializes durable flushes so concurrent callers commit in order.
    flush_lock: Arc<Mutex<()>>,
    staged: Arc<Mutex<Option<StagedCloudEvent>>>,
    cached_bearer: Arc<Mutex<Option<CachedBearerToken>>>,
    wakeup: Arc<(Mutex<bool>, Condvar)>,
    state: CloudStateStore,
    transport: Arc<dyn SignalTransport>,
    snapshot_resolver: Option<EventSnapshotResolver>,
    metrics: Arc<CloudMetrics>,
}

/// Bounded counter-only metrics for cloud signaling (no IDs, URLs, credentials, or text).
#[derive(Debug, Default)]
pub struct CloudMetrics {
    pub signals_enqueued: std::sync::atomic::AtomicU64,
    pub signals_replaced: std::sync::atomic::AtomicU64,
    pub signals_attempted: std::sync::atomic::AtomicU64,
    pub signals_accepted: std::sync::atomic::AtomicU64,
    pub signals_failed: std::sync::atomic::AtomicU64,
    pub signals_suppressed: std::sync::atomic::AtomicU64,
}

/// Immutable snapshot of bounded cloud signaling metrics for Prometheus exposition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloudMetricsSnapshot {
    pub state: Option<super::cloud_limits::CloudState>,
    pub signals_enqueued: u64,
    pub signals_replaced: u64,
    pub signals_attempted: u64,
    pub signals_accepted: u64,
    pub signals_failed: u64,
    pub signals_suppressed: u64,
}

impl CloudSignalRuntime {
    /// Opens durable cloud notification state with the default HTTPS transport.
    pub fn open(
        config_path: PathBuf,
        state_db_path: &Path,
        settings: Settings,
        now_ms: i64,
    ) -> anyhow::Result<Self> {
        Self::open_with_transport(
            config_path,
            state_db_path,
            settings,
            Arc::new(HttpsSignalTransport::with_timeout(
                CLOUD_REQUEST_TIMEOUT,
                crate::config::remote_relay::is_test_loopback_origin_active(),
            )),
            now_ms,
        )
    }

    /// Opens durable cloud notification state with a caller-supplied transport (for tests).
    pub fn open_with_transport(
        config_path: PathBuf,
        state_db_path: &Path,
        settings: Settings,
        transport: Arc<dyn SignalTransport>,
        now_ms: i64,
    ) -> anyhow::Result<Self> {
        settings.validate()?;
        let active = settings.enabled && settings.is_paired();
        let state = CloudStateStore::open(state_db_path, now_ms)?;
        state.reconcile_pairing(pairing_identity(&config_path, &settings)?, now_ms)?;
        Ok(Self {
            config_path: Arc::new(config_path),
            settings: Arc::new(RwLock::new(settings)),
            active_gate: Arc::new(AtomicBool::new(active)),
            flush_lock: Arc::new(Mutex::new(())),
            staged: Arc::new(Mutex::new(None)),
            cached_bearer: Arc::new(Mutex::new(None)),
            wakeup: Arc::new((Mutex::new(false), Condvar::new())),
            state,
            transport,
            snapshot_resolver: None,
            metrics: Arc::new(CloudMetrics::default()),
        })
    }

    /// Attaches an optional bounded event snapshot resolver for E2EE push previews.
    pub fn with_snapshot_resolver(mut self, resolver: EventSnapshotResolver) -> Self {
        self.snapshot_resolver = Some(resolver);
        self
    }

    /// Returns a copy of the current validated settings without resolving secrets.
    pub fn settings(&self) -> Settings {
        self.settings
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces in-memory settings after an atomic configuration commit.
    pub fn apply_settings(&self, next: Settings, now_ms: i64) -> anyhow::Result<()> {
        next.validate()?;
        let next_pairing = pairing_identity(&self.config_path, &next)?;
        let active = next.enabled && next.is_paired();
        self.active_gate.store(active, Ordering::Release);
        *self
            .cached_bearer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .settings
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        self.state.reconcile_pairing(next_pairing, now_ms)?;
        if !active {
            let _flush_guard = self
                .flush_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *self
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            self.state.cancel_pending_on_disable(now_ms)?;
        }
        self.notify_worker();
        Ok(())
    }

    /// Coalesces a matched logical notification in O(1) memory and wakes the worker immediately.
    pub fn stage_logical_event(
        &self,
        logical_id: &str,
        rule_id: &str,
        event_id: &str,
        source_id: &str,
        event_revision: u64,
        now_ms: i64,
    ) -> bool {
        self.stage_logical_event_with_context(
            logical_id,
            rule_id,
            event_id,
            source_id,
            event_revision,
            now_ms,
            StagedCloudContext::default(),
        )
    }

    /// Coalesces a matched logical notification together with optional E2EE context.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the logical notification identity fields plus optional E2EE context"
    )]
    pub fn stage_logical_event_with_context(
        &self,
        logical_id: &str,
        rule_id: &str,
        event_id: &str,
        source_id: &str,
        event_revision: u64,
        now_ms: i64,
        context: StagedCloudContext,
    ) -> bool {
        if !self.active_gate.load(Ordering::Acquire) {
            return false;
        }
        let mut slot = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (replaced, coalesced_replacements) = match slot.as_ref() {
            Some(previous) if previous.logical_id != logical_id => {
                (true, previous.coalesced_replacements.saturating_add(1))
            }
            Some(previous) => (false, previous.coalesced_replacements),
            None => (false, 0),
        };
        *slot = Some(StagedCloudEvent {
            logical_id: logical_id.to_owned(),
            rule_id: rule_id.to_owned(),
            event_id: event_id.to_owned(),
            source_id: source_id.to_owned(),
            event_revision,
            now_ms,
            coalesced_replacements,
            context,
        });
        drop(slot);
        self.metrics
            .signals_enqueued
            .fetch_add(1, Ordering::Relaxed);
        if replaced {
            self.metrics
                .signals_replaced
                .fetch_add(1, Ordering::Relaxed);
            self.metrics
                .signals_suppressed
                .fetch_add(1, Ordering::Relaxed);
        }
        self.notify_worker();
        true
    }

    /// Commits any staged newest-only event into durable Turso storage.
    pub fn flush_staged(&self) -> anyhow::Result<Option<EnqueueOutcome>> {
        let _flush_guard = self
            .flush_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.flush_staged_locked()
    }

    fn flush_staged_locked(&self) -> anyhow::Result<Option<EnqueueOutcome>> {
        let staged = self.take_staged();
        let Some(staged) = staged else {
            return Ok(None);
        };
        if !self.active_gate.load(Ordering::Acquire) {
            return Ok(None);
        }
        let pending_ctx = to_pending_context(&staged.context);
        let outcome = self.state.enqueue_logical_event_with_context(
            &staged.logical_id,
            &staged.rule_id,
            &staged.event_id,
            &staged.source_id,
            staged.event_revision,
            staged.now_ms,
            staged.coalesced_replacements,
            Some(pending_ctx),
        )?;
        self.record_replaced_metric(outcome);
        Ok(Some(outcome))
    }

    /// Synchronously enqueues a matched logical notification into durable cloud state.
    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors the logical notification identity fields needed for alias creation"
    )]
    pub fn enqueue_logical_event(
        &self,
        logical_id: &str,
        rule_id: &str,
        event_id: &str,
        source_id: &str,
        event_revision: u64,
        now_ms: i64,
    ) -> anyhow::Result<Option<EnqueueOutcome>> {
        if !self.active_gate.load(Ordering::Acquire) {
            return Ok(None);
        }
        let _flush_guard = self
            .flush_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.active_gate.load(Ordering::Acquire) {
            return Ok(None);
        }
        let _ = self.flush_staged_locked()?;
        let outcome = self.state.enqueue_logical_event(
            logical_id,
            rule_id,
            event_id,
            source_id,
            event_revision,
            now_ms,
        )?;
        if outcome.queued {
            self.metrics
                .signals_enqueued
                .fetch_add(1, Ordering::Relaxed);
        }
        self.record_replaced_metric(outcome);
        self.notify_worker();
        Ok(Some(outcome))
    }

    /// Runs one bounded claim-send-finish step with fused flush+claim when work is due.
    pub fn step_once(&self, raw_now_ms: i64, jitter_unit_sample: f64) -> anyhow::Result<bool> {
        let current = self.settings();
        if !current.enabled || !current.is_paired() {
            return Ok(false);
        }
        let can_claim = self.state.can_claim_now(true, true, raw_now_ms);
        let (pending_depth, claimed_depth) = self.state.queue_depth();
        if !can_claim {
            if pending_depth == 0 {
                let _ = self.flush_staged()?;
            }
            return Ok(false);
        }
        let has_staged = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some();
        if !has_staged && pending_depth == 0 && claimed_depth == 0 {
            return Ok(false);
        }
        let Some(pairing) = current.pairing_reference()? else {
            return Ok(false);
        };
        let (claimed, bearer_token) = self.flush_and_claim(&pairing, raw_now_ms)?;
        let Some(claimed) = claimed else {
            return Ok(false);
        };
        self.deliver_claimed_attempt(
            claimed,
            &pairing,
            bearer_token.as_ref(),
            raw_now_ms,
            jitter_unit_sample,
        )
    }

    fn flush_and_claim(
        &self,
        pairing: &PairingReference,
        raw_now_ms: i64,
    ) -> anyhow::Result<(
        Option<super::cloud_state::ClaimedAttempt>,
        Option<RelayBearerToken>,
    )> {
        let _flush_guard = self
            .flush_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let staged = self.take_staged();
        let pending_ctx = staged
            .as_ref()
            .map(|item| to_pending_context(&item.context));
        let alias_input = staged.as_ref().map(|item| StagedAliasInput {
            logical_id: &item.logical_id,
            rule_id: &item.rule_id,
            event_id: &item.event_id,
            source_id: &item.source_id,
            event_revision: item.event_revision,
            now_ms: item.now_ms,
            coalesced_replacements: item.coalesced_replacements,
            context: pending_ctx.as_ref(),
        });
        match &pairing.auth {
            PairingAuth::Ed25519 {
                signing_key_version,
                signing_key_reference,
            } => {
                let Ok(seed) = self.resolve_signing_seed(signing_key_reference) else {
                    let _ = self
                        .state
                        .record_test_outcome(SignalDeliveryOutcome::CredentialRejected, raw_now_ms);
                    return Ok((None, None));
                };
                let (enqueued, claimed) = self.state.flush_and_claim_attempt(
                    alias_input,
                    true,
                    SigningMaterial {
                        nvr_id: pairing.nvr_id,
                        signing_key_version: *signing_key_version,
                        seed: seed.as_bytes(),
                    },
                    raw_now_ms,
                )?;
                if let Some(outcome) = enqueued {
                    self.record_replaced_metric(outcome);
                }
                Ok((claimed, None))
            }
            PairingAuth::BearerToken {
                token_reference,
                expires_at,
            } => self.claim_bearer_attempt(
                pairing,
                alias_input,
                token_reference,
                *expires_at,
                raw_now_ms,
            ),
        }
    }

    fn claim_bearer_attempt(
        &self,
        pairing: &PairingReference,
        alias_input: Option<StagedAliasInput<'_>>,
        token_reference: &str,
        expires_at: Option<i64>,
        raw_now_ms: i64,
    ) -> anyhow::Result<(
        Option<super::cloud_state::ClaimedAttempt>,
        Option<RelayBearerToken>,
    )> {
        let now_secs = raw_now_ms.max(0) / 1_000;
        let Ok((token, jwt_exp)) = self.resolve_cached_bearer_token(token_reference) else {
            let _ = self
                .state
                .record_test_outcome(SignalDeliveryOutcome::CredentialRejected, raw_now_ms);
            return Ok((None, None));
        };
        if is_expired(
            effective_relay_token_expires_at(expires_at, jwt_exp),
            now_secs,
        ) {
            return Ok((None, None));
        }
        let preloaded_snapshot =
            self.resolve_claimable_snapshot(alias_input.as_ref(), raw_now_ms)?;
        let encoder = |pending: &PendingCloudIntent, issued_at_secs: u64| {
            self.try_encode_e2ee_pending(
                pairing,
                pending,
                issued_at_secs,
                preloaded_snapshot.as_ref(),
            )
        };
        let (enqueued, claimed) = self.state.flush_and_claim_bearer_attempt_with_encoder(
            alias_input,
            true,
            pairing.nvr_id,
            raw_now_ms,
            &encoder,
        )?;
        if let Some(outcome) = enqueued {
            self.record_replaced_metric(outcome);
        }
        Ok((claimed, Some(token)))
    }

    fn deliver_claimed_attempt(
        &self,
        claimed: super::cloud_state::ClaimedAttempt,
        pairing: &PairingReference,
        bearer_token: Option<&RelayBearerToken>,
        raw_now_ms: i64,
        jitter_unit_sample: f64,
    ) -> anyhow::Result<bool> {
        self.metrics
            .signals_attempted
            .fetch_add(1, Ordering::Relaxed);
        let outcome = match (bearer_token, &claimed.payload) {
            (Some(token), ClaimedPayload::BearerJson(json_body)) => self
                .transport
                .send_bearer_json_signal(&pairing.service_origin, token, json_body),
            (None, ClaimedPayload::Ed25519(canonical_body)) => self
                .transport
                .send_signal(&pairing.service_origin, canonical_body),
            _ => SignalDeliveryOutcome::BadRequest,
        };
        let after = self.settings();
        let still_enabled =
            after.enabled && after.pairing_reference().ok().flatten().as_ref() == Some(pairing);
        let finished = self.state.finish_attempt(
            claimed.cloud_event_id,
            claimed.attempt_ordinal,
            outcome,
            still_enabled,
            raw_now_ms,
            jitter_unit_sample,
        )?;
        if finished.accepted {
            self.metrics
                .signals_accepted
                .fetch_add(1, Ordering::Relaxed);
        } else if finished.terminal {
            self.metrics.signals_failed.fetch_add(1, Ordering::Relaxed);
            self.metrics
                .signals_suppressed
                .fetch_add(1, Ordering::Relaxed);
        }
        tracing::info!(
            event = "cloud_notification_attempt",
            attempt = claimed.attempt_ordinal,
            accepted = finished.accepted,
            terminal = finished.terminal,
            failure = finished.failure.as_str()
        );
        Ok(true)
    }

    /// Sends one separately rate-limited (3/hour) test signal without touching production counts.
    pub fn send_test_signal(&self, raw_now_ms: i64) -> anyhow::Result<TestSignalOutcome> {
        self.send_test_signal_with_context_fn(raw_now_ms, || None)
    }

    /// Sends one test signal, building optional E2EE camera context only after rate limits pass.
    pub fn send_test_signal_with_context_fn<F>(
        &self,
        raw_now_ms: i64,
        build_context: F,
    ) -> anyhow::Result<TestSignalOutcome>
    where
        F: FnOnce() -> Option<TestSignalContext>,
    {
        let current = self.settings();
        let Some(pairing) = (current.enabled && current.is_paired())
            .then(|| current.pairing_reference())
            .transpose()?
            .flatten()
        else {
            return Ok(TestSignalOutcome {
                accepted: false,
                cloud_event_id: None,
                next_eligible_at_ms: None,
                failure: CloudFailureCode::Dependency,
            });
        };
        let now_secs = raw_now_ms.max(0) / 1_000;
        let status = self.status(raw_now_ms);
        if status.state == super::cloud_limits::CloudState::Unavailable {
            return Ok(TestSignalOutcome {
                accepted: false,
                cloud_event_id: None,
                next_eligible_at_ms: None,
                failure: if status.last_failure == CloudFailureCode::Expired {
                    CloudFailureCode::Expired
                } else {
                    CloudFailureCode::CredentialRejected
                },
            });
        }
        if let PairingAuth::BearerToken {
            token_reference,
            expires_at,
        } = &pairing.auth
            && let Ok((_, jwt_exp)) = self.resolve_cached_bearer_token(token_reference)
            && is_expired(
                effective_relay_token_expires_at(*expires_at, jwt_exp),
                now_secs,
            )
        {
            return Ok(TestSignalOutcome {
                accepted: false,
                cloud_event_id: None,
                next_eligible_at_ms: None,
                failure: CloudFailureCode::Expired,
            });
        }
        let (decision, effective_now_ms) = self.state.reserve_test_signal(raw_now_ms)?;
        if let PaceDecision::Delayed {
            next_eligible_at_ms,
            reason,
        } = decision
        {
            return Ok(TestSignalOutcome {
                accepted: false,
                cloud_event_id: None,
                next_eligible_at_ms: Some(next_eligible_at_ms),
                failure: reason,
            });
        }
        let context = if matches!(pairing.auth, PairingAuth::BearerToken { .. })
            && self.e2ee_materials().is_some()
        {
            build_context()
        } else {
            None
        };
        self.send_authenticated_test_signal(&pairing, effective_now_ms, context.as_ref())
    }

    fn dispatch_test_signal(
        &self,
        pairing: &PairingReference,
        issued_at_secs: u64,
        context: Option<&TestSignalContext>,
    ) -> anyhow::Result<Option<(String, SignalDeliveryOutcome)>> {
        let cloud_event_id = *Uuid::new_v4().as_bytes();
        let cloud_event_id_text = Uuid::from_bytes(cloud_event_id).hyphenated().to_string();
        match &pairing.auth {
            PairingAuth::Ed25519 {
                signing_key_version,
                signing_key_reference,
            } => {
                let Ok(seed) = self.resolve_signing_seed(signing_key_reference) else {
                    return Ok(None);
                };
                let body = sign_signal(
                    SignalEnvelope {
                        nvr_id: pairing.nvr_id,
                        cloud_event_id,
                        issued_at_secs,
                        signing_key_version: *signing_key_version,
                    },
                    seed.as_bytes(),
                )?;
                self.metrics
                    .signals_attempted
                    .fetch_add(1, Ordering::Relaxed);
                Ok(Some((
                    cloud_event_id_text,
                    self.transport.send_signal(&pairing.service_origin, &body),
                )))
            }
            PairingAuth::BearerToken {
                token_reference, ..
            } => {
                let Ok((token, _)) = self.resolve_cached_bearer_token(token_reference) else {
                    return Ok(None);
                };
                let body = self
                    .try_encode_e2ee_test(pairing, cloud_event_id, issued_at_secs, context)
                    .map_or_else(
                        || encode_json_relay_signal(pairing.nvr_id, cloud_event_id, issued_at_secs),
                        Ok,
                    )?;
                self.metrics
                    .signals_attempted
                    .fetch_add(1, Ordering::Relaxed);
                Ok(Some((
                    cloud_event_id_text,
                    self.transport
                        .send_bearer_json_signal(&pairing.service_origin, &token, &body),
                )))
            }
        }
    }

    fn send_authenticated_test_signal(
        &self,
        pairing: &PairingReference,
        effective_now_ms: i64,
        context: Option<&TestSignalContext>,
    ) -> anyhow::Result<TestSignalOutcome> {
        let issued_at_secs = u64::try_from(effective_now_ms.max(0) / 1_000)
            .expect("non-negative Unix seconds must fit in u64");
        let Some((cloud_event_id, outcome)) =
            self.dispatch_test_signal(pairing, issued_at_secs, context)?
        else {
            let failure = self
                .state
                .record_test_outcome(SignalDeliveryOutcome::CredentialRejected, effective_now_ms)?;
            return Ok(TestSignalOutcome {
                accepted: false,
                cloud_event_id: None,
                next_eligible_at_ms: None,
                failure,
            });
        };
        let failure = self.state.record_test_outcome(outcome, effective_now_ms)?;
        let accepted = outcome == SignalDeliveryOutcome::Accepted;
        if accepted {
            self.metrics
                .signals_accepted
                .fetch_add(1, Ordering::Relaxed);
        } else {
            self.metrics.signals_failed.fetch_add(1, Ordering::Relaxed);
        }
        let next_eligible_at_ms = match outcome {
            SignalDeliveryOutcome::RateLimited {
                retry_after_ms: Some(delay),
            }
            | SignalDeliveryOutcome::ServiceUnavailable {
                retry_after_ms: Some(delay),
            } => Some(effective_now_ms.saturating_add(i64::try_from(delay).unwrap_or(i64::MAX))),
            _ => None,
        };
        Ok(TestSignalOutcome {
            accepted,
            cloud_event_id: Some(cloud_event_id),
            next_eligible_at_ms,
            failure,
        })
    }

    /// Resolves one opaque 16-byte `cloud_event_id` when cloud previews are enabled.
    pub fn resolve_alias(
        &self,
        cloud_event_id: &[u8; 16],
        raw_now_ms: i64,
    ) -> anyhow::Result<Option<CloudEventAlias>> {
        let _ = self.flush_staged()?;
        self.state.resolve_alias(cloud_event_id, raw_now_ms)
    }

    /// Returns the stricter expiry timestamp (`min(config, jwt.exp)`) for bearer mode.
    pub fn effective_token_expires_at(&self) -> Option<i64> {
        let current = self.settings();
        let token_ref = current.relay_token.as_deref()?;
        let jwt_exp = self
            .resolve_cached_bearer_token(token_ref)
            .ok()
            .and_then(|(_, exp)| exp);
        effective_relay_token_expires_at(current.relay_token_expires_at, jwt_exp)
    }

    /// Returns the bounded health and suppression snapshot for status reporting.
    pub fn status(&self, raw_now_ms: i64) -> CloudStatusSnapshot {
        let _ = self.flush_staged();
        let current = self.settings();
        let now_secs = raw_now_ms.max(0) / 1_000;
        let token_expired = current.relay_token.as_deref().is_some_and(|token_ref| {
            let jwt_exp = self
                .resolve_cached_bearer_token(token_ref)
                .ok()
                .and_then(|(_, exp)| exp);
            is_expired(
                effective_relay_token_expires_at(current.relay_token_expires_at, jwt_exp),
                now_secs,
            )
        });
        self.state.status_snapshot_with_expiry(
            current.enabled,
            current.is_paired(),
            token_expired,
            raw_now_ms,
        )
    }

    /// Returns a bounded counter snapshot for Prometheus metrics exposition.
    pub fn metrics_snapshot(&self, raw_now_ms: i64) -> CloudMetricsSnapshot {
        let status = self.status(raw_now_ms);
        CloudMetricsSnapshot {
            state: Some(status.state),
            signals_enqueued: self.metrics.signals_enqueued.load(Ordering::Relaxed),
            signals_replaced: self.metrics.signals_replaced.load(Ordering::Relaxed),
            signals_attempted: self.metrics.signals_attempted.load(Ordering::Relaxed),
            signals_accepted: self.metrics.signals_accepted.load(Ordering::Relaxed),
            signals_failed: self.metrics.signals_failed.load(Ordering::Relaxed),
            signals_suppressed: self.metrics.signals_suppressed.load(Ordering::Relaxed),
        }
    }

    /// Returns direct access to the durable store for queue-depth inspection in tests.
    pub const fn store(&self) -> &CloudStateStore {
        &self.state
    }

    fn take_staged(&self) -> Option<StagedCloudEvent> {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    fn record_replaced_metric(&self, outcome: EnqueueOutcome) {
        if outcome.replaced_previous {
            self.metrics
                .signals_replaced
                .fetch_add(1, Ordering::Relaxed);
            self.metrics
                .signals_suppressed
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn notify_worker(&self) {
        let (lock, condvar) = &*self.wakeup;
        let mut notified = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *notified = true;
        drop(notified);
        condvar.notify_all();
    }

    fn wait_for_work(&self, max_wait: Duration) {
        let (lock, condvar) = &*self.wakeup;
        let guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut guard, _) = condvar
            .wait_timeout_while(guard, max_wait, |notified| !*notified)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = false;
    }

    fn next_wait_duration(&self, raw_now_ms: i64) -> Duration {
        let current = self.settings();
        self.state
            .next_wakeup_at_ms(current.enabled, current.is_paired(), raw_now_ms)
            .map_or(CLOUD_WORKER_MAX_WAIT, |wake_at| {
                let delta_ms = wake_at.saturating_sub(raw_now_ms).max(0);
                let wait = u64::try_from(delta_ms).unwrap_or(u64::MAX);
                Duration::from_millis(wait).min(CLOUD_WORKER_MAX_WAIT)
            })
    }

    /// Resolves and returns the NVR static X25519 public key when configured.
    pub fn e2ee_public_key_b64url(&self) -> Option<String> {
        let key_ref = self.settings().e2ee_private_key?;
        self.resolve_e2ee_key(&key_ref)
            .ok()
            .map(|key| key.public_key_b64url())
    }

    fn resolve_e2ee_key(&self, key_reference: &str) -> anyhow::Result<NvrE2eePrivateKey> {
        let resolved = zeroize::Zeroizing::new(config::resolve_secret_references(
            &self.config_path,
            key_reference,
        )?);
        NvrE2eePrivateKey::parse_b64url(&resolved)
    }

    fn e2ee_materials(&self) -> Option<(NvrE2eePrivateKey, Vec<E2eeRecipient>, bool, bool)> {
        let current = self.settings();
        if !current.encrypted_details_enabled && !current.encrypted_snapshots_enabled {
            return None;
        }
        let key_ref = current.e2ee_private_key.as_deref()?;
        if current.e2ee_recipients.is_empty() {
            return None;
        }
        let nvr_key = self.resolve_e2ee_key(key_ref).ok()?;
        let mut recipients = Vec::with_capacity(current.e2ee_recipients.len());
        for entry in &current.e2ee_recipients {
            if let Ok(parsed) = E2eeRecipient::from_public_key_b64url(&entry.public_key) {
                recipients.push(parsed);
            }
        }
        if recipients.is_empty() {
            return None;
        }
        Some((
            nvr_key,
            recipients,
            current.encrypted_details_enabled,
            current.encrypted_snapshots_enabled,
        ))
    }

    fn seal_v2_relay_body(
        nvr_key: &NvrE2eePrivateKey,
        recipients: &[E2eeRecipient],
        pairing: &PairingReference,
        cloud_event_id: [u8; 16],
        issued_at_secs: u64,
        meta: &E2eeMetadataPlaintext,
        jpeg: Option<&[u8]>,
    ) -> Option<Vec<u8>> {
        let issued_i64 = i64::try_from(issued_at_secs).ok()?;
        let sealed = match seal_push_payload(
            nvr_key,
            recipients,
            PushAadContext {
                nvr_id: pairing.nvr_id,
                cloud_event_id,
                issued_at: issued_i64,
            },
            meta,
            jpeg,
        ) {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(
                    event = "cloud_notification_e2ee_seal_failed",
                    error = %error,
                    "falling back to v1 wake signal"
                );
                return None;
            }
        };
        match encode_json_relay_signal_v2(pairing.nvr_id, cloud_event_id, issued_at_secs, &sealed) {
            Ok(body) => Some(body),
            Err(error) => {
                tracing::warn!(
                    event = "cloud_notification_e2ee_encode_failed",
                    error = %error,
                    "falling back to v1 wake signal"
                );
                None
            }
        }
    }

    fn resolve_claimable_snapshot(
        &self,
        alias_input: Option<&StagedAliasInput<'_>>,
        raw_now_ms: i64,
    ) -> anyhow::Result<Option<PreloadedSnapshot>> {
        let current = self.settings();
        if !current.encrypted_snapshots_enabled
            || current.e2ee_recipients.is_empty()
            || current.e2ee_private_key.is_none()
        {
            return Ok(None);
        }
        let Some(target) = self
            .state
            .peek_claimable_snapshot_target(alias_input, raw_now_ms)?
        else {
            return Ok(None);
        };
        let from_attachment = target
            .attachment_path
            .as_deref()
            .and_then(|path| encode_bounded_jpeg_thumbnail(Path::new(path)).ok());
        let jpeg_bytes = from_attachment.or_else(|| {
            let resolver = self.snapshot_resolver.as_ref()?;
            resolver(&target.event_id, &target.source_id)
                .filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_SNAPSHOT_JPEG_BYTES)
        });
        Ok(jpeg_bytes.map(|jpeg_bytes| PreloadedSnapshot {
            event_id: target.event_id,
            source_id: target.source_id,
            jpeg_bytes,
        }))
    }

    fn try_encode_e2ee_pending(
        &self,
        pairing: &PairingReference,
        pending: &PendingCloudIntent,
        issued_at_secs: u64,
        preloaded_snapshot: Option<&PreloadedSnapshot>,
    ) -> Option<Vec<u8>> {
        let (nvr_key, recipients, include_details, include_snapshots) = self.e2ee_materials()?;
        let issued_i64 = i64::try_from(issued_at_secs).ok()?;
        let ctx = pending.context.as_ref();
        let (camera_name, label, score, meta_event_id) = if include_details {
            let camera = ctx
                .and_then(|c| c.camera_name.as_deref())
                .or(pending.source_id.as_deref())
                .unwrap_or("KeepPeek Camera");
            let event_label = ctx
                .and_then(|c| c.label.as_deref())
                .unwrap_or("Activity detected");
            (
                Some(camera.chars().take(64).collect()),
                Some(event_label.chars().take(128).collect()),
                ctx.and_then(|c| c.score_bits)
                    .map(f64::from_bits)
                    .filter(|score| score.is_finite()),
                pending
                    .event_id
                    .as_deref()
                    .map(|id| id.chars().take(64).collect()),
            )
        } else {
            (None, None, None, None)
        };
        let suppress_snapshot = ctx.is_some_and(|c| c.suppress_snapshot);
        let jpeg = if include_snapshots && !suppress_snapshot {
            let preloaded = preloaded_snapshot.filter(|snap| {
                pending.event_id.as_deref() == Some(snap.event_id.as_str())
                    && pending.source_id.as_deref() == Some(snap.source_id.as_str())
            });
            preloaded.map(|snap| snap.jpeg_bytes.clone()).or_else(|| {
                ctx.and_then(|c| c.attachment_path.as_deref())
                    .and_then(|path| encode_bounded_jpeg_thumbnail(Path::new(path)).ok())
            })
        } else {
            None
        };
        let meta = E2eeMetadataPlaintext {
            camera_name,
            label,
            score,
            occurred_at: issued_i64,
            event_id: meta_event_id,
            blob: None,
        };
        Self::seal_v2_relay_body(
            &nvr_key,
            &recipients,
            pairing,
            pending.cloud_event_id,
            issued_at_secs,
            &meta,
            jpeg.as_deref(),
        )
    }

    fn try_encode_e2ee_test(
        &self,
        pairing: &PairingReference,
        cloud_event_id: [u8; 16],
        issued_at_secs: u64,
        context: Option<&TestSignalContext>,
    ) -> Option<Vec<u8>> {
        let (nvr_key, recipients, include_details, include_snapshots) = self.e2ee_materials()?;
        let issued_i64 = i64::try_from(issued_at_secs).ok()?;
        let (camera_name, label, event_id) = if include_details {
            let camera = context
                .and_then(|ctx| ctx.camera_name.as_deref())
                .unwrap_or("KeepPeek Test Camera");
            let event_label = context
                .and_then(|ctx| ctx.label.as_deref())
                .unwrap_or("Peekaboo");
            (
                Some(camera.chars().take(64).collect()),
                Some(event_label.chars().take(128).collect()),
                Some("test".to_owned()),
            )
        } else {
            (None, None, None)
        };
        let jpeg = if include_snapshots {
            context
                .and_then(|ctx| ctx.jpeg_bytes.as_deref())
                .filter(|bytes| !bytes.is_empty() && bytes.len() <= MAX_SNAPSHOT_JPEG_BYTES)
                .map(ToOwned::to_owned)
                .or_else(|| generate_synthetic_test_jpeg().ok())
        } else {
            None
        };
        let meta = E2eeMetadataPlaintext {
            camera_name,
            label,
            score: None,
            occurred_at: issued_i64,
            event_id,
            blob: None,
        };
        Self::seal_v2_relay_body(
            &nvr_key,
            &recipients,
            pairing,
            cloud_event_id,
            issued_at_secs,
            &meta,
            jpeg.as_deref(),
        )
    }

    fn resolve_signing_seed(&self, signing_key_reference: &str) -> anyhow::Result<SigningSeed> {
        let resolved = config::resolve_secret_references(&self.config_path, signing_key_reference)?;
        SigningSeed::parse(&resolved)
    }

    fn resolve_cached_bearer_token(
        &self,
        token_reference: &str,
    ) -> anyhow::Result<(RelayBearerToken, Option<i64>)> {
        let secrets_file = config::secrets_path(&self.config_path);
        let fingerprint = config::secrets_store::secrets_file_fingerprint(&secrets_file)
            .ok()
            .flatten();
        {
            let guard = self
                .cached_bearer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = guard.as_ref()
                && cached.token_reference == token_reference
                && cached.fingerprint == fingerprint
            {
                return Ok((cached.token.clone(), cached.jwt_exp));
            }
        }
        let resolved = config::resolve_secret_references(&self.config_path, token_reference)?;
        let token = RelayBearerToken::parse(&resolved)?;
        let jwt_exp = extract_jwt_exp(token.as_str());
        let mut guard = self
            .cached_bearer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(CachedBearerToken {
            token_reference: token_reference.to_owned(),
            fingerprint,
            token: token.clone(),
            jwt_exp,
        });
        drop(guard);
        Ok((token, jwt_exp))
    }
}

fn to_pending_context(context: &StagedCloudContext) -> PendingCloudContext {
    PendingCloudContext {
        camera_name: context.camera_name.clone(),
        label: context.label.clone(),
        score_bits: context
            .score
            .filter(|score| score.is_finite())
            .map(f64::to_bits),
        attachment_path: context.attachment_path.clone(),
        suppress_snapshot: context.suppress_snapshot,
    }
}

fn is_expired(effective_expires_at: Option<i64>, now_secs: i64) -> bool {
    effective_expires_at.is_some_and(|exp| now_secs >= exp)
}

/// Dedicated background worker loop for Keeppeek Service signals, isolated from other channels.
pub struct CloudSignalWorker {
    shutdown: Arc<AtomicBool>,
    wakeup: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CloudSignalWorker {
    /// Spawns one bounded worker thread woken immediately via `Condvar` when events stage.
    pub fn start(runtime: CloudSignalRuntime) -> anyhow::Result<Self> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let wakeup = Arc::clone(&runtime.wakeup);
        let thread = std::thread::Builder::new()
            .name("notification-keeppeek-service".to_owned())
            .spawn(move || {
                while !worker_shutdown.load(Ordering::Acquire) {
                    let jitter: f64 = rand::rng().random_range(0.0..=1.0);
                    match runtime.step_once(unix_time_ms(), jitter) {
                        Ok(true) => {}
                        Ok(false) => {
                            let wait = runtime.next_wait_duration(unix_time_ms());
                            runtime.wait_for_work(wait);
                        }
                        Err(error) => {
                            tracing::warn!(
                                event = "cloud_notification_worker_error",
                                error = %error,
                                "cloud notification worker step failed"
                            );
                            runtime.wait_for_work(CLOUD_WORKER_MAX_WAIT);
                        }
                    }
                }
                let _ = runtime.flush_staged();
            })?;
        Ok(Self {
            shutdown,
            wakeup,
            thread: Some(thread),
        })
    }

    /// Signals the worker thread to exit and waits for bounded termination.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let (lock, condvar) = &*self.wakeup;
        let mut notified = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *notified = true;
        drop(notified);
        condvar.notify_all();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("cloud notification worker thread panicked");
        }
    }
}

impl Drop for CloudSignalWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

const CREDENTIAL_FINGERPRINT_DOMAIN: &[u8] = b"keeppeek.cloud-credential-fingerprint.v1\0";

fn credential_fingerprint(config_path: &Path, auth: &PairingAuth) -> Option<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(CREDENTIAL_FINGERPRINT_DOMAIN);
    match auth {
        PairingAuth::Ed25519 {
            signing_key_reference,
            ..
        } => {
            let resolved =
                config::resolve_secret_references(config_path, signing_key_reference).ok()?;
            let seed = SigningSeed::parse(&resolved).ok()?;
            hasher.update(b"ed25519\0");
            hasher.update(seed.as_bytes());
        }
        PairingAuth::BearerToken {
            token_reference, ..
        } => {
            let resolved = config::resolve_secret_references(config_path, token_reference).ok()?;
            let token = RelayBearerToken::parse(&resolved).ok()?;
            hasher.update(b"bearer\0");
            hasher.update(token.as_str().as_bytes());
        }
    }
    Some(hasher.finalize().into())
}

fn pairing_identity(
    config_path: &Path,
    settings: &Settings,
) -> anyhow::Result<Option<PairingIdentity>> {
    Ok(settings.pairing_reference()?.map(|pairing| {
        let signing_key_version = match &pairing.auth {
            PairingAuth::Ed25519 {
                signing_key_version,
                ..
            } => *signing_key_version,
            PairingAuth::BearerToken { .. } => 0,
        };
        let credential_fingerprint = credential_fingerprint(config_path, &pairing.auth);
        PairingIdentity {
            service_origin: pairing.service_origin,
            nvr_id: pairing.nvr_id,
            signing_key_version,
            signing_key_ref: settings.signing_key.clone(),
            relay_token_ref: settings.relay_token.clone(),
            credential_fingerprint,
        }
    }))
}

/// Formats a concise title and summary for an automatic supervisor upgrade downgrade alert.
#[must_use]
pub fn format_rollback_alert(
    failed_slot: &str,
    restored_slot: Option<&str>,
    reason: &str,
) -> (String, String) {
    let title = "KeepPeek Upgrade Downgraded".to_owned();
    let target = restored_slot.unwrap_or("installed fallback");
    let short_reason: String = reason.trim().chars().take(64).collect();
    let summary = if short_reason.is_empty() {
        format!("Rolled back {failed_slot} to {target}")
    } else {
        format!("Rolled back {failed_slot} to {target}: {short_reason}")
    };
    (title, summary)
}

/// Sends one direct, best-effort KeepPeek Plus alert signal to all paired devices without opening
/// the notification database.
///
/// Leniently reads `[cloud_notifications]` from `config_path` so unknown keys in other sections do
/// not prevent delivery. Returns `Ok(true)` when the relay returns `202 Accepted`.
pub fn send_direct_system_alert(
    config_path: &Path,
    title: &str,
    summary: &str,
    event_id: &str,
) -> anyhow::Result<bool> {
    let Some(settings) = load_lenient_cloud_settings(config_path) else {
        return Ok(false);
    };
    let transport = HttpsSignalTransport::with_timeout(
        CLOUD_REQUEST_TIMEOUT,
        crate::config::remote_relay::is_test_loopback_origin_active(),
    );
    send_direct_system_alert_with_transport(
        config_path,
        &settings,
        title,
        summary,
        event_id,
        &transport,
    )
}

/// Sends one direct KeepPeek Plus alert signal using an explicit [`SignalTransport`].
pub fn send_direct_system_alert_with_transport(
    config_path: &Path,
    settings: &Settings,
    title: &str,
    summary: &str,
    event_id: &str,
    transport: &dyn SignalTransport,
) -> anyhow::Result<bool> {
    if !settings.enabled || !settings.is_paired() {
        return Ok(false);
    }
    let Some(pairing) = settings.pairing_reference()? else {
        return Ok(false);
    };
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let now_i64 = i64::try_from(now_secs).unwrap_or(i64::MAX);
    let cloud_event_id = *Uuid::new_v4().as_bytes();
    let outcome = match &pairing.auth {
        PairingAuth::Ed25519 {
            signing_key_version,
            signing_key_reference,
        } => {
            let resolved = zeroize::Zeroizing::new(config::resolve_secret_references(
                config_path,
                signing_key_reference,
            )?);
            let seed = SigningSeed::parse(&resolved)?;
            let body = sign_signal(
                SignalEnvelope {
                    nvr_id: pairing.nvr_id,
                    cloud_event_id,
                    issued_at_secs: now_secs,
                    signing_key_version: *signing_key_version,
                },
                seed.as_bytes(),
            )?;
            transport.send_signal(&pairing.service_origin, &body)
        }
        PairingAuth::BearerToken {
            token_reference,
            expires_at,
        } => {
            let resolved = zeroize::Zeroizing::new(config::resolve_secret_references(
                config_path,
                token_reference,
            )?);
            let token = RelayBearerToken::parse(&resolved)?;
            let jwt_exp = extract_jwt_exp(token.as_str());
            if is_expired(
                effective_relay_token_expires_at(*expires_at, jwt_exp),
                now_i64,
            ) {
                return Ok(false);
            }
            let body = try_seal_direct_system_alert(
                config_path,
                settings,
                &pairing,
                cloud_event_id,
                now_secs,
                title,
                summary,
                event_id,
            )
            .map_or_else(
                || encode_json_relay_signal(pairing.nvr_id, cloud_event_id, now_secs),
                Ok,
            )?;
            transport.send_bearer_json_signal(&pairing.service_origin, &token, &body)
        }
    };
    Ok(outcome == SignalDeliveryOutcome::Accepted)
}

#[expect(
    clippy::too_many_arguments,
    reason = "direct system alert sealing forwards explicit borrowed metadata fields"
)]
fn try_seal_direct_system_alert(
    config_path: &Path,
    settings: &Settings,
    pairing: &PairingReference,
    cloud_event_id: [u8; 16],
    issued_at_secs: u64,
    title: &str,
    summary: &str,
    event_id: &str,
) -> Option<Vec<u8>> {
    if !settings.encrypted_details_enabled && !settings.encrypted_snapshots_enabled {
        return None;
    }
    let key_ref = settings.e2ee_private_key.as_deref()?;
    if settings.e2ee_recipients.is_empty() {
        return None;
    }
    let resolved_key =
        zeroize::Zeroizing::new(config::resolve_secret_references(config_path, key_ref).ok()?);
    let nvr_key = NvrE2eePrivateKey::parse_b64url(&resolved_key).ok()?;
    let mut recipients = Vec::with_capacity(settings.e2ee_recipients.len());
    for entry in &settings.e2ee_recipients {
        if let Ok(parsed) = E2eeRecipient::from_public_key_b64url(&entry.public_key) {
            recipients.push(parsed);
        }
    }
    if recipients.is_empty() {
        return None;
    }
    let meta = E2eeMetadataPlaintext {
        camera_name: Some(title.chars().take(64).collect()),
        label: Some(summary.chars().take(128).collect()),
        score: None,
        occurred_at: i64::try_from(issued_at_secs).ok()?,
        event_id: Some(event_id.chars().take(64).collect()),
        blob: None,
    };
    CloudSignalRuntime::seal_v2_relay_body(
        &nvr_key,
        &recipients,
        pairing,
        cloud_event_id,
        issued_at_secs,
        &meta,
        None,
    )
}

fn load_lenient_cloud_settings(config_path: &Path) -> Option<Settings> {
    let text = std::fs::read_to_string(config_path).ok()?;
    let table: toml::Table = toml::from_str(&text).ok()?;
    let section = table.get("cloud_notifications")?.clone();
    section.try_into::<Settings>().ok()
}

fn unix_time_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tls_provider_tests {
    use super::*;

    #[test]
    fn http_relay_transport_uses_native_tls_for_https_without_panicking() {
        // Reserve and drop a loopback listener so the HTTPS connect fails fast instead of hanging.
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let transport = HttpsSignalTransport::with_timeout(Duration::from_secs(2), true);
        let result = transport
            .agent
            .get(&format!("https://127.0.0.1:{port}/"))
            .call();
        assert!(
            result.is_err(),
            "closed loopback HTTPS port must return a transport error without panicking"
        );
    }

    struct CaptureSignalTransport {
        captured: Mutex<Vec<Vec<u8>>>,
    }

    impl SignalTransport for CaptureSignalTransport {
        fn send_signal(
            &self,
            _service_origin: &str,
            body: &[u8; CANONICAL_BODY_BYTES],
        ) -> SignalDeliveryOutcome {
            self.captured.lock().unwrap().push(body.to_vec());
            SignalDeliveryOutcome::Accepted
        }

        fn send_bearer_json_signal(
            &self,
            _service_origin: &str,
            _bearer_token: &RelayBearerToken,
            body: &[u8],
        ) -> SignalDeliveryOutcome {
            self.captured.lock().unwrap().push(body.to_vec());
            SignalDeliveryOutcome::Accepted
        }
    }

    #[test]
    fn direct_system_alert_delivers_e2ee_signal_to_all_paired_keeppeek_plus_devices() {
        use crate::config::cloud_notifications::{
            E2eeRecipientConfig, KEEPPEEK_PUSH_E2EE_SECRET_REF, KEEPPEEK_PUSH_RELAY_SECRET_REF,
        };
        use crate::notifications::cloud_e2ee::{X25519_KEY_BYTES, open_push_payload};

        let dir = std::env::temp_dir().join(format!(
            "keeppeek-direct-alert-{}",
            Uuid::new_v4().hyphenated()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.toml");
        let secrets_path = dir.join("secrets.toml");

        let nvr_key = NvrE2eePrivateKey::generate().unwrap();
        let nvr_pub = E2eeRecipient::from_public_key_b64url(&nvr_key.public_key_b64url())
            .unwrap()
            .public_key;
        let dev1_raw = [0x11_u8; X25519_KEY_BYTES];
        let dev2_raw = [0x22_u8; X25519_KEY_BYTES];
        let dev1_key = NvrE2eePrivateKey::from_raw_bytes(dev1_raw).unwrap();
        let dev2_key = NvrE2eePrivateKey::from_raw_bytes(dev2_raw).unwrap();
        let dev1 = E2eeRecipient::from_public_key_b64url(&dev1_key.public_key_b64url()).unwrap();
        let dev2 = E2eeRecipient::from_public_key_b64url(&dev2_key.public_key_b64url()).unwrap();
        let nvr_id_uuid = Uuid::new_v4();

        std::fs::write(
            &secrets_path,
            format!(
                "KEEPPEEK_PUSH_RELAY_TOKEN = \"relay-test-token-1234567890\"\n\
                 KEEPPEEK_PUSH_E2EE_PRIVATE_KEY = \"{}\"\n",
                nvr_key.to_b64url().as_str()
            ),
        )
        .unwrap();
        // Include an unknown future section to prove lenient loading succeeds during drift.
        std::fs::write(
            &config_path,
            format!(
                "[future_unknown_section]\n\
                 enabled = true\n\
                 \n\
                 [cloud_notifications]\n\
                 enabled = true\n\
                 encrypted_details_enabled = true\n\
                 nvr_id = \"{nvr_id_uuid}\"\n\
                 relay_token = \"{KEEPPEEK_PUSH_RELAY_SECRET_REF}\"\n\
                 e2ee_private_key = \"{KEEPPEEK_PUSH_E2EE_SECRET_REF}\"\n\
                 \n\
                 [[cloud_notifications.e2ee_recipients]]\n\
                 key_id = \"{}\"\n\
                 public_key = \"{}\"\n\
                 \n\
                 [[cloud_notifications.e2ee_recipients]]\n\
                 key_id = \"{}\"\n\
                 public_key = \"{}\"\n",
                dev1.key_id_hex(),
                dev1.public_key_b64url(),
                dev2.key_id_hex(),
                dev2.public_key_b64url(),
            ),
        )
        .unwrap();

        let settings = load_lenient_cloud_settings(&config_path).expect("lenient settings load");
        assert_eq!(
            settings.e2ee_recipients,
            vec![
                E2eeRecipientConfig {
                    key_id: dev1.key_id_hex(),
                    public_key: dev1.public_key_b64url(),
                },
                E2eeRecipientConfig {
                    key_id: dev2.key_id_hex(),
                    public_key: dev2.public_key_b64url(),
                },
            ]
        );

        let transport = CaptureSignalTransport {
            captured: Mutex::new(Vec::new()),
        };
        let (title, summary) = format_rollback_alert(
            "main-0.1.0+478-07d59acbe11b52ba",
            Some("main-0.1.0+476-eb3123c3331a17ab"),
            "server failed HTTP health probe",
        );
        let accepted = send_direct_system_alert_with_transport(
            &config_path,
            &settings,
            &title,
            &summary,
            "rb-test-1",
            &transport,
        )
        .unwrap();
        assert!(accepted);

        let bodies = transport.captured.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        let payload: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
        assert_eq!(payload["v"], 2);
        let enc = payload["enc"].as_str().expect("v2 E2EE envelope");
        let event_uuid = Uuid::parse_str(payload["cloud_event_id"].as_str().unwrap()).unwrap();
        let issued_at = payload["issued_at"].as_i64().unwrap();
        let aad = PushAadContext {
            nvr_id: *nvr_id_uuid.as_bytes(),
            cloud_event_id: *event_uuid.as_bytes(),
            issued_at,
        };

        // Both paired KeepPeek Plus devices must be able to decrypt the downgrade alert.
        for device_raw in [&dev1_raw, &dev2_raw] {
            let (meta, _, _) = open_push_payload(enc, device_raw, &nvr_pub, aad)
                .expect("each paired device must decrypt the alert");
            assert_eq!(
                meta.camera_name.as_deref(),
                Some("KeepPeek Upgrade Downgraded")
            );
            assert!(
                meta.label
                    .as_deref()
                    .is_some_and(|text| text.contains("main-0.1.0+478") && text.contains("476"))
            );
            assert_eq!(meta.event_id.as_deref(), Some("rb-test-1"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
