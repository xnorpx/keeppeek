use std::{
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

struct State {
    cancelled: Mutex<bool>,
    changed: Condvar,
}

/// A cloneable cancellation signal for blocking worker loops.
#[derive(Clone)]
pub struct Shutdown(Arc<State>);

/// A cloneable signal indicating that the process should restart after shutdown.
#[derive(Clone, Default)]
pub struct Restart(Arc<AtomicBool>);

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

impl Shutdown {
    /// Creates an active, uncancelled shutdown signal.
    pub fn new() -> Self {
        Self(Arc::new(State {
            cancelled: Mutex::new(false),
            changed: Condvar::new(),
        }))
    }

    /// Requests cancellation and wakes all waiting clones.
    pub fn cancel(&self) {
        let mut cancelled = self.0.cancelled.lock().unwrap();
        *cancelled = true;
        self.0.changed.notify_all();
    }

    /// Reports whether any caller cancelled this signal.
    pub fn is_cancelled(&self) -> bool {
        *self.0.cancelled.lock().unwrap()
    }

    /// Waits for cancellation or until the supplied duration elapses.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let mut cancelled = self.0.cancelled.lock().unwrap();
        if *cancelled || timeout.is_zero() {
            return *cancelled;
        }
        let Some(deadline) = Instant::now().checked_add(timeout) else {
            cancelled = self
                .0
                .changed
                .wait_while(cancelled, |cancelled| !*cancelled)
                .unwrap();
            return *cancelled;
        };
        // Loop until the deadline so spurious Condvar wakeups cannot cut backoff waits short.
        while !*cancelled {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            (cancelled, _) = self.0.changed.wait_timeout(cancelled, remaining).unwrap();
        }
        *cancelled
    }
}

impl Restart {
    pub fn request(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_requested(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

pub fn restart_current_process() -> anyhow::Result<()> {
    let executable = std::env::current_exe()?;
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        Err(Command::new(executable).args(args).exec().into())
    }

    #[cfg(not(unix))]
    {
        Command::new(executable).args(args).spawn()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Restart, Shutdown};
    use std::time::Duration;

    #[test]
    fn cancellation_is_visible_to_all_clones() {
        let shutdown = Shutdown::new();
        let clone = shutdown.clone();
        assert!(!clone.wait_timeout(Duration::ZERO));
        shutdown.cancel();
        assert!(clone.is_cancelled());
        assert!(clone.wait_timeout(Duration::ZERO));
    }

    #[test]
    fn wait_timeout_waits_full_duration_until_cancelled() {
        let shutdown = Shutdown::new();
        let started = std::time::Instant::now();
        assert!(!shutdown.wait_timeout(Duration::from_millis(60)));
        assert!(started.elapsed() >= Duration::from_millis(50));
    }

    #[test]
    fn restart_request_is_visible_to_all_clones() {
        let restart = Restart::default();
        let clone = restart.clone();
        assert!(!clone.is_requested());
        restart.request();
        assert!(clone.is_requested());
    }
}
