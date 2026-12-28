mod camera_database;
mod ui_build;

use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    io::Cursor,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

const CAMERA_DATABASE_ARCHIVE_URL: &str =
    "https://github.com/ch-bas/cctv-camera-database/releases/download/v2.8.0/cameras.zip";
const CAMERA_DATABASE_ARCHIVE_SHA256: &str =
    "9b86ff8d4afa8721ab115e3fd0b04ca33a4b28e5b519d2283ea2ef68a0c8f009";
const CAMERA_DATABASE_ARCHIVE_ENV: &str = "KEEPPEEK_CAMERA_DATABASE_ARCHIVE";
const CAMERA_DATABASE_ARCHIVE_FILE: &str = "cameras.zip";
const CAMERA_DATABASE_FILES: &[&str] = &["cameras.json", "cameras.csv", "release-metadata.json"];
const UI_ASSETS_OUTPUT_FILE: &str = "ui_assets.rs";
const MAX_UI_ASSET_DEPTH: usize = 32;
const BUILD_COMMIT_SHA_ENV: &str = "KEEPPEEK_BUILD_COMMIT_SHA";
const BUILD_SEQ_ENV: &str = "KEEPPEEK_BUILD_SEQ";
const BUILD_CHANNEL_ENV: &str = "KEEPPEEK_BUILD_CHANNEL";
const UI_BUILD_DIR_ENV: &str = "KEEPPEEK_UI_BUILD_DIR";
const UI_BUILD_LOCK_RETRY: Duration = Duration::from_millis(100);
const UI_BUILD_LOCK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const UI_BUILD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

const UI_INPUTS: &[&str] = &[
    "schemas",
    "ui/src",
    "ui/.bun-version",
    "ui/bunfig.toml",
    "ui/components.json",
    "ui/package.json",
    "ui/tsconfig.json",
    "ui/vite.config.ts",
];

const OPTIONAL_UI_INPUTS: &[&str] = &["ui/static"];

fn main() -> io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // Debug catalog initialization exceeds the default 1 MiB Windows main-thread stack.
        println!("cargo::rustc-link-arg-bin=keeppeek=/STACK:2097152");
    }
    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("Cargo must set CARGO_MANIFEST_DIR"),
    );

    emit_build_provenance(&manifest_dir);
    println!("cargo:rerun-if-env-changed={CAMERA_DATABASE_ARCHIVE_ENV}");
    download_camera_database()?;

    let ui_build_dir = prepare_ui_build(&manifest_dir)?;
    generate_ui_assets_module(&ui_build_dir)?;

    Ok(())
}

fn prepare_ui_build(manifest_dir: &Path) -> io::Result<PathBuf> {
    println!(
        "cargo:rerun-if-env-changed={}",
        ui_build::PREBUILT_UI_DIR_ENV
    );
    if let Some(prebuilt_dir) = ui_build::resolve_prebuilt_ui_dir(
        manifest_dir,
        env::var_os(ui_build::PREBUILT_UI_DIR_ENV).as_deref(),
    )? {
        emit_rerun_if_changed(&prebuilt_dir, true)?;
        return Ok(prebuilt_dir);
    }

    for input in UI_INPUTS {
        emit_rerun_if_changed(&manifest_dir.join(input), true)?;
    }
    for input in OPTIONAL_UI_INPUTS {
        emit_rerun_if_changed(&manifest_dir.join(input), false)?;
    }

    let ui_dir = manifest_dir.join("ui");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must set OUT_DIR"));
    let mut out_dir_hasher = DefaultHasher::new();
    out_dir.hash(&mut out_dir_hasher);
    let cargo_ui_root = ui_dir.join(".cargo-ui");
    let cargo_ui_dir = cargo_ui_root.join(format!("{:016x}", out_dir_hasher.finish()));
    let ui_build_dir = cargo_ui_dir.join("build");
    let ui_build_lock = acquire_ui_build_lock(&cargo_ui_root)?;
    let fingerprint =
        ui_build::compute_ui_inputs_fingerprint(manifest_dir, UI_INPUTS, OPTIONAL_UI_INPUTS)?;
    if ui_build::is_ui_build_cached(&cargo_ui_dir, &ui_build_dir, &fingerprint) {
        drop(ui_build_lock);
        return Ok(ui_build_dir);
    }
    let mut child = Command::new("bun")
        .args(["run", "build"])
        .current_dir(&ui_dir)
        .env(UI_BUILD_DIR_ENV, &ui_build_dir)
        .spawn()
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "failed to start Bun for the KeepPeek UI: {error}. Install Bun, then run `bun install` in {}",
                    ui_dir.display()
                ),
            )
        })?;
    let status = ui_build::wait_child_with_timeout(&mut child, UI_BUILD_TIMEOUT)?;
    if !status.success() {
        return Err(io::Error::other(
            "KeepPeek UI build failed. Run `bun install` in ui and try again.",
        ));
    }

    if !ui_build_dir.join("index.html").is_file() {
        return Err(io::Error::other(format!(
            "KeepPeek UI build did not produce {}",
            ui_build_dir.join("index.html").display()
        )));
    }
    ui_build::write_ui_build_stamp(&cargo_ui_dir, &fingerprint)?;
    drop(ui_build_lock);
    Ok(ui_build_dir)
}

