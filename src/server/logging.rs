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
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const LOG_STREAM_POLL_INTERVAL: Duration = Duration::from_millis(200);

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
    let cancelled = state
        .log_streams
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&session_id);
    if let Some(cancelled) = cancelled {
        cancelled.store(true, Ordering::Release);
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
    Ok(control_ok::Result::LogSnapshotResult(
        proto::LogSnapshotResult {
            entries: snapshot.entries.into_iter().map(proto_log_entry).collect(),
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
        },
    ))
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
    state
        .log_streams
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(session_id, Arc::clone(&cancelled));

    let state_clone = state.clone();
    let builder = std::thread::Builder::new().name(format!("keeppeek-logs-{session_id}"));
    if builder
        .spawn(move || {
            pump_log_subscription(
                &state_clone,
                session_id,
                &mut subscription,
                replay_truncated,
                &cancelled,
            );
            let mut active = state_clone
                .log_streams
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if active
                .get(&session_id)
                .is_some_and(|flag| Arc::ptr_eq(flag, &cancelled))
            {
                active.remove(&session_id);
            }
        })
        .is_err()
    {
        close_session(state, session_id);
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "unable to start log stream worker",
        ));
    }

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
    if replay_truncated
        && !send_log_event(
            state,
            session_id,
            log_stream_event::Event::ReplayTruncated(proto::LogStreamReplayTruncated {}),
        )
    {
        return;
    }
    while !cancelled.load(Ordering::Acquire) {
        let Some(entry) = subscription.pop_replay() else {
            break;
        };
        if !send_log_event(
            state,
            session_id,
            log_stream_event::Event::Entry(proto_log_entry(entry)),
        ) {
            return;
        }
    }
    while !cancelled.load(Ordering::Acquire) {
        let dropped = subscription.take_dropped();
        if dropped > 0
            && !send_log_event(
                state,
                session_id,
                log_stream_event::Event::Gap(proto::LogStreamGap { dropped }),
            )
        {
            return;
        }
        match subscription.next_timeout(LOG_STREAM_POLL_INTERVAL) {
            Ok(entry) => {
                if !send_log_event(
                    state,
                    session_id,
                    log_stream_event::Event::Entry(proto_log_entry(entry)),
                ) {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn send_log_event(
    state: &ServerState,
    session_id: SessionId,
    event: log_stream_event::Event,
) -> bool {
    let notification = proto::Notification {
        event: Some(notification::Event::LogStreamEvent(proto::LogStreamEvent {
            event: Some(event),
        })),
    };
    state
        .webrtc
        .try_enqueue_api_notification(session_id, notification)
        .is_ok_and(|enqueued| enqueued)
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
