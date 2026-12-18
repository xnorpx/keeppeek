use super::{
    ControlCommandError, DEFAULT_LOG_STREAM_TAIL, MAX_LOG_STREAM_TAIL, ServerState,
    get_logging_settings, proto_event_payload, proto_logging_settings, session_lifecycle,
    set_logging_filter,
};
use crate::{
    api::proto::{self, log_stream_event, logging_command, notification, ok as control_ok},
    logging::{LogEntry, LogStreamError, LogSubscription},
    webrtc::SessionId,
};
use crossbeam_channel::RecvTimeoutError;
use prost::Message as _;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const LOG_STREAM_POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_LOG_SNAPSHOT_CONTROL_BYTES: usize = 48 * 1024;
const REPLAY_BACKPRESSURE_BUDGET: Duration = Duration::from_secs(2);
const LIVE_BACKPRESSURE_BUDGET: Duration = Duration::from_millis(100);
const BACKPRESSURE_RETRY_SLEEP: Duration = Duration::from_millis(5);

pub(in crate::server) struct ActiveLogStream {
    cancelled: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SendOutcome {
    Sent,
    Full,
    Closed,
}

pub(super) fn dispatch(
    state: &ServerState,
    session_id: SessionId,
    command: proto::LoggingCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    match command.action {
        Some(logging_command::Action::GetSettings(_)) => {
            Ok(control_ok::Result::LoggingSettingsResult(
                proto_logging_settings(get_logging_settings(state)?),
            ))
        }
        Some(logging_command::Action::SetFilter(update)) => {
            Ok(control_ok::Result::LoggingSettingsResult(
                proto_logging_settings(set_logging_filter(state, &update.filter)?),
            ))
        }
        Some(logging_command::Action::GetSnapshot(_)) => get_log_snapshot(state),
        Some(logging_command::Action::SubscribeLogs(request)) => {
            session_lifecycle::admit(state, session_id, || {
                subscribe_logs(state, session_id, request)
            })
        }
        Some(logging_command::Action::UnsubscribeLogs(_)) => {
            close_session(state, session_id);
            Ok(control_ok::Result::SubscribeLogsResult(
                proto::SubscribeLogsResult {
                    replay_truncated: false,
                },
            ))
        }
        None => Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "logging command has no action",
        )),
    }
}

pub(super) fn close_session(state: &ServerState, session_id: SessionId) {
    let active = state
        .log_streams
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&session_id);
    if let Some(stream) = active {
        stop_active_stream(stream);
    }
}

pub(super) fn close_all_sessions(state: &ServerState) {
    let active: Vec<ActiveLogStream> = {
        let mut streams = state
            .log_streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        streams.drain().map(|(_, stream)| stream).collect()
    };
    for stream in active {
        stop_active_stream(stream);
    }
}

fn stop_active_stream(mut stream: ActiveLogStream) {
    stream.cancelled.store(true, Ordering::Release);
    if let Some(handle) = stream.handle.take()
        && handle.thread().id() != std::thread::current().id()
    {
        let _ = handle.join();
    }
}

fn get_log_snapshot(state: &ServerState) -> Result<control_ok::Result, ControlCommandError> {
    let Some(logging) = &state.logging else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "logging service is unavailable",
        ));
    };
    let limit = logging.settings().buffer.max_entries;
    let snapshot = logging.snapshot(None, limit);
    let mut kept_entries = Vec::new();
    let mut trimmed_for_control = false;
    let total_entries = snapshot.entries.len();
    let mut probe = proto::LogSnapshotResult {
        entries: Vec::new(),
        oldest_sequence: snapshot.oldest_sequence,
        newest_sequence: snapshot.newest_sequence,
        truncated: snapshot.truncated,
        stats: Some(proto::LogBufferStats {
            entry_count: snapshot.stats.entry_count.try_into().unwrap_or(u64::MAX),
            byte_count: snapshot.stats.byte_count.try_into().unwrap_or(u64::MAX),
            evicted_entries: snapshot.stats.evicted_entries,
            max_entries: snapshot.stats.max_entries.try_into().unwrap_or(u64::MAX),
            max_bytes: snapshot.stats.max_bytes.try_into().unwrap_or(u64::MAX),
            active_streams: snapshot.stats.active_streams.try_into().unwrap_or(u64::MAX),
            max_streams: snapshot.stats.max_streams.try_into().unwrap_or(u64::MAX),
        }),
        generation: snapshot.generation,
    };
    let base_bytes = probe.encoded_len();
    let mut running_bytes = base_bytes;
    for entry in snapshot.entries.into_iter().rev() {
        let encoded_entry = proto_log_entry(entry);
        let entry_bytes = encoded_entry.encoded_len() + 4;
        if running_bytes.saturating_add(entry_bytes) > MAX_LOG_SNAPSHOT_CONTROL_BYTES {
            trimmed_for_control = true;
            break;
        }
        running_bytes = running_bytes.saturating_add(entry_bytes);
        kept_entries.push(encoded_entry);
    }
    kept_entries.reverse();
    if trimmed_for_control {
        probe.truncated = true;
        if let Some(first) = kept_entries.first() {
            probe.oldest_sequence = Some(first.sequence);
        } else if total_entries > 0 {
            probe.oldest_sequence = snapshot.newest_sequence;
        }
    }
    probe.entries = kept_entries;
    Ok(control_ok::Result::LogSnapshotResult(probe))
}

