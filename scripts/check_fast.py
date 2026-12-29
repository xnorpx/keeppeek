#!/usr/bin/env python3
"""Run a fast (~60s warm) cross-stack local verification suite for KeepPeek."""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

REPOSITORY_ROOT = Path(__file__).resolve().parent.parent
UI_ROOT = REPOSITORY_ROOT / "ui"
PREBUILT_UI_DIR_ENV = "KEEPPEEK_PREBUILT_UI_DIR"
UI_BUILD_DIR_ENV = "KEEPPEEK_UI_BUILD_DIR"
UI_BUILD_STAMP_FILE = "ui-inputs.sha256"
MAX_UI_TREE_DEPTH = 32
UI_REQUIRED_INPUTS: tuple[str, ...] = (
    "schemas",
    "ui/src",
    "ui/.bun-version",
    "ui/bunfig.toml",
    "ui/components.json",
    "ui/package.json",
    "ui/tsconfig.json",
    "ui/vite.config.ts",
)
UI_OPTIONAL_INPUTS: tuple[str, ...] = ("ui/static",)
UI_PARALLEL_MAX_WORKERS = 4

# ponytail: Skip multi-second Turso churn, qualification, storage soak, and heavyweight
# MCP/profile lifecycle unit tests in fast local runs so core Rust + UI coverage stays
# under ~60s. Full `scripts/check.bat` and `scripts/check.sh` run every workspace test.
FAST_RUST_SKIP_PATTERNS: tuple[str, ...] = (
    "state_store_durable::qualification",
    "state_store_durable::tests::continuous_churn",
    "state_store_durable::tests::churn_holds",
    "state_store_durable::tests::restored_database_rejects_invalid_entries_and_bounds",
    "state_store_durable::tests::durable_namespace_bound_rejects_before_allocation",
    "storage::catalog::maintenance::",
    "storage::catalog::locations::",
    "storage::catalog::archive::",
    "storage::catalog::coverage_tests::",
    "storage::catalog::authority::tests::",
    "storage::catalog::workflow::tests::",
    "storage::catalog::retention::runtime::tests::",
    "storage::catalog::tests::",
    "storage::volumes::",
    "storage::archive::",
    "storage::engine::",
    "storage::events::",
    "server::export_storage_tests::",
    "server::export_media_proof_tests::",
    "server::export_storage::",
    "server::export_provenance_tests::",
    "server::export_owner_tests::",
    "server::sharing::",
    "server::storage_volumes::",
    "server::state_store::profiles::lifecycle_tests::",
    "server::profile_camera_identity_tests::",
    "server::authentication::verification::oidc_browser::tests::",
    "server::guest_review::media::tests::",
    "server::stored_encoding::tests::",
    "server::recorded_audio_media::",
    "server::recording_maintenance::",
    "server::mcp::tests::mcp_ac8_",
    "server::mcp::tests::mcp_432_",
    "server::mcp::tests::stdio_bridge_e2e_",
    "server::mcp_snapshot::",
    "server::mcp_device_settings::",
    "server::tests::runtime_camera_starts_and_restarts_without_process_restart",
    "backup::restore::tests::",
    "keeppeek::tests::an_unresponsive_camera_worker",
    "keeppeek::tests::profile_workers::",
    "keeppeek::tests::native::final_native_shutdown",
    "keeppeek::tests::acknowledged_camera_privacy_pause",
    "shares::tests::global_active_grants_are_bounded",
    "shares::tests::retained_audit_saturation",
)

PRETTIER_EXTENSIONS: frozenset[str] = frozenset(
    {".ts", ".js", ".mjs", ".cjs", ".svelte", ".css", ".html", ".json", ".md"}
)
PRETTIER_EXCLUDED_PREFIXES: tuple[str, ...] = (
    "target/",
    "node_modules/",
    "ui/node_modules/",
    "ui/build/",
    "ui/.svelte-kit/",
    "data/sample-videos/",
    ".agents/skills/ponytail/",
)

_PRINT_LOCK = threading.Lock()
_PROC_LOCK = threading.Lock()
_ACTIVE_PROCS: set[subprocess.Popen[str]] = set()


@dataclass(frozen=True)
class StepResult:
    name: str
    lane: str
    elapsed_seconds: float
    status: str  # "ok" | "fail" | "skip"
    output: str = ""
    highlight: str = ""


def _resolve_tool(name: str, install_hint: str) -> str:
    resolved = shutil.which(name)
    if resolved is None:
        raise RuntimeError(f"{name} is required: {install_hint}")
    return resolved