fn generate_ui_assets_module(ui_build_dir: &Path) -> io::Result<()> {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must set OUT_DIR"));
    let mut files = Vec::new();
    collect_ui_asset_files(ui_build_dir, ui_build_dir, 0, &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut source = String::from("static UI_ASSETS_ENTRIES: &[(&str, &[u8])] = &[\n");
    for (key, abs_path) in files {
        let abs_str = abs_path.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("UI asset path must be valid UTF-8: {}", abs_path.display()),
            )
        })?;
        use std::fmt::Write as _;
        writeln!(source, "    ({key:?}, include_bytes!({abs_str:?})),")
            .expect("writing to a String cannot fail");
    }
    source.push_str("];\n");

    let destination = out_dir.join(UI_ASSETS_OUTPUT_FILE);
    if fs::read_to_string(&destination).ok().as_deref() == Some(source.as_str()) {
        return Ok(());
    }
    fs::write(destination, source)
}

fn collect_ui_asset_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    output: &mut Vec<(String, PathBuf)>,
) -> io::Result<()> {
    if depth > MAX_UI_ASSET_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "UI build directory exceeds max depth {MAX_UI_ASSET_DEPTH}: {}",
                dir.display()
            ),
        ));
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let metadata = fs::metadata(&path)?;
        if metadata.is_dir() {
            collect_ui_asset_files(root, &path, depth + 1, output)?;
        } else {
            let key = path
                .strip_prefix(root)
                .expect("asset file must live under ui_build_dir")
                .to_string_lossy()
                .replace('\\', "/");
            output.push((key, path));
        }
    }
    Ok(())
}

fn acquire_ui_build_lock(cargo_ui_root: &Path) -> io::Result<fs::File> {
    fs::create_dir_all(cargo_ui_root)?;
    let lock_path = cargo_ui_root.join("build.lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    let deadline = Instant::now() + UI_BUILD_LOCK_TIMEOUT;

    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(UI_BUILD_LOCK_RETRY);
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "timed out waiting for the UI build lock at {}",
                        lock_path.display()
                    ),
                ));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

fn download_camera_database() -> io::Result<()> {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must set OUT_DIR"));
    let destination = out_dir.join(CAMERA_DATABASE_ARCHIVE_FILE);
    let override_path = env::var_os(CAMERA_DATABASE_ARCHIVE_ENV);
    if override_path.is_none()
        && let Ok(cached) = fs::read(&destination)
        && validate_camera_database_archive_digest(&cached).is_ok()
    {
        return Ok(());
    }
    let bytes = match override_path {
        Some(path) => {
            let path = PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", path.display());
            fs::read(&path).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "failed to read {CAMERA_DATABASE_ARCHIVE_ENV} archive at {}: {error}",
                        path.display()
                    ),
                )
            })?
        }
        None => camera_database::download_camera_database_archive(CAMERA_DATABASE_ARCHIVE_URL)?,
    };

    validate_camera_database_archive_digest(&bytes)?;
    validate_camera_database_archive(&bytes)?;
    fs::write(destination, bytes)
}

fn validate_camera_database_archive_digest(bytes: &[u8]) -> io::Result<()> {
    let actual = encode_lower_hex(Sha256::digest(bytes));
    if actual != CAMERA_DATABASE_ARCHIVE_SHA256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "camera database archive SHA-256 {actual} does not match {CAMERA_DATABASE_ARCHIVE_SHA256}"
            ),
        ));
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

fn validate_camera_database_archive(bytes: &[u8]) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut entries = HashSet::with_capacity(archive.len());

    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let name = entry
            .name()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
            .into_owned();
        if name.starts_with('/')
            || name.contains('\\')
            || name
                .split('/')
                .any(|component| matches!(component, "." | ".."))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("camera database archive contains unsafe entry {name:?}"),
            ));
        }
        if !entries.insert(name.clone()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("camera database archive contains duplicate entry {name:?}"),
            ));
        }
    }

    for required in CAMERA_DATABASE_FILES {
        if !entries.contains(*required) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("camera database archive is missing {required}"),
            ));
        }
    }

    Ok(())
}