fn subscribe_logs(
    state: &ServerState,
    session_id: SessionId,
    request: proto::SubscribeLogs,
) -> Result<control_ok::Result, ControlCommandError> {
    let Some(logging) = &state.logging else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "logging service is unavailable",
        ));
    };
    let tail = if request.tail == 0 {
        DEFAULT_LOG_STREAM_TAIL
    } else {
        usize::try_from(request.tail)
            .unwrap_or(usize::MAX)
            .min(MAX_LOG_STREAM_TAIL)
    };
    if request.tail > MAX_LOG_STREAM_TAIL as u32 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("tail must be between 1 and {MAX_LOG_STREAM_TAIL}"),
        ));
    }
    // Cancel any previous subscription on this session before acquiring a fresh hub slot.
    close_session(state, session_id);
    let mut subscription = logging
        .subscribe_raw(request.after_sequence, tail)
        .map_err(|error| match error {
            LogStreamError::LimitReached => ControlCommandError::new(
                proto::ErrorCode::Rejected,
                429,
                "too many active log streams",
            ),
            LogStreamError::Closed => ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "log streaming is shutting down",
            ),
        })?;
    let replay_truncated = subscription.take_replay_truncated();
    let cancelled = Arc::new(AtomicBool::new(false));
    let state_clone = state.clone();
    let worker_cancelled = Arc::clone(&cancelled);
    let ready = Arc::new(Mutex::new(()));
    let init_lock = ready
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ready_worker = Arc::clone(&ready);
    let builder = std::thread::Builder::new().name(format!("keeppeek-logs-{session_id}"));
    let handle = builder
        .spawn(move || {
            // Wait until active_streams holds this thread's JoinHandle before exit cleanup runs.
            drop(
                ready_worker
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            pump_log_subscription(
                &state_clone,
                session_id,
                &mut subscription,
                replay_truncated,
                &worker_cancelled,
            );
            let mut active = state_clone
                .log_streams
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if active
                .get(&session_id)
                .is_some_and(|stream| Arc::ptr_eq(&stream.cancelled, &worker_cancelled))
            {
                active.remove(&session_id);
            }
        })
        .map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "unable to start log stream worker",
            )
        })?;
    state
        .log_streams
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            session_id,
            ActiveLogStream {
                cancelled,
                handle: Some(handle),
            },
        );
    drop(init_lock);

    Ok(control_ok::Result::SubscribeLogsResult(
        proto::SubscribeLogsResult { replay_truncated },
    ))
}

