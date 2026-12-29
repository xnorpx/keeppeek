use super::{CameraEntry, ControlCommandError, ServerState};
use crate::{
    api::proto::{self, ok as control_ok},
    cameras::{
        CameraBackend, CameraConfig, OnvifProbeError, OnvifProbeFailureKind,
        probe_onvif_camera_with_deadline,
        reolink::{ReolinkClient, ReolinkLoginError},
    },
    config,
    rtsp::{RtspStatusError, probe_rtsp_login},
};
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

const CAMERA_LOGIN_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const SUMMARY_MAX_BYTES: usize = 256;

struct SavedCredentials {
    username: Zeroizing<String>,
    password: Zeroizing<String>,
    uid: Option<Zeroizing<String>>,
}

struct ProbeOutcome {
    ok: bool,
    method: proto::CameraLoginProbeMethod,
    failure_kind: proto::CameraLoginProbeFailureKind,
    summary: String,
}

enum ReolinkAttempt {
    Success,
    Stop(ProbeOutcome),
    Unreachable,
}

enum OnvifAttempt {
    Success,
    Stop(ProbeOutcome),
    Unreachable(ProbeOutcome),
}

pub(super) fn probe_camera_login(
    state: &ServerState,
    request: proto::ProbeCameraLogin,
) -> Result<control_ok::Result, ControlCommandError> {
    probe_camera_login_with_timeout(state, request, CAMERA_LOGIN_PROBE_TIMEOUT)
}

fn probe_camera_login_with_timeout(
    state: &ServerState,
    request: proto::ProbeCameraLogin,
    timeout: Duration,
) -> Result<control_ok::Result, ControlCommandError> {
    let source_id = request.source_id.trim();
    if source_id.is_empty() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "camera login probe requires a camera source_id",
        ));
    }
    let camera = state
        .camera_entries()
        .into_iter()
        .find(|entry| entry.info.id == source_id)
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::NotFound,
                404,
                format!("configured camera '{source_id}' was not found"),
            )
        })?;
    let credentials = resolve_saved_credentials(state, &camera.configuration)?;
    let redaction_terms = collect_redaction_terms(
        &credentials.username,
        &credentials.password,
        credentials.uid.as_deref().map(String::as_str),
    );
    let started = Instant::now();
    let mut outcome = if credentials.username.is_empty() || credentials.password.is_empty() {
        ProbeOutcome {
            ok: false,
            method: proto::CameraLoginProbeMethod::Unspecified,
            failure_kind: proto::CameraLoginProbeFailureKind::CredentialsMissing,
            summary: "No saved camera credentials are configured for this camera.".to_owned(),
        }
    } else {
        execute_login_probe(
            &camera,
            &credentials.username,
            &credentials.password,
            started + timeout,
        )
    };
    drop(credentials);

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    outcome.summary = sanitize_summary(state, &outcome.summary, &redaction_terms);
    tracing::debug!(
        source_id = %camera.info.id,
        ip = %camera.info.ip,
        ok = outcome.ok,
        method = ?outcome.method,
        failure_kind = ?outcome.failure_kind,
        elapsed_ms,
        "completed saved-credential camera login probe"
    );
    Ok(control_ok::Result::CameraLoginProbeResult(
        proto::CameraLoginProbeResult {
            source_id: camera.info.id,
            ok: outcome.ok,
            method: outcome.method as i32,
            failure_kind: outcome.failure_kind as i32,
            summary: outcome.summary,
            elapsed_ms,
        },
    ))
}

fn resolve_saved_credentials(
    state: &ServerState,
    configuration: &CameraConfig,
) -> Result<SavedCredentials, ControlCommandError> {
    let resolve = |field: &str, value: &str| -> Result<Zeroizing<String>, ControlCommandError> {
        if !config::contains_secret_reference(value) {
            return Ok(Zeroizing::new(value.to_owned()));
        }
        let Some(config_path) = state.camera_config_path.as_deref() else {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                format!("saved camera {field} secret reference requires configuration persistence"),
            ));
        };
        config::resolve_secret_references(config_path, value)
            .map(Zeroizing::new)
            .map_err(|_| {
                ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    409,
                    format!("saved camera {field} secret reference could not be resolved"),
                )
            })
    };
    let username = resolve("username", configuration.username.trim())?;
    let password = resolve("password", &configuration.password)?;
    let uid = configuration
        .uid
        .as_deref()
        .map(|value| resolve("uid", value))
        .transpose()?;
    Ok(SavedCredentials {
        username,
        password,
        uid,
    })
}

