#!/usr/bin/env python3
"""Run a fast (~60s warm) cross-stack local verification suite for KeepPeek."""

from __future__ import annotations

import argparse
import contextlib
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

# ponytail: Skip multi-second Turso churn, qualification, storage soak, and heavyweight MCP/profile
# lifecycle unit tests in fast local runs so core Rust + UI coverage stays under ~60s;
# full `scripts/check.bat` / `scripts/check.sh` still executes every test binary across workspace.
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
            stripped.startswith(("test result:", "svelte-check found"))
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
) -> StepResult:
    started_at = time.perf_counter()
    env = {**os.environ, "CARGO_TERM_COLOR": "never"}
    if temp_dir is not None:
        temp_str = str(temp_dir)
        env["TEMP"] = temp_str
        env["TMP"] = temp_str
        env["TMPDIR"] = temp_str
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


def _ensure_python_protos() -> None:
    generated_pb = (
        REPOSITORY_ROOT / "examples" / "object_detection_service" / "generated" / "webrtc_pb2.py"
    )
    if generated_pb.is_file():
        return
    if importlib.util.find_spec("grpc_tools") is None:
        return
    subprocess.run(
        [sys.executable, "generate_protos.py"],
        cwd=REPOSITORY_ROOT / "examples" / "object_detection_service",
        check=True,
    )


def _run_rust_lane(
    cargo_exe: str,
    bun_exe: str,
    changed_files: list[str],
    temp_dir: Path,
) -> list[StepResult]:
    results: list[StepResult] = []
    _ensure_python_protos()
    static_jobs: list[tuple[str, list[str]]] = [
        ("Godzilla async gate", [sys.executable, "scripts/godzilla.py"]),
        ("Rust fmt", [cargo_exe, "fmt", "--all", "--", "--check"]),
        ("Cargo machete", [cargo_exe, "machete"]),
        (
            "Python Black",
            [sys.executable, "-m", "black", "--check", "--config", "pyproject.toml", "."],
        ),
        (
            "Python Ruff lint",
            [sys.executable, "-m", "ruff", "check", "--config", "pyproject.toml", "."],
        ),
        (
            "Python Ruff format",
            [sys.executable, "-m", "ruff", "format", "--check", "--config", "pyproject.toml", "."],
        ),
        (
            "Python Mypy (--strict)",
            [sys.executable, "-m", "mypy", "--config-file", "pyproject.toml", "."],
        ),
        ("TOML fmt (taplo)", [bun_exe, "x", "@taplo/cli", "fmt", "--check"]),
    ]
    with ThreadPoolExecutor(max_workers=len(static_jobs)) as pool:
        futures = [
            pool.submit(_run_step, name, "Rust", cmd, REPOSITORY_ROOT, temp_dir)
            for name, cmd in static_jobs
        ]
        results.extend(future.result() for future in futures)

    if any(step.status == "fail" for step in results):
        return results

    clippy = _run_step(
        "Rust Clippy (--all --all-targets)",
        "Rust",
        [cargo_exe, "clippy", "--locked", "--all", "--all-targets", "--", "-D", "warnings"],
        REPOSITORY_ROOT,
        temp_dir,
    )
    results.append(clippy)
    if clippy.status == "fail":
        return results

    macos_flags = ["--features", "macos-test-aws-crypto"] if sys.platform == "darwin" else []
    skip_args: list[str] = []
    for pattern in FAST_RUST_SKIP_PATTERNS:
        skip_args.extend(["--skip", pattern])

    rust_tests = _run_step(
        "keeppeek --lib (fast subset)",
        "Rust",
        [
            cargo_exe,
            "test",
            "--locked",
            "-p",
            "keeppeek",
            "--lib",
            *macos_flags,
            "--",
            "-q",
            *skip_args,
        ],
        REPOSITORY_ROOT,
        temp_dir,
    )
    results.append(rust_tests)

    results.extend(
        _run_step(
            f"changed crate {crate_name} --lib",
            "Rust",
            [cargo_exe, "test", "--locked", "-p", crate_name, "--lib", "--", "-q"],
            REPOSITORY_ROOT,
            temp_dir,
        )
        for crate_name in _changed_workspace_crates(changed_files)
    )
    return results


def _run_ui_lane(
    bun_exe: str,
    changed_files: list[str],
    temp_dir: Path,
) -> list[StepResult]:
    results: list[StepResult] = []
    # Run sequential UI steps so svelte-kit sync inside `check` and `test:unit:bun` never race.
    for name, cmd in [
        ("UI lint (oxlint)", [bun_exe, "run", "lint"]),
        ("UI svelte-check", [bun_exe, "run", "check"]),
    ]:
        results.append(_run_step(name, "UI", cmd, UI_ROOT, temp_dir))

    prettier_paths = _changed_prettier_paths(changed_files)
    if prettier_paths:
        results.append(
            _run_step(
                f"Prettier changed ({len(prettier_paths)} file(s))",
                "UI",
                [bun_exe, "x", "prettier", "--check", "--ignore-unknown", *prettier_paths],
                UI_ROOT,
                temp_dir,
            )
        )
    else:
        results.append(_skip_step("Prettier changed", "UI", "no changed UI/markdown files"))

    for name, cmd in [
        ("UI unit tests (Bun)", [bun_exe, "run", "test:unit:bun"]),
        ("UI unit tests (Vitest compat)", [bun_exe, "run", "test:unit:vitest-compat"]),
    ]:
        results.append(_run_step(name, "UI", cmd, UI_ROOT, temp_dir))

    browser_specs = _changed_browser_specs(changed_files)
    if browser_specs:
        results.append(
            _run_step(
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
        )
    else:
        results.append(_skip_step("UI browser Vitest", "UI", "no changed *.svelte/browser.spec.ts"))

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
        for pkg in ("black", "ruff", "mypy"):
            if importlib.util.find_spec(pkg) is None:
                raise RuntimeError(
                    f"{pkg} is required: python -m pip install -r "
                    "examples/object_detection_service/requirements.txt"
                )
    git_exe = shutil.which("git")

    changed_files = _changed_repo_files(git_exe)
    started_at = time.perf_counter()
    all_results: list[StepResult] = []
    # ponytail: Scope child TEMP/TMP per run so repeated runs never leave gigabytes of temp files.
    run_temp_dir = Path(tempfile.mkdtemp(prefix="keeppeek-check-fast-"))

    try:
        if args.rust_only:
            all_results.extend(_run_rust_lane(cargo_exe, bun_exe, changed_files, run_temp_dir))
        elif args.ui_only:
            all_results.extend(_run_ui_lane(bun_exe, changed_files, run_temp_dir))
        else:
            with ThreadPoolExecutor(max_workers=2) as lanes:
                rust_future = lanes.submit(
                    _run_rust_lane, cargo_exe, bun_exe, changed_files, run_temp_dir
                )
                ui_future = lanes.submit(_run_ui_lane, bun_exe, changed_files, run_temp_dir)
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