def _extract_highlight(output: str) -> str:
    highlights: list[str] = []
    for line in output.splitlines():
        stripped = re.sub(r"\x1b\[[0-9;]*m", "", line).strip()
        if (
            stripped.startswith(("test result:", "svelte-check found", "Summary ["))
            or (stripped.startswith("Ran ") and "tests across" in stripped)
            or (stripped.startswith("Tests ") and "passed" in stripped)
            or (stripped.startswith("Finished in ") and "oxlint" not in stripped)
        ):
            highlights.append(stripped)
    return " | ".join(highlights[-2:]) if highlights else ""


def _run_step(
    name: str,
    lane: str,
    command: list[str],
    cwd: Path,
    temp_dir: Path | None = None,
    extra_env: dict[str, str] | None = None,
) -> StepResult:
    started_at = time.perf_counter()
    env = {**os.environ, "CARGO_TERM_COLOR": "never"}
    if temp_dir is not None:
        temp_str = str(temp_dir)
        env["TEMP"] = temp_str
        env["TMP"] = temp_str
        env["TMPDIR"] = temp_str
    if extra_env is not None:
        env.update(extra_env)
    process = subprocess.Popen(
        command,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    with _PROC_LOCK:
        _ACTIVE_PROCS.add(process)
    try:
        output, _ = process.communicate()
        exit_code = process.returncode
    finally:
        with _PROC_LOCK:
            _ACTIVE_PROCS.discard(process)
    elapsed = time.perf_counter() - started_at
    status = "ok" if exit_code == 0 else "fail"
    highlight = _extract_highlight(output) if status == "ok" else ""
    with _PRINT_LOCK:
        tag = "OK  " if status == "ok" else "FAIL"
        suffix = f" ({highlight})" if highlight else ""
        print(f"[{tag} {elapsed:5.2f}s] {lane}: {name}{suffix}", flush=True)
    return StepResult(
        name=name,
        lane=lane,
        elapsed_seconds=elapsed,
        status=status,
        output=output,
        highlight=highlight,
    )


def _skip_step(name: str, lane: str, reason: str) -> StepResult:
    with _PRINT_LOCK:
        print(f"[SKIP  0.00s] {lane}: {name} ({reason})", flush=True)
    return StepResult(name=name, lane=lane, elapsed_seconds=0.0, status="skip", highlight=reason)


def _terminate_active_processes() -> None:
    with _PROC_LOCK:
        procs = list(_ACTIVE_PROCS)
    for proc in procs:
        with contextlib.suppress(OSError):
            proc.terminate()
    for proc in procs:
        try:
            proc.wait(timeout=3)
        except (OSError, subprocess.TimeoutExpired):
            with contextlib.suppress(OSError):
                proc.kill()


def _changed_repo_files(git_exe: str | None) -> list[str]:
    if git_exe is None:
        return []
    completed = subprocess.run(
        [git_exe, "status", "--porcelain", "--untracked-files=all"],
        cwd=REPOSITORY_ROOT,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if completed.returncode != 0:
        return []
    paths: list[str] = []
    for raw_line in completed.stdout.splitlines():
        if len(raw_line) < 4:
            continue
        status_xy = raw_line[:2]
        if "D" in status_xy:
            continue
        raw_path = raw_line[3:].strip()
        if " -> " in raw_path:
            raw_path = raw_path.split(" -> ", 1)[1].strip()
        if raw_path.startswith('"') and raw_path.endswith('"'):
            raw_path = raw_path[1:-1]
        posix_path = raw_path.replace("\\", "/")
        if (REPOSITORY_ROOT / posix_path).is_file():
            paths.append(posix_path)
    return sorted(set(paths))


def _changed_workspace_crates(changed_files: list[str]) -> list[str]:
    crate_names: set[str] = set()
    for rel_path in changed_files:
        if not rel_path.startswith(("crates/", "examples/")):
            continue
        if not rel_path.endswith((".rs", "Cargo.toml")):
            continue
        current = (REPOSITORY_ROOT / rel_path).parent
        while current != REPOSITORY_ROOT and current.is_relative_to(REPOSITORY_ROOT):
            manifest = current / "Cargo.toml"
            if manifest.is_file():
                try:
                    parsed = tomllib.loads(manifest.read_text(encoding="utf-8"))
                    pkg_name = parsed.get("package", {}).get("name")
                    if isinstance(pkg_name, str) and pkg_name != "keeppeek":
                        crate_names.add(pkg_name)
                except (OSError, tomllib.TOMLDecodeError):
                    pass
                break
            current = current.parent
    return sorted(crate_names)


def _changed_prettier_paths(changed_files: list[str]) -> list[str]:
    selected: list[str] = []
    for rel_path in changed_files:
        if rel_path.startswith(PRETTIER_EXCLUDED_PREFIXES):
            continue
        full_path = REPOSITORY_ROOT / rel_path
        if full_path.suffix.lower() not in PRETTIER_EXTENSIONS:
            continue
        selected.append(os.path.relpath(full_path, UI_ROOT).replace("\\", "/"))
    return sorted(set(selected))


def _changed_browser_specs(changed_files: list[str]) -> list[str]:
    specs: list[str] = []
    for rel_path in changed_files:
        if not rel_path.startswith("ui/"):
            continue
        if rel_path.endswith((".svelte.spec.ts", ".browser.spec.ts")):
            specs.append(rel_path.removeprefix("ui/"))
    return sorted(set(specs))


def _collect_ui_input_files(
    path: Path,
    required: bool,
    depth: int,
    output: list[tuple[str, Path]],
) -> None:
    if depth > MAX_UI_TREE_DEPTH:
        raise RuntimeError(f"UI input directory exceeds max depth {MAX_UI_TREE_DEPTH}: {path}")
    if not path.exists():
        if not required:
            return
        raise RuntimeError(f"Required UI build input is missing: {path}")
    if path.is_file():
        rel_key = path.relative_to(REPOSITORY_ROOT).as_posix()
        output.append((rel_key, path))
        return
    for entry in path.iterdir():
        _collect_ui_input_files(entry, required, depth + 1, output)


def _compute_ui_inputs_fingerprint() -> str:
    # Match `build_support/ui_build.rs::compute_ui_inputs_fingerprint` for UI stamp reuse.
    files: list[tuple[str, Path]] = []
    for rel_input in UI_REQUIRED_INPUTS:
        _collect_ui_input_files(REPOSITORY_ROOT / rel_input, True, 0, files)
    for rel_input in UI_OPTIONAL_INPUTS:
        _collect_ui_input_files(REPOSITORY_ROOT / rel_input, False, 0, files)
    files.sort(key=lambda item: item[0])

    hasher = hashlib.sha256()
    for rel_key, abs_path in files:
        key_bytes = rel_key.encode("utf-8")
        content = abs_path.read_bytes()
        hasher.update(len(key_bytes).to_bytes(8, "big"))
        hasher.update(key_bytes)
        hasher.update(len(content).to_bytes(8, "big"))
        hasher.update(content)
    return hasher.hexdigest()


def _find_cached_ui_build(fingerprint: str) -> Path | None:
    cargo_ui_root = UI_ROOT / ".cargo-ui"
    if not cargo_ui_root.is_dir():
        return None
    shared_dir = cargo_ui_root / "shared"
    candidates = [
        shared_dir,
        *sorted(
            entry for entry in cargo_ui_root.iterdir() if entry.is_dir() and entry != shared_dir
        ),
    ]
    for candidate in candidates:
        stamp_path = candidate / UI_BUILD_STAMP_FILE
        build_dir = candidate / "build"
        if not (build_dir / "index.html").is_file() or not stamp_path.is_file():
            continue
        try:
            if stamp_path.read_text(encoding="utf-8").strip() == fingerprint:
                return build_dir
        except OSError:
            continue
    return None


def _build_shared_ui(
    bun_exe: str,
    lane: str,
    fingerprint: str,
    temp_dir: Path,
) -> tuple[StepResult, Path | None]:
    shared_root = UI_ROOT / ".cargo-ui" / "shared"
    shared_build_dir = shared_root / "build"
    shared_root.mkdir(parents=True, exist_ok=True)
    step = _run_step(
        "UI build (shared prebuilt)",
        lane,
        [bun_exe, "run", "build"],
        UI_ROOT,
        temp_dir,
        {UI_BUILD_DIR_ENV: str(shared_build_dir)},
    )
    if step.status != "ok" or not (shared_build_dir / "index.html").is_file():
        return step, None
    (shared_root / UI_BUILD_STAMP_FILE).write_text(fingerprint, encoding="utf-8")
    return step, shared_build_dir


class _SharedUiCoordinator:
    def __init__(self, prebuilt_dir: Path | None, fingerprint: str, needs_build: bool) -> None:
        self.fingerprint = fingerprint
        self.needs_build = needs_build
        self._prebuilt_dir = prebuilt_dir
        self._ready = threading.Event()
        if not needs_build:
            self._ready.set()

    def publish(self, prebuilt_dir: Path | None) -> None:
        self._prebuilt_dir = prebuilt_dir
        self._ready.set()

    def wait_prebuilt_dir(self) -> Path | None:
        self._ready.wait()
        return self._prebuilt_dir


def _resolve_shared_ui_coordinator(
    needs_rust: bool,
    needs_ui: bool,
) -> _SharedUiCoordinator:
    if not needs_rust:
        return _SharedUiCoordinator(None, "", False)
    configured = os.environ.get(PREBUILT_UI_DIR_ENV, "").strip()
    if configured:
        return _SharedUiCoordinator(Path(configured), "", False)
    fingerprint = _compute_ui_inputs_fingerprint()
    cached = _find_cached_ui_build(fingerprint)
    if cached is not None:
        return _SharedUiCoordinator(cached, fingerprint, False)
    return _SharedUiCoordinator(None, fingerprint, needs_ui)


def _static_rust_jobs(cargo_exe: str, bun_exe: str) -> list[tuple[str, list[str]]]:
    return [
        ("Godzilla async gate", [sys.executable, "scripts/godzilla.py"]),
        ("Rust fmt", [cargo_exe, "fmt", "--all", "--", "--check"]),
        ("Cargo machete", [cargo_exe, "machete"]),
        (
            "Python Black",
            [
                sys.executable,
                "-m",
                "black",
                "--check",
                "--config",
                "examples/object_detection_service/pyproject.toml",
                ".",
            ],
        ),
        ("TOML fmt (taplo)", [bun_exe, "x", "@taplo/cli", "fmt", "--check"]),
    ]


def _nextest_fast_filterset() -> str:
    assert FAST_RUST_SKIP_PATTERNS, "FAST_RUST_SKIP_PATTERNS must not be empty"
    escaped = "|".join(
        re.escape(pattern).replace("/", r"\/") for pattern in FAST_RUST_SKIP_PATTERNS
    )
    return f"not (package(=keeppeek) & test(/{escaped}/))"


def _use_nextest_for_fast_subset() -> bool:
    if shutil.which("cargo-nextest") is None:
        return False
    override = os.environ.get("KEEPPEEK_FAST_NEXTEST", "").strip().lower()
    if override in {"1", "true", "yes"}:
        return True
    if override in {"0", "false", "no"}:
        return False
    # ponytail: Keep in-process `cargo test` by default on Windows (121.8s vs 176.2s for
    # 2,138 Win32 process spawns). Use nextest on Unix where fork/exec overhead is minimal.
    return sys.platform != "win32"


def _run_fast_rust_tests(
    cargo_exe: str,
    changed_files: list[str],
    temp_dir: Path,
    cargo_env: dict[str, str],
) -> list[StepResult]:
    macos_flags = ["--features", "macos-test-aws-crypto"] if sys.platform == "darwin" else []
    changed_crates = _changed_workspace_crates(changed_files)
    # ponytail: Combine keeppeek and changed workspace crates in one Cargo call so feature
    # unification runs once instead of invalidating `target/debug/deps` per crate.
    pkg_args = ["-p", "keeppeek"]
    for crate_name in changed_crates:
        pkg_args.extend(["-p", crate_name])
    target_desc = "keeppeek" if not changed_crates else f"keeppeek + {', '.join(changed_crates)}"

    if _use_nextest_for_fast_subset():
        return [
            _run_step(
                f"{target_desc} --lib (fast subset, nextest)",
                "Rust",
                [
                    cargo_exe,
                    "nextest",
                    "run",
                    "--locked",
                    *pkg_args,
                    "--lib",
                    *macos_flags,
                    "--cargo-quiet",
                    "--status-level",
                    "fail",
                    "--final-status-level",
                    "flaky",
                    "-E",
                    _nextest_fast_filterset(),
                ],
                REPOSITORY_ROOT,
                temp_dir,
                cargo_env,
            )
        ]

    skip_args: list[str] = []
    for pattern in FAST_RUST_SKIP_PATTERNS:
        skip_args.extend(["--skip", pattern])
    return [
        _run_step(
            f"{target_desc} --lib (fast subset)",
            "Rust",
            [
                cargo_exe,
                "test",
                "--locked",
                *pkg_args,
                "--lib",
                *macos_flags,
                "--",
                "-q",
                *skip_args,
            ],
            REPOSITORY_ROOT,
            temp_dir,
            cargo_env,
        )
    ]


def _run_rust_lane(
    cargo_exe: str,
    bun_exe: str,
    changed_files: list[str],
    temp_dir: Path,
    shared_ui: _SharedUiCoordinator,
) -> list[StepResult]:
    results: list[StepResult] = []
    static_jobs = _static_rust_jobs(cargo_exe, bun_exe)
    needs_local_ui_build = (
        not shared_ui.needs_build
        and shared_ui.wait_prebuilt_dir() is None
        and bool(shared_ui.fingerprint)
    )
    # Overlap read-only static linters (which never touch `target/`) with Clippy.
    with ThreadPoolExecutor(max_workers=len(static_jobs) + 1) as pool:
        static_futures = [
            pool.submit(_run_step, name, "Rust", cmd, REPOSITORY_ROOT, temp_dir)
            for name, cmd in static_jobs
        ]
        if needs_local_ui_build:
            ui_step, built_dir = _build_shared_ui(bun_exe, "Rust", shared_ui.fingerprint, temp_dir)
            results.append(ui_step)
            shared_ui.publish(built_dir)

        prebuilt_dir = shared_ui.wait_prebuilt_dir()
        clippy_future = None
        cargo_env: dict[str, str] = {}
        if prebuilt_dir is not None:
            # ponytail: Share one verified UI build across clippy and Rust tests through
            # KEEPPEEK_PREBUILT_UI_DIR so Cargo skips duplicate `bun run build` runs.
            cargo_env = {PREBUILT_UI_DIR_ENV: str(prebuilt_dir)}
            if sys.platform == "darwin" and "CARGO_PROFILE_DEV_OPT_LEVEL" not in os.environ:
                cargo_env["CARGO_PROFILE_DEV_OPT_LEVEL"] = "1"
            clippy_future = pool.submit(
                _run_step,
                "Rust Clippy (--all --all-targets)",
                "Rust",
                [
                    cargo_exe,
                    "clippy",
                    "--locked",
                    "--all",
                    "--all-targets",
                    "--features",
                    "keeppeek/auth-e2e-fixture",
                    "--",
                    "-D",
                    "warnings",
                ],
                REPOSITORY_ROOT,
                temp_dir,
                cargo_env,
            )

        results.extend(future.result() for future in static_futures)
        if clippy_future is not None:
            results.append(clippy_future.result())

    if prebuilt_dir is None or any(step.status == "fail" for step in results):
        return results

    results.extend(_run_fast_rust_tests(cargo_exe, changed_files, temp_dir, cargo_env))
    return results


def _prepare_ui_lane(
    bun_exe: str,
    temp_dir: Path,
    shared_ui: _SharedUiCoordinator,
) -> StepResult:
    built_dir: Path | None = None
    try:
        if shared_ui.needs_build:
            step, built_dir = _build_shared_ui(bun_exe, "UI", shared_ui.fingerprint, temp_dir)
            return step
        return _run_step(
            "UI sync (svelte-kit)",
            "UI",
            [bun_exe, "x", "svelte-kit", "sync"],
            UI_ROOT,
            temp_dir,
        )
    finally:
        if shared_ui.needs_build:
            shared_ui.publish(built_dir)


def _run_browser_vitest_if_changed(
    bun_exe: str,
    changed_files: list[str],
    temp_dir: Path,
) -> StepResult:
    browser_specs = _changed_browser_specs(changed_files)
    if not browser_specs:
        return _skip_step("UI browser Vitest", "UI", "no changed *.svelte/browser.spec.ts")
    return _run_step(
        f"UI browser Vitest changed ({len(browser_specs)} file(s))",
        "UI",
        [
            bun_exe,
            "x",
            "vitest",
            "run",
            "--project",
            "client",
            "--project",
            "visual",
            *browser_specs,
        ],
        UI_ROOT,
        temp_dir,
    )


def _run_ui_lane(
    bun_exe: str,
    changed_files: list[str],
    temp_dir: Path,
    shared_ui: _SharedUiCoordinator,
) -> list[StepResult]:
    prep_step = _prepare_ui_lane(bun_exe, temp_dir, shared_ui)
    results: list[StepResult] = [prep_step]
    if prep_step.status == "fail":
        return results

    # Sync `.svelte-kit` once first so lint, typecheck, and unit tests run in parallel safely.
    prettier_paths = _changed_prettier_paths(changed_files)
    parallel_jobs: list[tuple[str, list[str]]] = [
        ("UI lint (oxlint)", [bun_exe, "run", "lint"]),
        (
            "UI svelte-check",
            [
                bun_exe,
                "x",
                "svelte-check",
                "--tsconfig",
                "./tsconfig.json",
                "--fail-on-warnings",
                "--tsgo",
            ],
        ),
    ]
    if prettier_paths:
        parallel_jobs.append(
            (
                f"Prettier changed ({len(prettier_paths)} file(s))",
                [bun_exe, "x", "prettier", "--check", "--ignore-unknown", *prettier_paths],
            )
        )
    parallel_jobs.extend(
        [
            ("UI unit tests (Bun)", [bun_exe, "scripts/run-bun-tests.ts"]),
            ("UI unit tests (Vitest compat)", [bun_exe, "run", "test:unit:vitest-compat"]),
        ]
    )

    with ThreadPoolExecutor(max_workers=UI_PARALLEL_MAX_WORKERS) as pool:
        futures = [
            pool.submit(_run_step, name, "UI", cmd, UI_ROOT, temp_dir)
            for name, cmd in parallel_jobs
        ]
        results.extend(future.result() for future in futures)

    if not prettier_paths:
        results.append(_skip_step("Prettier changed", "UI", "no changed UI/markdown files"))
    results.append(_run_browser_vitest_if_changed(bun_exe, changed_files, temp_dir))
    return results


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run KeepPeek's ~1-minute local fast check.")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--rust-only", action="store_true", help="Run only repo & Rust fast checks.")
    group.add_argument("--ui-only", action="store_true", help="Run only UI fast checks.")
    args = parser.parse_args(argv)

    bun_exe = _resolve_tool("bun", "https://bun.sh/")
    cargo_exe = ""
    if not args.ui_only:
        cargo_exe = _resolve_tool("cargo", "https://rustup.rs/")
        _resolve_tool("cargo-machete", "cargo install cargo-machete")
        if importlib.util.find_spec("black") is None:
            raise RuntimeError(
                "Black is required: python -m pip install -r "
                "examples/object_detection_service/requirements.txt"
            )
    git_exe = shutil.which("git")

    changed_files = _changed_repo_files(git_exe)
    shared_ui = _resolve_shared_ui_coordinator(not args.ui_only, not args.rust_only)
    started_at = time.perf_counter()
    all_results: list[StepResult] = []
    # ponytail: Scope child TEMP/TMP per run so repeated runs do not accumulate temp files.
    run_temp_dir = Path(tempfile.mkdtemp(prefix="keeppeek-check-fast-"))

    try:
        if args.rust_only:
            all_results.extend(
                _run_rust_lane(cargo_exe, bun_exe, changed_files, run_temp_dir, shared_ui)
            )
        elif args.ui_only:
            all_results.extend(_run_ui_lane(bun_exe, changed_files, run_temp_dir, shared_ui))
        else:
            with ThreadPoolExecutor(max_workers=2) as lanes:
                rust_future = lanes.submit(
                    _run_rust_lane, cargo_exe, bun_exe, changed_files, run_temp_dir, shared_ui
                )
                ui_future = lanes.submit(
                    _run_ui_lane, bun_exe, changed_files, run_temp_dir, shared_ui
                )
                all_results.extend(rust_future.result())
                all_results.extend(ui_future.result())
    except KeyboardInterrupt:
        _terminate_active_processes()
        print("\nFast check interrupted.", file=sys.stderr)
        return 130
    finally:
        shutil.rmtree(run_temp_dir, ignore_errors=True)

    wall_seconds = time.perf_counter() - started_at
    failures = [step for step in all_results if step.status == "fail"]

    for failed in failures:
        print(f"\n{'=' * 72}\nFAILED [{failed.lane}] {failed.name}\n{'=' * 72}", file=sys.stderr)
        print(failed.output.rstrip(), file=sys.stderr)

    print(f"\n{'=' * 72}")
    print(f"Fast check summary ({wall_seconds:.2f}s wall clock):")
    for step in all_results:
        badge = step.status.upper().ljust(4)
        extra = f" — {step.highlight}" if step.highlight else ""
        print(f"  [{badge}] {step.elapsed_seconds:6.2f}s  {step.lane:4s}  {step.name}{extra}")
    print(f"{'=' * 72}")

    if failures:
        print(f"Fast check FAILED ({len(failures)} step(s)).", file=sys.stderr)
        return 1
    print(f"Fast check PASSED in {wall_seconds:.2f}s.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