fn execute_login_probe(
    camera: &CameraEntry,
    username: &str,
    password: &str,
    deadline: Instant,
) -> ProbeOutcome {
    let is_reolink =
        camera.info.is_reolink || camera.configuration.backend == CameraBackend::ReoProto;
    let mut fallback: Option<ProbeOutcome> = None;

    if is_reolink {
        match probe_reolink_login(camera, username, password, deadline) {
            ReolinkAttempt::Success => {
                return ProbeOutcome {
                    ok: true,
                    method: proto::CameraLoginProbeMethod::Reolink,
                    failure_kind: proto::CameraLoginProbeFailureKind::Unspecified,
                    summary: "Saved Reolink credentials authenticated successfully.".to_owned(),
                };
            }
            ReolinkAttempt::Stop(outcome) => return outcome,
            ReolinkAttempt::Unreachable => {
                fallback = Some(ProbeOutcome {
                    ok: false,
                    method: proto::CameraLoginProbeMethod::Reolink,
                    failure_kind: proto::CameraLoginProbeFailureKind::Unreachable,
                    summary: "Reolink login endpoint was unreachable.".to_owned(),
                });
            }
        }
    }

    let rtsp_urls = candidate_rtsp_urls(camera);
    let should_try_onvif =
        camera.configuration.onvif_port.is_some() || (!is_reolink && rtsp_urls.is_empty());
    if should_try_onvif && Instant::now() < deadline {
        match probe_onvif_login(camera, username, password, deadline) {
            OnvifAttempt::Success => {
                return ProbeOutcome {
                    ok: true,
                    method: proto::CameraLoginProbeMethod::Onvif,
                    failure_kind: proto::CameraLoginProbeFailureKind::Unspecified,
                    summary: "Saved ONVIF credentials authenticated successfully.".to_owned(),
                };
            }
            OnvifAttempt::Stop(outcome) => return outcome,
            OnvifAttempt::Unreachable(outcome) => {
                if fallback.is_none() {
                    fallback = Some(outcome);
                }
            }
        }
    }

    if !rtsp_urls.is_empty() && Instant::now() < deadline {
        return probe_rtsp_urls(&rtsp_urls, username, password, deadline);
    }

    fallback.unwrap_or_else(|| ProbeOutcome {
        ok: false,
        method: proto::CameraLoginProbeMethod::Unspecified,
        failure_kind: proto::CameraLoginProbeFailureKind::Unreachable,
        summary: "No reachable login endpoint is configured for this camera.".to_owned(),
    })
}

fn probe_reolink_login(
    camera: &CameraEntry,
    username: &str,
    password: &str,
    deadline: Instant,
) -> ReolinkAttempt {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return ReolinkAttempt::Stop(timeout_outcome(proto::CameraLoginProbeMethod::Reolink));
    }
    let http_port = camera.configuration.http_port.or(camera.info.ports.http);
    let https_port = camera.info.ports.https;
    let try_https = http_port == Some(443) || (http_port.is_none() && https_port.is_some());
    if try_https {
        let port = http_port.or(https_port);
        let allow_fallback = http_port.is_none();
        let mut client =
            ReolinkClient::new_https_with_timeout(camera.configuration.ip, port, remaining, true)
                .with_deadline(deadline);
        match attempt_reolink_client(&mut client, username, password) {
            ReolinkAttempt::Unreachable if allow_fallback && Instant::now() < deadline => {}
            other => return other,
        }
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return ReolinkAttempt::Stop(timeout_outcome(proto::CameraLoginProbeMethod::Reolink));
    }
    let mut client = ReolinkClient::new_with_http_port_and_timeout(
        camera.configuration.ip,
        http_port,
        remaining,
    )
    .with_deadline(deadline);
    attempt_reolink_client(&mut client, username, password)
}

fn attempt_reolink_client(
    client: &mut ReolinkClient,
    username: &str,
    password: &str,
) -> ReolinkAttempt {
    match client.login_classified(username, password) {
        Ok(()) => {
            let _ = client.logout();
            ReolinkAttempt::Success
        }
        Err(ReolinkLoginError::Rejected(error)) => {
            let lower = error.to_string().to_ascii_lowercase();
            let (failure_kind, summary) = if lower.contains("429") || lower.contains("lock") {
                (
                    proto::CameraLoginProbeFailureKind::LockoutOrRateLimited,
                    "Camera reported lockout or rate limiting during Reolink login check.",
                )
            } else {
                (
                    proto::CameraLoginProbeFailureKind::AuthFailed,
                    "Saved credentials were rejected by the Reolink camera.",
                )
            };
            ReolinkAttempt::Stop(ProbeOutcome {
                ok: false,
                method: proto::CameraLoginProbeMethod::Reolink,
                failure_kind,
                summary: summary.to_owned(),
            })
        }
        Err(ReolinkLoginError::Transport(error)) => {
            let lower = error.to_string().to_ascii_lowercase();
            if lower.contains("deadline") || lower.contains("timeout") {
                ReolinkAttempt::Stop(timeout_outcome(proto::CameraLoginProbeMethod::Reolink))
            } else if is_tls_error_message(&lower) {
                ReolinkAttempt::Stop(tls_outcome(proto::CameraLoginProbeMethod::Reolink))
            } else {
                ReolinkAttempt::Unreachable
            }
        }
    }
}

