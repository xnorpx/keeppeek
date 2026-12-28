use std::collections::BTreeMap;
use std::fmt::Write as _;

use tracing::{Event, Subscriber, field::Visit};
use tracing_subscriber::Layer;
use tracing_subscriber::{layer::Context, registry::LookupSpan};

use super::LogHub;

const MAX_EVENT_FIELDS: usize = 64;
const MAX_SPAN_PARENTS: usize = 32;
// Windows ReportEventW rejects individual strings longer than 31,839 UTF-16 code units.
const EVENT_LOG_MESSAGE_UTF16_MAX: usize = 16_384;

const _: () = {
    assert!(MAX_EVENT_FIELDS > 0);
    assert!(MAX_SPAN_PARENTS > 0);
    assert!(EVENT_LOG_MESSAGE_UTF16_MAX > 0);
    assert!(EVENT_LOG_MESSAGE_UTF16_MAX <= 31_839);
};

#[cfg(windows)]
#[repr(transparent)]
#[derive(Clone, Copy)]
struct EventSourceHandle(*mut std::ffi::c_void);

#[cfg(windows)]
// SAFETY: Event source handles from `RegisterEventSourceW` are safe to move across threads and are
// closed once in `EventLogLayer::drop`.
unsafe impl Send for EventSourceHandle {}

#[cfg(windows)]
// SAFETY: `ReportEventW` accepts concurrent calls on the same registered event source handle.
unsafe impl Sync for EventSourceHandle {}

#[cfg(windows)]
pub(super) struct EventLogLayer {
    event_source: EventSourceHandle,
    hub: LogHub,
}

#[cfg(windows)]
impl EventLogLayer {
    // ponytail: sends plain formatted text strings to Windows Application Event Log without a
    // compiled MC message table DLL; add an event-message resource DLL only if localized event IDs
    // are needed.
    pub(super) fn new(source_name: &str, hub: LogHub) -> windows::core::Result<Self> {
        use windows::Win32::System::EventLog::RegisterEventSourceW;
        use windows::core::{HSTRING, PCWSTR};

        assert!(
            !source_name.is_empty(),
            "Windows Event Log source name must not be empty"
        );
        let wide_source = HSTRING::from(source_name);
        // SAFETY: `PCWSTR::null()` selects the local machine and `wide_source` is NUL-terminated.
        let handle = unsafe { RegisterEventSourceW(PCWSTR::null(), &wide_source) }?;
        if handle.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        Ok(Self {
            event_source: EventSourceHandle(handle.0),
            hub,
        })
    }
}

#[cfg(windows)]
impl Drop for EventLogLayer {
    fn drop(&mut self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::EventLog::DeregisterEventSource;

        // SAFETY: `self.event_source` came from `RegisterEventSourceW` and drops once.
        let _ = unsafe { DeregisterEventSource(HANDLE(self.event_source.0)) };
    }
}

#[cfg(windows)]
pub(super) fn write_error(source_name: &str, message: &str) {
    use windows::Win32::System::EventLog::{
        DeregisterEventSource, EVENTLOG_ERROR_TYPE, RegisterEventSourceW,
    };
    use windows::core::{HSTRING, PCWSTR};

    if source_name.is_empty() {
        return;
    }
    let wide_source = HSTRING::from(source_name);
    // SAFETY: `PCWSTR::null()` selects the local machine and `wide_source` is NUL-terminated.
    let Ok(handle) = (unsafe { RegisterEventSourceW(PCWSTR::null(), &wide_source) }) else {
        return;
    };
    if handle.is_invalid() {
        return;
    }
    report_event(EventSourceHandle(handle.0), EVENTLOG_ERROR_TYPE, 0, message);
    // SAFETY: `handle` came from `RegisterEventSourceW` and is deregistered once here.
    let _ = unsafe { DeregisterEventSource(handle) };
}

#[cfg(windows)]
fn report_event(
    event_source: EventSourceHandle,
    event_type: windows::Win32::System::EventLog::REPORT_EVENT_TYPE,
    event_id: u32,
    message: &str,
) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::EventLog::ReportEventW;
    use windows::core::PCWSTR;

    let wide_message = encode_event_log_utf16(message, EVENT_LOG_MESSAGE_UTF16_MAX);
    let strings = [PCWSTR(wide_message.as_ptr())];
    // SAFETY: `event_source` is live and `wide_message` is NUL-terminated for this call.
    let _ = unsafe {
        ReportEventW(
            HANDLE(event_source.0),
            event_type,
            0,
            event_id,
            None,
            0,
            Some(&strings),
            None,
        )
    };
}

#[cfg(windows)]
impl<S> Layer<S> for EventLogLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        use tracing::Level;
        use windows::Win32::System::EventLog::{
            EVENTLOG_ERROR_TYPE, EVENTLOG_INFORMATION_TYPE, EVENTLOG_WARNING_TYPE,
        };

        let formatted = format_redacted_event(&self.hub, event, &context);
        let event_type = match *event.metadata().level() {
            Level::ERROR => EVENTLOG_ERROR_TYPE,
            Level::WARN => EVENTLOG_WARNING_TYPE,
            Level::INFO | Level::DEBUG | Level::TRACE => EVENTLOG_INFORMATION_TYPE,
        };
        report_event(
            self.event_source,
            event_type,
            formatted.event_id,
            &formatted.message,
        );
    }
}

struct FormattedEvent {
    event_id: u32,
    message: String,
}

