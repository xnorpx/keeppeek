use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};

pub const PREBUILT_UI_DIR_ENV: &str = "KEEPPEEK_PREBUILT_UI_DIR";
const UI_BUILD_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Resolves and validates an optional prebuilt UI directory from `KEEPPEEK_PREBUILT_UI_DIR`.
///
/// Relative paths resolve against `manifest_dir`. Returns `Ok(None)` when `raw` is unset or empty.
///
/// # Errors
/// Returns an error if the resolved path is not valid UTF-8, does not exist as a directory, or
/// does not contain a regular `index.html` file.
///
/// # Panics
/// Panics if `manifest_dir` is empty.
pub fn resolve_prebuilt_ui_dir(
    manifest_dir: &Path,
    raw: Option<&OsStr>,
) -> io::Result<Option<PathBuf>> {
    assert!(
        !manifest_dir.as_os_str().is_empty(),
        "CARGO_MANIFEST_DIR must not be empty"
    );
    let Some(value) = raw.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let candidate = Path::new(value);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        manifest_dir.join(candidate)
    };
    if resolved.to_str().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{PREBUILT_UI_DIR_ENV} path must be valid UTF-8"),
        ));
    }
    if !resolved.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "{PREBUILT_UI_DIR_ENV} directory does not exist: {}",
                resolved.display()
            ),
        ));
    }

    let index_html = resolved.join("index.html");
    match fs::metadata(&index_html) {
        Ok(metadata) if metadata.is_file() => Ok(Some(resolved)),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{PREBUILT_UI_DIR_ENV} index.html must be a regular file: {}",
                index_html.display()
            ),
        )),
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!(
                "{PREBUILT_UI_DIR_ENV} is missing {}: {error}",
                index_html.display()
            ),
        )),
    }
}

/// Waits for a UI build child process up to `timeout`, killing and reaping it on expiration.
///
/// # Errors
/// Returns [`io::ErrorKind::TimedOut`] if the process does not exit before `timeout`, or any I/O
/// error reported by [`Child::try_wait`].
///
/// # Panics
/// Panics if `timeout` is zero.
pub fn wait_child_with_timeout(child: &mut Child, timeout: Duration) -> io::Result<ExitStatus> {
    assert!(!timeout.is_zero(), "UI build timeout must be nonzero");
    let deadline = Instant::now() + timeout;

    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "KeepPeek UI build timed out after {timeout:?}; run `bun run build` in ui/ to inspect output"
                ),
            ));
        }
        thread::sleep(UI_BUILD_POLL_INTERVAL.min(deadline.saturating_duration_since(now)));
    }
}