fn probe_onvif_login(
    camera: &CameraEntry,
    username: &str,
    password: &str,
    deadline: Instant,
) -> OnvifAttempt {
    let mut probe_config = camera.configuration.clone();
    probe_config.username = username.to_owned();
    probe_config.password = password.to_owned();
    probe_config.onvif_port = camera.configuration.onvif_port.or(camera.info.ports.onvif);
    let result = probe_onvif_camera_with_deadline(&probe_config, Some(deadline));
    probe_config.username.zeroize();
    probe_config.password.zeroize();
    if let Some(uid) = &mut probe_config.uid {
        uid.zeroize();
    }
    match result {
        Ok(_) => OnvifAttempt::Success,
        Err(error) => classify_onvif_probe_error(&error),
    }
}

fn classify_onvif_probe_error(error: &OnvifProbeError) -> OnvifAttempt {
    let lower = error.to_string().to_ascii_lowercase();
    match error.kind {
        OnvifProbeFailureKind::AuthFailed => OnvifAttempt::Stop(ProbeOutcome {
            ok: false,
            method: proto::CameraLoginProbeMethod::Onvif,
            failure_kind: proto::CameraLoginProbeFailureKind::AuthFailed,
            summary: "Saved credentials were rejected by the ONVIF service.".to_owned(),
        }),
        OnvifProbeFailureKind::LockoutOrRateLimited => OnvifAttempt::Stop(ProbeOutcome {
            ok: false,
            method: proto::CameraLoginProbeMethod::Onvif,
            failure_kind: proto::CameraLoginProbeFailureKind::LockoutOrRateLimited,
            summary: "Camera reported lockout or rate limiting during ONVIF login check."
                .to_owned(),
        }),
        OnvifProbeFailureKind::Timeout => {
            OnvifAttempt::Stop(timeout_outcome(proto::CameraLoginProbeMethod::Onvif))
        }
        OnvifProbeFailureKind::RejectedEndpoint => OnvifAttempt::Unreachable(ProbeOutcome {
            ok: false,
            method: proto::CameraLoginProbeMethod::Onvif,
            failure_kind: proto::CameraLoginProbeFailureKind::Unreachable,
            summary: "ONVIF camera advertised a disallowed redirect or foreign endpoint."
                .to_owned(),
        }),
        OnvifProbeFailureKind::Unreachable if is_tls_error_message(&lower) => {
            OnvifAttempt::Stop(tls_outcome(proto::CameraLoginProbeMethod::Onvif))
        }
        OnvifProbeFailureKind::Unreachable => OnvifAttempt::Unreachable(ProbeOutcome {
            ok: false,
            method: proto::CameraLoginProbeMethod::Onvif,
            failure_kind: proto::CameraLoginProbeFailureKind::Unreachable,
            summary: "ONVIF login endpoint was unreachable.".to_owned(),
        }),
    }
}

fn candidate_rtsp_urls(camera: &CameraEntry) -> Vec<String> {
    let mut urls = Vec::new();
    for url in [
        camera.configuration.main_rtsp_url.as_deref(),
        camera.configuration.sub_rtsp_url.as_deref(),
        camera
            .runtime_camera
            .as_ref()
            .and_then(|runtime| runtime.profiles.first()?.stream_uri.as_deref()),
    ]
    .into_iter()
    .flatten()
    {
        if !url.is_empty() && !urls.iter().any(|existing| existing == url) {
            urls.push(url.to_owned());
        }
    }
    urls
}

fn probe_rtsp_urls(
    urls: &[String],
    username: &str,
    password: &str,
    deadline: Instant,
) -> ProbeOutcome {
    let mut last_failure: Option<ProbeOutcome> = None;
    for url in urls {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return timeout_outcome(proto::CameraLoginProbeMethod::Rtsp);
        }
        match probe_rtsp_login(url, username, password, remaining) {
            Ok(()) => {
                return ProbeOutcome {
                    ok: true,
                    method: proto::CameraLoginProbeMethod::Rtsp,
                    failure_kind: proto::CameraLoginProbeFailureKind::Unspecified,
                    summary: "Saved RTSP credentials authenticated successfully.".to_owned(),
                };
            }
            Err(error) => {
                let outcome = classify_rtsp_error(&error, deadline);
                if matches!(
                    outcome.failure_kind,
                    proto::CameraLoginProbeFailureKind::AuthFailed
                        | proto::CameraLoginProbeFailureKind::LockoutOrRateLimited
                        | proto::CameraLoginProbeFailureKind::Timeout
                        | proto::CameraLoginProbeFailureKind::TlsError
                ) {
                    return outcome;
                }
                last_failure = Some(outcome);
            }
        }
    }
    last_failure.unwrap_or_else(|| ProbeOutcome {
        ok: false,
        method: proto::CameraLoginProbeMethod::Rtsp,
        failure_kind: proto::CameraLoginProbeFailureKind::Unreachable,
        summary: "RTSP login endpoint was unreachable.".to_owned(),
    })
}

