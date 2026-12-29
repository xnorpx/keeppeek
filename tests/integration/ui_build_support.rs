#[path = "../../build_support/ui_build.rs"]
mod ui_build;

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use ui_build::{
    PREBUILT_UI_DIR_ENV, compute_ui_inputs_fingerprint, is_ui_build_cached,
    resolve_prebuilt_ui_dir, wait_child_with_timeout, write_ui_build_stamp,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock must be after UNIX_EPOCH")
            .as_nanos();
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "keeppeek-ui-build-test-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("test temp dir must be creatable");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn spawn_exit_command(exit_code: u8) -> std::process::Child {
    #[cfg(windows)]
    let mut command = {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", &format!("exit {exit_code}")]);
        cmd
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!("exit {exit_code}")]);
        cmd
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("exit helper command must spawn")
}

fn spawn_stalled_command() -> std::process::Child {
    #[cfg(windows)]
    let mut command = {
        let mut cmd = Command::new("ping");
        cmd.args(["-n", "31", "127.0.0.1"]);
        cmd
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        cmd
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("stalled helper command must spawn")
}

#[test]
fn unset_or_empty_prebuilt_ui_dir_returns_none() {
    let manifest_dir = TempDir::new("empty");
    assert_eq!(
        resolve_prebuilt_ui_dir(manifest_dir.path(), None).unwrap(),
        None
    );
    assert_eq!(
        resolve_prebuilt_ui_dir(manifest_dir.path(), Some(OsStr::new(""))).unwrap(),
        None
    );
}

#[test]
fn valid_absolute_and_relative_prebuilt_ui_dirs_resolve_cleanly() {
    let manifest_dir = TempDir::new("valid");
    let prebuilt_dir = manifest_dir.path().join("prebuilt").join("ui");
    fs::create_dir_all(&prebuilt_dir).unwrap();
    fs::write(prebuilt_dir.join("index.html"), "<!doctype html>").unwrap();

    let resolved_abs = resolve_prebuilt_ui_dir(manifest_dir.path(), Some(prebuilt_dir.as_os_str()))
        .unwrap()
        .unwrap();
    assert_eq!(resolved_abs, prebuilt_dir);

    let resolved_rel =
        resolve_prebuilt_ui_dir(manifest_dir.path(), Some(OsStr::new("prebuilt/ui")))
            .unwrap()
            .unwrap();
    assert_eq!(resolved_rel, manifest_dir.path().join("prebuilt/ui"));
    assert!(resolved_rel.join("index.html").is_file());
}

#[test]
fn missing_prebuilt_ui_dir_fails_with_not_found() {
    let manifest_dir = TempDir::new("missing-dir");
    let error = resolve_prebuilt_ui_dir(manifest_dir.path(), Some(OsStr::new("does-not-exist")))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(error.to_string().contains(PREBUILT_UI_DIR_ENV));
}

#[test]
fn prebuilt_ui_dir_without_index_html_fails_with_not_found() {
    let manifest_dir = TempDir::new("missing-index");
    let prebuilt_dir = manifest_dir.path().join("ui-build");
    fs::create_dir_all(&prebuilt_dir).unwrap();

    let error =
        resolve_prebuilt_ui_dir(manifest_dir.path(), Some(prebuilt_dir.as_os_str())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert!(error.to_string().contains(PREBUILT_UI_DIR_ENV));
    assert!(error.to_string().contains("index.html"));
}

#[test]
fn prebuilt_ui_dir_with_directory_index_html_fails_with_invalid_input() {
    let manifest_dir = TempDir::new("dir-index");
    let prebuilt_dir = manifest_dir.path().join("ui-build");
    fs::create_dir_all(prebuilt_dir.join("index.html")).unwrap();

    let error =
        resolve_prebuilt_ui_dir(manifest_dir.path(), Some(prebuilt_dir.as_os_str())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains(PREBUILT_UI_DIR_ENV));
}

#[test]
fn wait_child_with_timeout_returns_exit_status_for_fast_commands() {
    let mut ok_child = spawn_exit_command(0);
    let ok_status = wait_child_with_timeout(&mut ok_child, Duration::from_secs(5)).unwrap();
    assert!(ok_status.success());

    let mut fail_child = spawn_exit_command(1);
    let fail_status = wait_child_with_timeout(&mut fail_child, Duration::from_secs(5)).unwrap();
    assert!(!fail_status.success());
}

#[test]
fn wait_child_with_timeout_kills_stalled_command_and_returns_timed_out() {
    let started = Instant::now();
    let mut stalled = spawn_stalled_command();

    let error = wait_child_with_timeout(&mut stalled, Duration::from_millis(150)).unwrap_err();
    let elapsed = started.elapsed();

    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(error.to_string().contains("timed out"));
    assert!(
        elapsed < Duration::from_secs(5),
        "stalled child took too long to terminate: {elapsed:?}"
    );
}

#[test]
fn ui_build_fingerprint_caches_unchanged_inputs_and_invalidates_on_edit() {
    let manifest_dir = TempDir::new("fingerprint");
    let src_dir = manifest_dir.path().join("ui").join("src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("app.ts"), "export const v = 1;").unwrap();
    fs::write(manifest_dir.path().join("ui").join("package.json"), "{}").unwrap();

    let required = ["ui/src", "ui/package.json"];
    let optional = ["ui/static"];
    let first = compute_ui_inputs_fingerprint(manifest_dir.path(), &required, &optional).unwrap();
    let second = compute_ui_inputs_fingerprint(manifest_dir.path(), &required, &optional).unwrap();
    assert_eq!(first, second);

    let cargo_ui_dir = manifest_dir.path().join("cache");
    let ui_build_dir = cargo_ui_dir.join("build");
    fs::create_dir_all(&ui_build_dir).unwrap();
    assert!(!is_ui_build_cached(&cargo_ui_dir, &ui_build_dir, &first));

    write_ui_build_stamp(&cargo_ui_dir, &first).unwrap();
    assert!(!is_ui_build_cached(&cargo_ui_dir, &ui_build_dir, &first));

    fs::write(ui_build_dir.join("index.html"), "<!doctype html>").unwrap();
    assert!(is_ui_build_cached(&cargo_ui_dir, &ui_build_dir, &first));

    fs::write(src_dir.join("app.ts"), "export const v = 2;").unwrap();
    let changed = compute_ui_inputs_fingerprint(manifest_dir.path(), &required, &optional).unwrap();
    assert_ne!(first, changed);
    assert!(!is_ui_build_cached(&cargo_ui_dir, &ui_build_dir, &changed));
}
