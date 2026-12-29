//! Foreground-only, read-only terminal dashboard.
#[cfg(test)]
mod benchmark;
mod snapshot;

use crate::{
    health::ServerHealthResponse,
    logging::{ConsolePause, LogHub},
    shutdown::Shutdown,
};
pub use keeppeek_tui::DashboardMode;
use keeppeek_tui::{CancelSignal, Latest, Presentation};
use std::{
    ffi::OsStr,
    io::IsTerminal,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

const NON_INTERACTIVE_DIAGNOSTIC: &str =
    "KeepPeek dashboard requires an interactive terminal. Continuing with plain logs.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TerminalProbe {
    stdin_tty: bool,
    stdout_tty: bool,
    stderr_tty: bool,
    term_supports_screen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupDecision {
    StartDashboard,
    PlainLogs { diagnostic: Option<&'static str> },
}

fn term_supports_screen(term: Option<&OsStr>, is_windows: bool) -> bool {
    term.map_or(is_windows, |value| !value.is_empty() && value != "dumb")
}

fn current_terminal_probe() -> TerminalProbe {
    let term = std::env::var_os("TERM");
    TerminalProbe {
        stdin_tty: std::io::stdin().is_terminal(),
        stdout_tty: std::io::stdout().is_terminal(),
        stderr_tty: std::io::stderr().is_terminal(),
        term_supports_screen: term_supports_screen(term.as_deref(), cfg!(windows)),
    }
}

const fn resolve_presentation(mode: DashboardMode, probe: TerminalProbe) -> Presentation {
    if matches!(mode, DashboardMode::Never) {
        return Presentation::Plain;
    }
    if probe.stdin_tty && probe.stdout_tty && probe.stderr_tty && probe.term_supports_screen {
        return Presentation::Dashboard;
    }
    match mode {
        DashboardMode::Always => Presentation::Unavailable,
        DashboardMode::Auto | DashboardMode::Never => Presentation::Plain,
    }
}

const fn startup_decision(presentation: Presentation) -> StartupDecision {
    match presentation {
        Presentation::Dashboard => StartupDecision::StartDashboard,
        Presentation::Plain => StartupDecision::PlainLogs { diagnostic: None },
        Presentation::Unavailable => StartupDecision::PlainLogs {
            diagnostic: Some(NON_INTERACTIVE_DIAGNOSTIC),
        },
    }
}

impl CancelSignal for Shutdown {
    fn cancel(&self) {
        Self::cancel(self);
    }

    fn is_cancelled(&self) -> bool {
        Self::is_cancelled(self)
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        Self::wait_timeout(self, timeout)
    }
}

struct CancelOnDrop(Shutdown);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(crate) struct Dashboard {
    stop: Shutdown,
    finished: mpsc::Receiver<()>,
}

impl Dashboard {
    pub(crate) fn start(
        mode: DashboardMode,
        shutdown: Shutdown,
        collect: impl Fn() -> Option<ServerHealthResponse> + Send + 'static,
        redactor: LogHub,
    ) -> Option<Self> {
        match startup_decision(resolve_presentation(mode, current_terminal_probe())) {
            StartupDecision::PlainLogs { diagnostic } => {
                if let Some(message) = diagnostic {
                    eprintln!("{message}");
                }
                return None;
            }
            StartupDecision::StartDashboard => {}
        }
        let stop = Shutdown::new();
        let presentation_stop = stop.clone();
        let (done, finished) = mpsc::sync_channel(1);
        let owner = thread::Builder::new()
            .name("terminal-dashboard".into())
            .spawn(move || {
                let _collector_lifetime = CancelOnDrop(presentation_stop.clone());
                let latest = Latest::default();
                let writer = latest.clone();
                let collector_stop = presentation_stop.clone();
                let server_stop = shutdown.clone();
                let result = keeppeek_tui::present(
                    &latest,
                    &presentation_stop,
                    &shutdown,
                    ConsolePause::acquire,
                    move || {
                        thread::Builder::new()
                            .name("terminal-health".into())
                            .spawn(move || {
                                run_collector(
                                    writer,
                                    collector_stop,
                                    server_stop,
                                    collect,
                                    redactor,
                                    Duration::from_secs(2),
                                );
                            })
                            .map(|_| ())
                    },
                );
                presentation_stop.cancel();
                if let Err(error) = result {
                    eprintln!(
                        "KeepPeek dashboard closed ({:?}). Continuing with plain logs.",
                        error.kind()
                    );
                }
                let _ = done.send(());
            });
        if let Err(error) = owner {
            eprintln!(
                "KeepPeek dashboard could not start ({:?}). Continuing with plain logs.",
                error.kind()
            );
            return None;
        }
        Some(Self { stop, finished })
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.stop.cancel();
        if matches!(
            self.finished.recv_timeout(Duration::from_millis(500)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            keeppeek_tui::restore_before_exit();
        }
    }
}

fn run_collector(
    writer: Latest,
    collector_stop: Shutdown,
    server_stop: Shutdown,
    collect: impl Fn() -> Option<ServerHealthResponse>,
    redactor: LogHub,
    cadence: Duration,
) {
    let _screen_lifetime = CancelOnDrop(collector_stop.clone());
    while !collector_stop.is_cancelled() && !server_stop.is_cancelled() {
        let snapshot = collect().map(|health| Arc::new(snapshot::from_health(health, &redactor)));
        writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update(snapshot, Instant::now());
        if collector_stop.wait_timeout(cadence) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn slow_collector_stays_single_flight_skips_ticks_and_recovers_after_failure() {
        let latest = Latest::default();
        let stop = Shutdown::new();
        let server = Shutdown::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));

        let c_calls = calls.clone();
        let c_max = max_in_flight.clone();
        let c_latest = latest.clone();
        let handle = thread::spawn(move || {
            run_collector(
                c_latest,
                stop.clone(),
                server,
                move || {
                    let active = in_flight.fetch_add(1, Ordering::AcqRel) + 1;
                    c_max.fetch_max(active, Ordering::AcqRel);
                    let attempt = c_calls.fetch_add(1, Ordering::AcqRel) + 1;
                    thread::sleep(Duration::from_millis(45));
                    in_flight.fetch_sub(1, Ordering::AcqRel);
                    if attempt == 2 {
                        None
                    } else {
                        if attempt >= 3 {
                            stop.cancel();
                        }
                        Some(snapshot::test_server_health(
                            Vec::new(),
                            Vec::new(),
                            attempt as u64,
                        ))
                    }
                },
                LogHub::default(),
                Duration::from_millis(10),
            );
        });
        handle.join().unwrap();
        assert_eq!(max_in_flight.load(Ordering::Acquire), 1);
        assert_eq!(calls.load(Ordering::Acquire), 3);
        let obs = latest.lock().unwrap().read_for_render();
        assert_eq!(obs.snapshot.as_ref().unwrap().uptime_s, 3);
        assert!(obs.failed_at.is_none());
    }

    #[test]
    fn tui_mode_resolution_covers_all_modes_and_tty_combinations() {
        for bits in 0_u8..16 {
            let probe = TerminalProbe {
                stdin_tty: bits & 1 != 0,
                stdout_tty: bits & 2 != 0,
                stderr_tty: bits & 4 != 0,
                term_supports_screen: bits & 8 != 0,
            };
            let full_tty = bits == 15;

            let auto = resolve_presentation(DashboardMode::Auto, probe);
            let always = resolve_presentation(DashboardMode::Always, probe);
            let never = resolve_presentation(DashboardMode::Never, probe);

            if full_tty {
                assert_eq!(auto, Presentation::Dashboard);
                assert_eq!(always, Presentation::Dashboard);
                assert_eq!(startup_decision(auto), StartupDecision::StartDashboard);
                assert_eq!(startup_decision(always), StartupDecision::StartDashboard);
            } else {
                assert_eq!(auto, Presentation::Plain);
                assert_eq!(always, Presentation::Unavailable);
                assert_eq!(
                    startup_decision(auto),
                    StartupDecision::PlainLogs { diagnostic: None }
                );
                assert_eq!(
                    startup_decision(always),
                    StartupDecision::PlainLogs {
                        diagnostic: Some(NON_INTERACTIVE_DIAGNOSTIC),
                    }
                );
            }
            assert_eq!(never, Presentation::Plain);
            assert_eq!(
                startup_decision(never),
                StartupDecision::PlainLogs { diagnostic: None }
            );
        }
    }

    #[test]
    fn tui_term_screen_support_handles_windows_and_unix_defaults() {
        assert!(!term_supports_screen(None, false));
        assert!(term_supports_screen(None, true));
        for is_windows in [false, true] {
            assert!(!term_supports_screen(Some(OsStr::new("")), is_windows));
            assert!(!term_supports_screen(Some(OsStr::new("dumb")), is_windows));
            assert!(term_supports_screen(
                Some(OsStr::new("xterm-256color")),
                is_windows
            ));
        }
    }

    #[test]
    fn tui_mode_cli_parsing_and_never_startup_require_no_tty() {
        use clap::ValueEnum as _;

        assert_eq!(DashboardMode::default(), DashboardMode::Auto);
        assert_eq!(
            DashboardMode::from_str("auto", false),
            Ok(DashboardMode::Auto)
        );
        assert_eq!(
            DashboardMode::from_str("always", false),
            Ok(DashboardMode::Always)
        );
        assert_eq!(
            DashboardMode::from_str("never", false),
            Ok(DashboardMode::Never)
        );
        assert!(DashboardMode::from_str("invalid-dashboard-setting", false).is_err());
        assert!(DashboardMode::from_str("", false).is_err());

        assert_eq!(DashboardMode::Never.presentation(), Presentation::Plain);
        assert!(
            Dashboard::start(
                DashboardMode::Never,
                Shutdown::new(),
                || None,
                LogHub::default()
            )
            .is_none()
        );
    }
}