fn classify_rtsp_error(error: &anyhow::Error, deadline: Instant) -> ProbeOutcome {
    if let Some(status) = error.downcast_ref::<RtspStatusError>() {
        if status.status_code == 429 {
            return ProbeOutcome {
                ok: false,
                method: proto::CameraLoginProbeMethod::Rtsp,
                failure_kind: proto::CameraLoginProbeFailureKind::LockoutOrRateLimited,
                summary: "Camera reported lockout or rate limiting during RTSP login check."
                    .to_owned(),
            };
        }
        if matches!(status.status_code, 401 | 403) {
            return ProbeOutcome {
                ok: false,
                method: proto::CameraLoginProbeMethod::Rtsp,
                failure_kind: proto::CameraLoginProbeFailureKind::AuthFailed,
                summary: "Saved credentials were rejected by the RTSP endpoint.".to_owned(),
            };
        }
        let reason_kind = classify_text_failure(&status.reason);
        if reason_kind != proto::CameraLoginProbeFailureKind::Unreachable {
            return outcome_for_rtsp_kind(reason_kind);
        }
    }
    if Instant::now() >= deadline {
        return timeout_outcome(proto::CameraLoginProbeMethod::Rtsp);
    }
    let lower = error.to_string().to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("deadline") {
        return timeout_outcome(proto::CameraLoginProbeMethod::Rtsp);
    }
    if is_tls_error_message(&lower) {
        return tls_outcome(proto::CameraLoginProbeMethod::Rtsp);
    }
    outcome_for_rtsp_kind(classify_text_failure(&lower))
}

fn outcome_for_rtsp_kind(kind: proto::CameraLoginProbeFailureKind) -> ProbeOutcome {
    match kind {
        proto::CameraLoginProbeFailureKind::LockoutOrRateLimited => ProbeOutcome {
            ok: false,
            method: proto::CameraLoginProbeMethod::Rtsp,
            failure_kind: kind,
            summary: "Camera reported lockout or rate limiting during RTSP login check.".to_owned(),
        },
        proto::CameraLoginProbeFailureKind::AuthFailed => ProbeOutcome {
            ok: false,
            method: proto::CameraLoginProbeMethod::Rtsp,
            failure_kind: kind,
            summary: "Saved credentials were rejected by the RTSP endpoint.".to_owned(),
        },
        _ => ProbeOutcome {
            ok: false,
            method: proto::CameraLoginProbeMethod::Rtsp,
            failure_kind: proto::CameraLoginProbeFailureKind::Unreachable,
            summary: "RTSP login endpoint was unreachable.".to_owned(),
        },
    }
}

fn classify_text_failure(reason: &str) -> proto::CameraLoginProbeFailureKind {
    let lower = reason.to_ascii_lowercase();
    if [
        "too many requests",
        "rate limit",
        "rate-limit",
        "locked",
        "lockout",
        "too many failed",
        "too many attempts",
        "account lock",
        "retry-after",
        "temporarily blocked",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return proto::CameraLoginProbeFailureKind::LockoutOrRateLimited;
    }
    if [
        "unauthorized",
        "notauthorized",
        "not authorized",
        "authentication",
        "failedauthentication",
        "invalidsecurity",
        "invalid credentials",
        "wrong password",
        "bad credentials",
        "login failed",
        "forbidden",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return proto::CameraLoginProbeFailureKind::AuthFailed;
    }
    proto::CameraLoginProbeFailureKind::Unreachable
}

fn is_tls_error_message(lower: &str) -> bool {
    lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("certificate")
        || lower.contains("handshake")
}

fn timeout_outcome(method: proto::CameraLoginProbeMethod) -> ProbeOutcome {
    ProbeOutcome {
        ok: false,
        method,
        failure_kind: proto::CameraLoginProbeFailureKind::Timeout,
        summary: "Login check timed out before the camera responded.".to_owned(),
    }
}

fn tls_outcome(method: proto::CameraLoginProbeMethod) -> ProbeOutcome {
    ProbeOutcome {
        ok: false,
        method,
        failure_kind: proto::CameraLoginProbeFailureKind::TlsError,
        summary: "TLS handshake or certificate verification failed while connecting to the camera."
            .to_owned(),
    }
}

fn collect_redaction_terms(
    username: &str,
    password: &str,
    uid: Option<&str>,
) -> Vec<Zeroizing<String>> {
    let mut terms = Vec::new();
    for value in [Some(username), Some(password), uid].into_iter().flatten() {
        if !value.is_empty() {
            terms.push(Zeroizing::new(value.to_owned()));
            terms.push(Zeroizing::new(percent_encode_component(value)));
        }
    }
    terms.sort_by_key(|term| std::cmp::Reverse(term.len()));
    terms.dedup();
    terms
}