fn emit_rerun_if_changed(path: &Path, required: bool) -> io::Result<()> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => {
            // ponytail: Skip missing optional paths and their ui/ parent because Cargo treats
            // missing rerun-if-changed paths as dirty and bun mutates ui/.cargo-ui and
            // ui/.svelte-kit during the build script.
            return Ok(());
        }
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "declared build input {} is unavailable: {error}",
                    path.display()
                ),
            ));
        }
    };
    println!("cargo:rerun-if-changed={}", path.display());
    if !metadata.is_dir() {
        return Ok(());
    }

    for entry in fs::read_dir(path)? {
        emit_rerun_if_changed(&entry?.path(), required)?;
    }
    Ok(())
}

fn emit_build_provenance(manifest_dir: &Path) {
    println!("cargo:rerun-if-env-changed={BUILD_COMMIT_SHA_ENV}");
    println!("cargo:rerun-if-env-changed={BUILD_SEQ_ENV}");
    println!("cargo:rerun-if-env-changed={BUILD_CHANNEL_ENV}");

    let commit_sha = read_sanitized_env(BUILD_COMMIT_SHA_ENV)
        .or_else(|| resolve_git_commit_sha(manifest_dir))
        .unwrap_or_else(|| "unknown".to_owned());
    let build_seq = read_sanitized_env(BUILD_SEQ_ENV).unwrap_or_default();
    let build_channel = read_sanitized_env(BUILD_CHANNEL_ENV).unwrap_or_else(|| "dev".to_owned());

    println!("cargo:rustc-env={BUILD_COMMIT_SHA_ENV}={commit_sha}");
    println!("cargo:rustc-env={BUILD_SEQ_ENV}={build_seq}");
    println!("cargo:rustc-env={BUILD_CHANNEL_ENV}={build_channel}");
}

fn read_sanitized_env(name: &str) -> Option<String> {
    let raw = env::var(name).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn resolve_git_commit_sha(manifest_dir: &Path) -> Option<String> {
    let git_dir = resolve_git_dir(manifest_dir);
    if let Some(dir) = git_dir.as_deref() {
        watch_git_head_files(dir);
    }
    if let Ok(output) = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .current_dir(manifest_dir)
        .output()
        && output.status.success()
        && let Ok(text) = String::from_utf8(output.stdout)
    {
        let sha = text.trim();
        if !sha.is_empty() && sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Some(sha.to_ascii_lowercase());
        }
    }
    read_git_head_sha(git_dir.as_deref()?)
}

fn resolve_git_dir(manifest_dir: &Path) -> Option<PathBuf> {
    let dot_git = manifest_dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let raw_dir = content.trim().strip_prefix("gitdir:")?.trim();
        let candidate = PathBuf::from(raw_dir);
        return Some(if candidate.is_absolute() {
            candidate
        } else {
            manifest_dir.join(candidate)
        });
    }
    None
}

fn watch_git_head_files(git_dir: &Path) {
    let head_path = git_dir.join("HEAD");
    if !head_path.is_file() {
        return;
    }
    println!("cargo:rerun-if-changed={}", head_path.display());
    if let Ok(head) = fs::read_to_string(&head_path)
        && let Some(ref_rel) = head.trim().strip_prefix("ref:")
    {
        let ref_rel = ref_rel.trim();
        let ref_path = git_dir.join(ref_rel);
        if ref_path.is_file() {
            println!("cargo:rerun-if-changed={}", ref_path.display());
        } else if let Ok(common) = fs::read_to_string(git_dir.join("commondir")) {
            let common_dir = git_dir.join(common.trim());
            let common_ref = common_dir.join(ref_rel);
            if common_ref.is_file() {
                println!("cargo:rerun-if-changed={}", common_ref.display());
            }
        }
    }
}

fn read_git_head_sha(git_dir: &Path) -> Option<String> {
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head.trim();
    let full_sha = if let Some(ref_rel) = trimmed.strip_prefix("ref:") {
        let ref_rel = ref_rel.trim();
        fs::read_to_string(git_dir.join(ref_rel))
            .or_else(|_| {
                let common = fs::read_to_string(git_dir.join("commondir"))?;
                fs::read_to_string(git_dir.join(common.trim()).join(ref_rel))
            })
            .ok()?
    } else {
        trimmed.to_owned()
    };
    let sha = full_sha.trim();
    if sha.len() < 7 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(sha[..sha.len().min(12)].to_ascii_lowercase())
}