fn pump_log_subscription(
    state: &ServerState,
    session_id: SessionId,
    subscription: &mut LogSubscription,
    replay_truncated: bool,
    cancelled: &AtomicBool,
) {
    let mut backpressure_dropped: u64 = 0;
    if replay_truncated {
        match send_with_backpressure(
            state,
            session_id,
            || log_stream_event::Event::ReplayTruncated(proto::LogStreamReplayTruncated {}),
            cancelled,
            REPLAY_BACKPRESSURE_BUDGET,
        ) {
            SendOutcome::Sent | SendOutcome::Full => {}
            SendOutcome::Closed => return,
        }
    }
    while !cancelled.load(Ordering::Acquire) {
        let Some(entry) = subscription.pop_replay() else {
            break;
        };
        let proto_entry = proto_log_entry(entry);
        match send_with_backpressure(
            state,
            session_id,
            || log_stream_event::Event::Entry(proto_entry.clone()),
            cancelled,
            REPLAY_BACKPRESSURE_BUDGET,
        ) {
            SendOutcome::Sent => {}
            SendOutcome::Full => {
                backpressure_dropped = backpressure_dropped.saturating_add(1);
            }
            SendOutcome::Closed => return,
        }
    }
    while !cancelled.load(Ordering::Acquire) {
        let dropped = subscription
            .take_dropped()
            .saturating_add(backpressure_dropped);
        if dropped > 0 {
            match send_with_backpressure(
                state,
                session_id,
                || log_stream_event::Event::Gap(proto::LogStreamGap { dropped }),
                cancelled,
                REPLAY_BACKPRESSURE_BUDGET,
            ) {
                SendOutcome::Sent => backpressure_dropped = 0,
                SendOutcome::Full => backpressure_dropped = dropped,
                SendOutcome::Closed => return,
            }
        }
        match subscription.next_timeout(LOG_STREAM_POLL_INTERVAL) {
            Ok(entry) => {
                let proto_entry = proto_log_entry(entry);
                match send_with_backpressure(
                    state,
                    session_id,
                    || log_stream_event::Event::Entry(proto_entry.clone()),
                    cancelled,
                    LIVE_BACKPRESSURE_BUDGET,
                ) {
                    SendOutcome::Sent => {}
                    SendOutcome::Full => {
                        backpressure_dropped = backpressure_dropped.saturating_add(1);
                    }
                    SendOutcome::Closed => return,
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn send_with_backpressure(
    state: &ServerState,
    session_id: SessionId,
    mut build_event: impl FnMut() -> log_stream_event::Event,
    cancelled: &AtomicBool,
    wait_budget: Duration,
) -> SendOutcome {
    let deadline = Instant::now() + wait_budget;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return SendOutcome::Closed;
        }
        match send_log_event(state, session_id, build_event()) {
            SendOutcome::Sent => return SendOutcome::Sent,
            SendOutcome::Closed => return SendOutcome::Closed,
            SendOutcome::Full => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return SendOutcome::Full;
                }
                std::thread::sleep(remaining.min(BACKPRESSURE_RETRY_SLEEP));
            }
        }
    }
}

fn send_log_event(
    state: &ServerState,
    session_id: SessionId,
    event: log_stream_event::Event,
) -> SendOutcome {
    let notification = proto::Notification {
        event: Some(notification::Event::LogStreamEvent(proto::LogStreamEvent {
            event: Some(event),
        })),
    };
    match state
        .webrtc
        .try_enqueue_api_notification(session_id, notification)
    {
        Ok(true) => SendOutcome::Sent,
        Ok(false) => SendOutcome::Full,
        Err(_) => SendOutcome::Closed,
    }
}

fn proto_log_entry(entry: LogEntry) -> proto::LogEntry {
    let fields = serde_json::Map::from_iter(entry.fields);
    proto::LogEntry {
        sequence: entry.sequence,
        timestamp_ms: entry.timestamp_ms,
        level: entry.level.as_str().to_owned(),
        target: entry.target,
        message: entry.message,
        fields: Some(proto_event_payload(fields)),
        file: entry.file,
        line: entry.line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::{LogFilterFile, LoggingService};

    fn test_logging_state() -> (
        ServerState,
        LoggingService,
        tracing::Dispatch,
        std::path::PathBuf,
    ) {
        let dir = std::env::temp_dir().join(format!("keeppeek-log-mod-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let filter_file = LogFilterFile::new(dir.join("log-filter"));
        let (logging, dispatch) = LoggingService::for_test(filter_file, "info");
        let state = ServerState::empty().with_logging(logging.clone());
        (state, logging, dispatch, dir)
    }

    #[test]
    fn log_snapshot_is_bounded_for_webrtc_control_channel() {
        let (state, _logging, dispatch, dir) = test_logging_state();
        let padding = "x".repeat(64);
        tracing::dispatcher::with_default(&dispatch, || {
            for index in 0..800 {
                tracing::info!(
                    target: "keeppeek::server::logging_test",
                    detail = %padding,
                    "diagnostic log line {index:04} with payload padding for sctp size check"
                );
            }
        });
        let control_ok::Result::LogSnapshotResult(snapshot) = get_log_snapshot(&state).unwrap()
        else {
            panic!("expected LogSnapshotResult");
        };
        assert!(snapshot.truncated);
        assert!(!snapshot.entries.is_empty());
        assert!(snapshot.entries.len() < 800);
        assert!(snapshot.encoded_len() <= MAX_LOG_SNAPSHOT_CONTROL_BYTES);
        assert_eq!(
            snapshot.oldest_sequence,
            snapshot.entries.first().map(|e| e.sequence)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subscribe_logs_handles_replay_above_queue_capacity_and_rapid_resubscribe() {
        let (state, logging, dispatch, dir) = test_logging_state();
        tracing::dispatcher::with_default(&dispatch, || {
            for index in 0..120 {
                tracing::info!(
                    target: "keeppeek::test",
                    "replay-entry-{index:03}"
                );
            }
        });
        let max_streams = logging.settings().buffer.max_streams;
        let _held: Vec<_> = (1..max_streams)
            .map(|_| logging.subscribe_raw(None, 0).unwrap())
            .collect();

        let session_id = SessionId::from_u64(77);
        let notifications = state.webrtc.stage_test_api_session(session_id, 8);
        let (tx, rx) = std::sync::mpsc::channel();
        let receiver_handle = std::thread::spawn(move || {
            let mut entries = 0usize;
            while let Some(item) = notifications.recv_notification_timeout(Duration::from_secs(2)) {
                if let Some(notification::Event::LogStreamEvent(ev)) = item.event
                    && matches!(ev.event, Some(log_stream_event::Event::Entry(_)))
                {
                    entries += 1;
                    if entries >= 120 {
                        break;
                    }
                }
            }
            let _ = tx.send(entries);
        });

        subscribe_logs(
            &state,
            session_id,
            proto::SubscribeLogs {
                after_sequence: None,
                tail: 200,
            },
        )
        .unwrap();
        let received = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        receiver_handle.join().unwrap();
        assert_eq!(received, 120);

        // With all other slots occupied (only 1 free slot), immediate re-subscribe must not 429.
        subscribe_logs(
            &state,
            session_id,
            proto::SubscribeLogs {
                after_sequence: None,
                tail: 10,
            },
        )
        .unwrap();
        close_session(&state, session_id);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