fn percent_encode_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

fn sanitize_summary(state: &ServerState, input: &str, terms: &[Zeroizing<String>]) -> String {
    let mut output = state.logging.as_ref().map_or_else(
        || input.to_owned(),
        |logging| logging.dashboard_redactor().redact_output(input),
    );
    for term in terms {
        if !term.is_empty() && output.contains(term.as_str()) {
            output = output.replace(term.as_str(), "[REDACTED]");
        }
    }
    if output.len() > SUMMARY_MAX_BYTES {
        let mut cutoff = SUMMARY_MAX_BYTES;
        while !output.is_char_boundary(cutoff) {
            cutoff -= 1;
        }
        output.truncate(cutoff);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::AccessRole,
        api::proto::{
            camera_configuration_command, ok as control_ok, request as control_request,
            response as control_response,
        },
        cameras::CameraTransport,
        server::{camera_entry, tests::test_control_handler},
        webrtc::{ControlRequestHandler, SessionId},
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::{
        io::{Read, Write},
        net::{IpAddr, Ipv4Addr, TcpListener},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };

    fn base_camera_config(ip: IpAddr) -> CameraConfig {
        CameraConfig {
            events: Default::default(),
            ip,
            name: None,
            display_name: None,
            manufacturer: None,
            username: String::new(),
            password: String::new(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Auto,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: Default::default(),
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        }
    }

    fn test_camera_entry(
        config: &CameraConfig,
        is_reolink: bool,
        https_port: Option<u16>,
    ) -> CameraEntry {
        let mut entry = camera_entry(config, None);
        entry.info.is_reolink = is_reolink;
        entry.info.ports.https = https_port;
        entry
    }

    fn dispatch_probe(
        handler: &crate::server::ServerControlHandler,
        session_id: SessionId,
        source_id: &str,
    ) -> crate::server::ControlDispatch {
        handler.handle_for_session(
            session_id,
            proto::Request {
                request_id: 42,
                command: Some(control_request::Command::CameraConfigurationCommand(
                    proto::CameraConfigurationCommand {
                        action: Some(camera_configuration_command::Action::ProbeLogin(
                            proto::ProbeCameraLogin {
                                source_id: source_id.to_owned(),
                            },
                        )),
                    },
                )),
            },
        )
    }

    fn unwrap_probe_result(
        dispatch: crate::server::ControlDispatch,
    ) -> proto::CameraLoginProbeResult {
        match dispatch.response.result.unwrap() {
            control_response::Result::Ok(proto::Ok {
                result: Some(control_ok::Result::CameraLoginProbeResult(result)),
            }) => result,
            other => panic!("unexpected probe response: {other:?}"),
        }
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        const MAX_REQUEST_BYTES: usize = 64 * 1024;
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 4096];
        let mut header_end = None;
        let mut content_len = 0_usize;
        while buf.len() < MAX_REQUEST_BYTES {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(MAX_REQUEST_BYTES - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
            if header_end.is_none()
                && let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n")
            {
                header_end = Some(pos + 4);
                let headers = String::from_utf8_lossy(&buf[..pos]);
                for line in headers.lines() {
                    if let Some((key, value)) = line.split_once(':')
                        && key.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = value.trim().parse().unwrap_or(0);
                    }
                }
            }
            if let Some(end) = header_end
                && buf.len() >= end.saturating_add(content_len)
            {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn read_rtsp_request(
        stream: &mut std::net::TcpStream,
        pending: &mut Vec<u8>,
    ) -> Option<String> {
        const MAX_REQUEST_BYTES: usize = 16 * 1024;
        let mut chunk = [0_u8; 4096];
        loop {
            if let Some(pos) = pending.windows(4).position(|window| window == b"\r\n\r\n") {
                let end = pos + 4;
                let message = String::from_utf8_lossy(&pending[..end]).into_owned();
                pending.drain(..end);
                return Some(message);
            }
            if pending.len() >= MAX_REQUEST_BYTES {
                return None;
            }
            match stream.read(&mut chunk) {
                Ok(0) => return None,
                Ok(n) => {
                    let take = n.min(MAX_REQUEST_BYTES - pending.len());
                    pending.extend_from_slice(&chunk[..take]);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
    }

    #[test]
    fn probe_login_rejects_non_administrator_and_missing_camera() {
        let state = ServerState::empty();
        let mut config = base_camera_config(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
        config.username = "admin".to_owned();
        config.password = "secret".to_owned();
        *state.cameras.write().unwrap() = vec![test_camera_entry(&config, false, None)];

        let user_session = SessionId::from_u64(701);
        let mut record = crate::server::tests::local_test_session();
        record.principal.role = AccessRole::User;
        state
            .api_session_owners
            .lock()
            .unwrap()
            .insert(user_session, record);

        let handler = test_control_handler(state);
        let denied = dispatch_probe(&handler, user_session, "127.0.0.1");
        match denied.response.result.unwrap() {
            control_response::Result::Error(error) => {
                assert_eq!(error.code, proto::ErrorCode::Rejected as i32);
            }
            other => panic!("expected non-admin rejection, got {other:?}"),
        }

        let missing = dispatch_probe(&handler, SessionId::from_u64(0), "192.0.2.99");
        match missing.response.result.unwrap() {
            control_response::Result::Error(error) => {
                assert_eq!(error.code, proto::ErrorCode::NotFound as i32);
            }
            other => panic!("expected not found, got {other:?}"),
        }
    }

    #[test]
    fn probe_login_handles_reolink_success_auth_failure_lockout_and_tls() {
        let ok_server = rouille::Server::new("127.0.0.1:0", |req| {
            let cmd = req.get_param("cmd").unwrap_or_default();
            if cmd == "Logout" {
                return rouille::Response::json(&serde_json::json!([{"cmd": "Logout", "code": 0}]));
            }
            rouille::Response::json(&serde_json::json!([{
                "cmd": "Login",
                "code": 0,
                "value": { "Token": { "name": "tok-123" } }
            }]))
        })
        .unwrap();
        let ok_port = ok_server.server_addr().port();
        let (ok_worker, ok_stop) = ok_server.stoppable();

        let bad_server = rouille::Server::new("127.0.0.1:0", |_| {
            rouille::Response::json(&serde_json::json!([{
                "cmd": "Login",
                "code": 1,
                "error": { "rspCode": -4 }
            }]))
        })
        .unwrap();
        let bad_port = bad_server.server_addr().port();
        let (bad_worker, bad_stop) = bad_server.stoppable();

        let lock_server = rouille::Server::new("127.0.0.1:0", |_| {
            rouille::Response::text("locked").with_status_code(429)
        })
        .unwrap();
        let lock_port = lock_server.server_addr().port();
        let (lock_worker, lock_stop) = lock_server.stoppable();

        let tls_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let tls_port = tls_listener.local_addr().unwrap().port();
        let tls_handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = tls_listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut buf = [0_u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                while matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
            }
        });

        let state = ServerState::empty();
        let mut cam = base_camera_config(IpAddr::V4(Ipv4Addr::LOCALHOST));
        cam.username = "admin".to_owned();
        cam.password = "canary_pw_999".to_owned();
        cam.backend = CameraBackend::ReoProto;
        cam.http_port = Some(ok_port);
        *state.cameras.write().unwrap() = vec![test_camera_entry(&cam, true, None)];
        let handler = test_control_handler(state.clone());

        let ok_res = unwrap_probe_result(dispatch_probe(
            &handler,
            SessionId::from_u64(0),
            "127.0.0.1",
        ));
        assert!(ok_res.ok);
        assert_eq!(ok_res.method, proto::CameraLoginProbeMethod::Reolink as i32);

        cam.http_port = Some(bad_port);
        *state.cameras.write().unwrap() = vec![test_camera_entry(&cam, true, None)];
        let bad_res = unwrap_probe_result(dispatch_probe(
            &handler,
            SessionId::from_u64(0),
            "127.0.0.1",
        ));
        assert!(!bad_res.ok);
        assert_eq!(
            bad_res.failure_kind,
            proto::CameraLoginProbeFailureKind::AuthFailed as i32
        );

        cam.http_port = Some(lock_port);
        *state.cameras.write().unwrap() = vec![test_camera_entry(&cam, true, None)];
        let lock_res = unwrap_probe_result(dispatch_probe(
            &handler,
            SessionId::from_u64(0),
            "127.0.0.1",
        ));
        assert!(!lock_res.ok);
        assert_eq!(
            lock_res.failure_kind,
            proto::CameraLoginProbeFailureKind::LockoutOrRateLimited as i32
        );

        let mut tls_client = ReolinkClient::new_https_with_timeout(
            Ipv4Addr::LOCALHOST.into(),
            Some(tls_port),
            Duration::from_secs(2),
            true,
        );
        match attempt_reolink_client(&mut tls_client, "admin", "canary_pw_999") {
            ReolinkAttempt::Stop(outcome) => {
                assert!(!outcome.ok);
                assert_eq!(
                    outcome.failure_kind,
                    proto::CameraLoginProbeFailureKind::TlsError
                );
                assert!(!outcome.summary.contains("canary_pw_999"));
            }
            ReolinkAttempt::Unreachable => {
                panic!("expected TLS failure outcome, got Unreachable");
            }
            ReolinkAttempt::Success => panic!("expected TLS failure outcome, got Success"),
        }
        let _ = tls_handle.join();
        let _ = ok_stop.send(());
        let _ = ok_worker.join();
        let _ = bad_stop.send(());
        let _ = bad_worker.join();
        let _ = lock_stop.send(());
        let _ = lock_worker.join();
    }

    #[test]
    fn probe_login_handles_onvif_and_rtsp_and_timeout_without_leaking_canaries() {
        let canary_user = "canary_operator_555";
        let canary_pass = "Canary!Pass#555";
        let expected_basic = STANDARD.encode(format!("{canary_user}:{canary_pass}"));

        let onvif_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let onvif_port = onvif_listener.local_addr().unwrap().port();
        let stop_onvif = Arc::new(AtomicBool::new(false));
        let stop_onvif_clone = stop_onvif.clone();
        let onvif_reject = Arc::new(AtomicBool::new(false));
        let onvif_reject_clone = onvif_reject.clone();
        let onvif_handle = thread::spawn(move || {
            onvif_listener.set_nonblocking(true).unwrap();
            while !stop_onvif_clone.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = onvif_listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let req = read_http_request(&mut stream);
                if onvif_reject_clone.load(Ordering::Acquire) {
                    let _ = stream.write_all(
                        b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    let _ = stream.flush();
                    continue;
                }
                let body = if req.contains("GetServices") {
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><tds:GetServicesResponse xmlns:tds="http://www.onvif.org/ver10/device/wsdl"><tds:Service><tds:Namespace>http://www.onvif.org/ver10/media/wsdl</tds:Namespace><tds:XAddr>http://127.0.0.1:{onvif_port}/onvif/media_service</tds:XAddr><tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tt:Version></tds:Service></tds:GetServicesResponse></s:Body></s:Envelope>"#
                    )
                } else if req.contains("GetDeviceInformation") {
                    r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl"><s:Body><tds:GetDeviceInformationResponse><tds:Manufacturer>Acme</tds:Manufacturer><tds:Model>Cam</tds:Model><tds:FirmwareVersion>1</tds:FirmwareVersion><tds:SerialNumber>S1</tds:SerialNumber><tds:HardwareId>H1</tds:HardwareId></tds:GetDeviceInformationResponse></s:Body></s:Envelope>"#.to_owned()
                } else if req.contains("GetProfiles") {
                    r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><trt:GetProfilesResponse><trt:Profiles token="main"><tt:Name>main</tt:Name></trt:Profiles></trt:GetProfilesResponse></s:Body></s:Envelope>"#.to_owned()
                } else {
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>rtsp://127.0.0.1:{onvif_port}/main</tt:Uri></trt:MediaUri></trt:GetStreamUriResponse></s:Body></s:Envelope>"#
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let state = ServerState::empty();
        let mut onvif_cam = base_camera_config(IpAddr::V4(Ipv4Addr::LOCALHOST));
        onvif_cam.username = canary_user.to_owned();
        onvif_cam.password = canary_pass.to_owned();
        onvif_cam.onvif_port = Some(onvif_port);
        onvif_cam.backend = CameraBackend::Retina;
        onvif_cam.transport = CameraTransport::Tcp;
        *state.cameras.write().unwrap() = vec![test_camera_entry(&onvif_cam, false, None)];

        let handler = test_control_handler(state.clone());
        let ok_onvif = unwrap_probe_result(dispatch_probe(
            &handler,
            SessionId::from_u64(0),
            "127.0.0.1",
        ));
        assert!(
            ok_onvif.ok,
            "expected ONVIF probe success, got {ok_onvif:?}"
        );
        assert_eq!(ok_onvif.method, proto::CameraLoginProbeMethod::Onvif as i32);

        onvif_reject.store(true, Ordering::Release);
        let fail_onvif = unwrap_probe_result(dispatch_probe(
            &handler,
            SessionId::from_u64(0),
            "127.0.0.1",
        ));
        assert!(!fail_onvif.ok);
        assert_eq!(
            fail_onvif.failure_kind,
            proto::CameraLoginProbeFailureKind::AuthFailed as i32
        );
        let debug_text = format!("{fail_onvif:?}");
        assert!(!debug_text.contains(canary_user));
        assert!(!debug_text.contains(canary_pass));
        assert!(!debug_text.contains(&percent_encode_component(canary_pass)));

        stop_onvif.store(true, Ordering::Release);
        let _ = onvif_handle.join();

        let rtsp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let rtsp_port = rtsp_listener.local_addr().unwrap().port();
        let rtsp_handle = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = rtsp_listener.accept().unwrap();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut pending = Vec::new();
                for _ in 0..4 {
                    let Some(req) = read_rtsp_request(&mut stream, &mut pending) else {
                        break;
                    };
                    let cseq = req
                        .lines()
                        .find_map(|l| {
                            l.split_once(':')
                                .filter(|(k, _)| k.eq_ignore_ascii_case("CSeq"))
                                .map(|(_, v)| v.trim())
                        })
                        .unwrap_or("1");
                    let auth_ok = idx == 0
                        && req.lines().any(|l| {
                            l.split_once(':').is_some_and(|(k, v)| {
                                k.eq_ignore_ascii_case("Authorization")
                                    && v.trim() == format!("Basic {expected_basic}")
                            })
                        });
                    if auth_ok {
                        let sdp = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=m\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n";
                        let resp = format!(
                            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
                            sdp.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        break;
                    }
                    let resp = format!(
                        "RTSP/1.0 401 Unauthorized\r\nCSeq: {cseq}\r\nWWW-Authenticate: Basic realm=\"cam\"\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            }
        });

        let mut rtsp_cam = base_camera_config(IpAddr::V4(Ipv4Addr::LOCALHOST));
        rtsp_cam.username = canary_user.to_owned();
        rtsp_cam.password = canary_pass.to_owned();
        rtsp_cam.main_rtsp_url = Some(format!(
            "rtsp://{canary_user}:{}@127.0.0.1:{rtsp_port}/main",
            percent_encode_component(canary_pass)
        ));
        rtsp_cam.backend = CameraBackend::Retina;
        *state.cameras.write().unwrap() = vec![test_camera_entry(&rtsp_cam, false, None)];

        let ok_rtsp = unwrap_probe_result(dispatch_probe(
            &handler,
            SessionId::from_u64(0),
            "127.0.0.1",
        ));
        assert!(ok_rtsp.ok, "expected RTSP probe success, got {ok_rtsp:?}");
        assert_eq!(ok_rtsp.method, proto::CameraLoginProbeMethod::Rtsp as i32);
        assert!(!format!("{ok_rtsp:?}").contains(canary_pass));

        let fail_rtsp = unwrap_probe_result(dispatch_probe(
            &handler,
            SessionId::from_u64(0),
            "127.0.0.1",
        ));
        assert!(!fail_rtsp.ok);
        assert_eq!(
            fail_rtsp.failure_kind,
            proto::CameraLoginProbeFailureKind::AuthFailed as i32
        );
        assert!(!format!("{fail_rtsp:?}").contains(canary_user));
        assert!(!format!("{fail_rtsp:?}").contains(canary_pass));
        let _ = rtsp_handle.join();

        let hang_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hang_port = hang_listener.local_addr().unwrap().port();
        let hang_stop = Arc::new(AtomicBool::new(false));
        let hang_stop_clone = hang_stop.clone();
        let hang_handle = thread::spawn(move || {
            if let Ok((_stream, _)) = hang_listener.accept() {
                while !hang_stop_clone.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        });
        rtsp_cam.main_rtsp_url = Some(format!("rtsp://127.0.0.1:{hang_port}/main"));
        *state.cameras.write().unwrap() = vec![test_camera_entry(&rtsp_cam, false, None)];
        let timeout_res = match probe_camera_login_with_timeout(
            &state,
            proto::ProbeCameraLogin {
                source_id: "127.0.0.1".to_owned(),
            },
            Duration::from_millis(250),
        )
        .unwrap()
        {
            control_ok::Result::CameraLoginProbeResult(res) => res,
            other => panic!("unexpected timeout result: {other:?}"),
        };
        assert!(!timeout_res.ok);
        assert_eq!(
            timeout_res.failure_kind,
            proto::CameraLoginProbeFailureKind::Timeout as i32
        );
        assert!(!format!("{timeout_res:?}").contains(canary_pass));
        assert!(!format!("{timeout_res:?}").contains(canary_user));
        hang_stop.store(true, Ordering::Release);
        let _ = hang_handle.join();
    }

    #[test]
    fn probe_login_reports_missing_credentials_and_canary_scrubs_logs() {
        let state = ServerState::empty();
        let canary_pass = "CanarySecret!9876";
        let cam = base_camera_config(IpAddr::V4(Ipv4Addr::LOCALHOST));
        *state.cameras.write().unwrap() = vec![test_camera_entry(&cam, false, None)];
        let handler = test_control_handler(state.clone());

        let missing = unwrap_probe_result(dispatch_probe(
            &handler,
            SessionId::from_u64(0),
            "127.0.0.1",
        ));
        assert!(!missing.ok);
        assert_eq!(
            missing.failure_kind,
            proto::CameraLoginProbeFailureKind::CredentialsMissing as i32
        );

        let terms = collect_redaction_terms("canary_user", canary_pass, None);
        let scrubbed = sanitize_summary(
            &state,
            &format!(
                "error with {canary_pass} and {}",
                percent_encode_component(canary_pass)
            ),
            &terms,
        );
        assert!(!scrubbed.contains(canary_pass));
        assert!(!scrubbed.contains(&percent_encode_component(canary_pass)));
    }
}
