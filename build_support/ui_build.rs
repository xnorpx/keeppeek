use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};

pub const PREBUILT_UI_DIR_ENV: &str = "KEEPPEEK_PREBUILT_UI_DIR";
pub const UI_BUILD_STAMP_FILE: &str = "ui-inputs.sha256";
const UI_BUILD_POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_UI_TREE_DEPTH: usize = 32;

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

/// Computes a deterministic SHA-256 fingerprint over all UI build inputs.
///
/// Missing paths in `optional_inputs` are skipped cleanly.
///
/// # Errors
/// Returns an error if a required input is unavailable, a directory exceeds the depth limit,
/// or file reading fails.
///
/// # Panics
/// Panics if `manifest_dir` is empty.
pub fn compute_ui_inputs_fingerprint(
    manifest_dir: &Path,
    required_inputs: &[&str],
    optional_inputs: &[&str],
) -> io::Result<String> {
    assert!(
        !manifest_dir.as_os_str().is_empty(),
        "CARGO_MANIFEST_DIR must not be empty"
    );
    let mut files = Vec::new();
    for input in required_inputs {
        collect_input_files(manifest_dir, &manifest_dir.join(input), true, 0, &mut files)?;
    }
    for input in optional_inputs {
        collect_input_files(
            manifest_dir,
            &manifest_dir.join(input),
            false,
            0,
            &mut files,
        )?;
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut hasher = Sha256::new();
    for (rel_key, abs_path) in files {
        let bytes = fs::read(&abs_path)?;
        hasher.update((rel_key.len() as u64).to_be_bytes());
        hasher.update(rel_key.as_bytes());
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(&bytes);
    }
    Ok(encode_lower_hex(hasher.finalize()))
}

/// Returns whether the cached UI output matches `expected_fingerprint` and has `index.html`.
pub fn is_ui_build_cached(
    cargo_ui_dir: &Path,
    ui_build_dir: &Path,
    expected_fingerprint: &str,
) -> bool {
    if expected_fingerprint.is_empty() || !ui_build_dir.join("index.html").is_file() {
        return false;
    }
    let stamp_path = cargo_ui_dir.join(UI_BUILD_STAMP_FILE);
    fs::read_to_string(stamp_path)
        .map(|stored| stored.trim() == expected_fingerprint)
        .unwrap_or(false)
}

/// Persists the UI input fingerprint after a verified UI build.
///
/// # Errors
/// Returns any filesystem error encountered while writing the stamp file.
pub fn write_ui_build_stamp(cargo_ui_dir: &Path, fingerprint: &str) -> io::Result<()> {
    assert!(
        !fingerprint.is_empty(),
        "UI build fingerprint must not be empty"
    );
    fs::write(cargo_ui_dir.join(UI_BUILD_STAMP_FILE), fingerprint)
}

fn collect_input_files(
    manifest_dir: &Path,
    path: &Path,
    required: bool,
    depth: usize,
    output: &mut Vec<(String, PathBuf)>,
) -> io::Result<()> {
    if depth > MAX_UI_TREE_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "UI input directory exceeds max depth {MAX_UI_TREE_DEPTH}: {}",
                path.display()
            ),
        ));
    }
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() {
        let rel = path
            .strip_prefix(manifest_dir)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        output.push((rel, path.to_path_buf()));
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        collect_input_files(manifest_dir, &entry?.path(), required, depth + 1, output)?;
    }
    Ok(())
}

fn encode_lower_hex(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(HEX[(byte >> 4) as usize]));
        output.push(char::from(HEX[(byte & 0x0f) as usize]));
    }
    output
}