fn format_redacted_event<S>(
    hub: &LogHub,
    event: &Event<'_>,
    context: &Context<'_, S>,
) -> FormattedEvent
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let mut visitor = EventVisitor::default();
    event.record(&mut visitor);

    let mut raw = String::new();
    let headline = visitor
        .message
        .as_deref()
        .unwrap_or_else(|| event.metadata().name());
    let _ = writeln!(raw, "[{}] {headline}", event.metadata().target());

    if let Some(scope) = context.event_scope(event) {
        let mut parents: Vec<&str> = scope
            .take(MAX_SPAN_PARENTS)
            .map(|span| span.name())
            .collect();
        if !parents.is_empty() {
            parents.reverse();
            raw.push_str("\nsource: ");
            for (index, name) in parents.iter().enumerate() {
                if index > 0 {
                    raw.push_str(" / ");
                }
                raw.push_str(name);
            }
            raw.push('\n');
        }
    }

    for (key, value) in &visitor.fields {
        let _ = writeln!(raw, "{key}: {value}");
    }

    let redacted = hub.redact_output(raw.trim_end());
    FormattedEvent {
        event_id: visitor.event_id.unwrap_or(0),
        message: redacted,
    }
}

fn encode_event_log_utf16(input: &str, max_utf16_units: usize) -> Vec<u16> {
    let mut wide = Vec::with_capacity(input.len().min(max_utf16_units).saturating_add(1));
    let mut used_units = 0_usize;
    let mut buf = [0_u16; 2];
    for raw_ch in input.chars() {
        let ch = if raw_ch == '\0' { '\u{FFFD}' } else { raw_ch };
        let encoded = ch.encode_utf16(&mut buf);
        if used_units + encoded.len() > max_utf16_units {
            break;
        }
        wide.extend_from_slice(encoded);
        used_units += encoded.len();
    }
    wide.push(0);
    wide
}

#[derive(Default)]
struct EventVisitor {
    event_id: Option<u32>,
    message: Option<String>,
    fields: BTreeMap<String, String>,
}

impl EventVisitor {
    fn insert_field(&mut self, name: &str, value: String) {
        if self.fields.contains_key(name) || self.fields.len() < MAX_EVENT_FIELDS {
            self.fields.insert(name.to_owned(), value);
        }
    }
}

impl Visit for EventVisitor {
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name().eq_ignore_ascii_case("id")
            && let Ok(event_id) = u32::try_from(value)
        {
            self.event_id = Some(event_id);
        } else {
            self.insert_field(field.name(), value.to_string());
        }
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        if field.name().eq_ignore_ascii_case("id")
            && let Ok(event_id) = u32::try_from(value)
        {
            self.event_id = Some(event_id);
        } else {
            self.insert_field(field.name(), value.to_string());
        }
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.insert_field(field.name(), value.to_string());
    }

    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        self.insert_field(field.name(), value.to_string());
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_owned());
        } else {
            self.insert_field(field.name(), format!("{value:?}"));
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.insert_field(field.name(), format!("{value:?}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::dispatcher::Dispatch;
    use tracing_subscriber::{Registry, prelude::*};

    use super::*;

    #[derive(Clone, Default)]
    struct CapturedEventLog {
        hub: LogHub,
        events: Arc<Mutex<Vec<(u32, String)>>>,
    }

    impl<S> Layer<S> for CapturedEventLog
    where
        S: Subscriber + for<'lookup> LookupSpan<'lookup>,
    {
        fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
            let formatted = format_redacted_event(&self.hub, event, &context);
            self.events
                .lock()
                .unwrap()
                .push((formatted.event_id, formatted.message));
        }
    }

    #[test]
    fn formats_spans_extracts_event_id_and_redacts_secrets() {
        let hub = LogHub::default();
        hub.set_sensitive_values(["CamSecret99".to_owned()]);
        let sink = CapturedEventLog {
            hub,
            events: Arc::new(Mutex::new(Vec::new())),
        };
        let dispatch = Dispatch::new(Registry::default().with(sink.clone()));

        tracing::dispatcher::with_default(&dispatch, || {
            let outer = tracing::info_span!("service");
            let _outer_guard = outer.enter();
            let inner = tracing::info_span!("supervisor");
            let _inner_guard = inner.enter();
            tracing::warn!(
                target: "keeppeek::service",
                id = 42_u64,
                detail = "auth CamSecret99 failed",
                "child exited"
            );
        });

        let events = sink.events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, 42);
        assert!(events[0].1.contains("[keeppeek::service] child exited"));
        assert!(events[0].1.contains("source: service / supervisor"));
        assert!(events[0].1.contains("[REDACTED]"));
        assert!(!events[0].1.contains("CamSecret99"));
    }

    #[test]
    fn truncates_utf16_messages_on_character_boundaries_and_replaces_nul() {
        // Each '🎥' encodes as a UTF-16 surrogate pair (2 UTF-16 code units).
        let input = "🎥".repeat(10);
        let wide = encode_event_log_utf16(&input, 7);
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(wide.len() - 1, 6);
        assert_eq!(
            String::from_utf16(&wide[..wide.len() - 1]).unwrap(),
            "🎥🎥🎥"
        );

        let with_nul = encode_event_log_utf16("a\0b", 16);
        assert_eq!(with_nul.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&with_nul[..with_nul.len() - 1]).unwrap(),
            "a\u{FFFD}b"
        );

        let capped = encode_event_log_utf16(
            &"a".repeat(EVENT_LOG_MESSAGE_UTF16_MAX + 5),
            EVENT_LOG_MESSAGE_UTF16_MAX,
        );
        assert_eq!(capped.len(), EVENT_LOG_MESSAGE_UTF16_MAX + 1);
        assert_eq!(capped.last(), Some(&0));
    }
}
