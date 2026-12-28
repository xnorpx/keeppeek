#!/usr/bin/env python3
"""Measure KeepPeek dependency graph metrics, Cargo build timings, and UI build times."""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from collections import defaultdict
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

REPOSITORY_ROOT = Path(__file__).resolve().parent.parent
UI_ROOT = REPOSITORY_ROOT / "ui"
RESULTS_DIR = REPOSITORY_ROOT / "build-perf" / "results"
UNIT_DATA_RE = re.compile(r"const UNIT_DATA = (\[.*?\]);", re.DOTALL)


def _run_timed(
    cmd: list[str],
    *,
    cwd: Path = REPOSITORY_ROOT,
    env: dict[str, str] | None = None,
    capture: bool = False,
) -> tuple[float, int, str]:
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    start = time.perf_counter()
    if capture:
        proc = subprocess.run(
            cmd,
            cwd=cwd,
            env=merged_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        elapsed = time.perf_counter() - start
        return elapsed, proc.returncode, proc.stdout
    proc = subprocess.run(
        cmd,
        cwd=cwd,
        env=merged_env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    elapsed = time.perf_counter() - start
    return elapsed, proc.returncode, proc.stderr


def _parse_timing_html(target_dir: Path) -> dict[str, Any]:
    timings_dir = target_dir / "cargo-timings"
    if not timings_dir.is_dir():
        return {"error": "cargo-timings directory missing"}
    html_files = sorted(
        timings_dir.glob("cargo-timing-*.html"),
        key=lambda p: p.stat().st_mtime,
        reverse=True,
    )
    if not html_files:
        return {"error": "no cargo-timing HTML found"}
    html_path = html_files[0]
    text = html_path.read_text(encoding="utf-8", errors="replace")
    match = UNIT_DATA_RE.search(text)
    if not match:
        return {"error": f"UNIT_DATA not found in {html_path.name}"}
    units: list[dict[str, Any]] = json.loads(match.group(1))
    total_cpu_s = sum(float(u.get("duration", 0.0)) for u in units)
    wall_s = max(
        (float(u.get("start", 0.0)) + float(u.get("duration", 0.0)) for u in units),
        default=0.0,
    )
    sorted_units = sorted(units, key=lambda u: float(u.get("duration", 0.0)), reverse=True)
    top_units = [
        {
            "name": u.get("name"),
            "version": u.get("version"),
            "target": u.get("target"),
            "mode": u.get("mode"),
            "duration_s": round(float(u.get("duration", 0.0)), 3),
            "start_s": round(float(u.get("start", 0.0)), 3),
            "rmeta_time_s": (
                round(float(u["rmeta_time"]), 3) if u.get("rmeta_time") is not None else None
            ),
        }
        for u in sorted_units[:25]
    ]
    keeppeek_units = [
        {
            "name": u.get("name"),
            "target": u.get("target"),
            "mode": u.get("mode"),
            "duration_s": round(float(u.get("duration", 0.0)), 3),
            "start_s": round(float(u.get("start", 0.0)), 3),
            "rmeta_time_s": (
                round(float(u["rmeta_time"]), 3) if u.get("rmeta_time") is not None else None
            ),
        }
        for u in units
        if u.get("name") == "keeppeek"
    ]
    return {
        "unit_count": len(units),
        "wall_s": round(wall_s, 3),
        "total_cpu_s": round(total_cpu_s, 3),
        "parallelism_avg": round(total_cpu_s / wall_s, 2) if wall_s > 0 else 0.0,
        "keeppeek_units": keeppeek_units,
        "top_25_units": top_units,
    }


def _metadata_stats(platform: str | None) -> dict[str, Any]:
    cmd = ["cargo", "metadata", "--locked", "--format-version", "1"]
    if platform is not None:
        cmd.extend(["--filter-platform", platform])
    proc = subprocess.run(
        cmd,
        cwd=REPOSITORY_ROOT,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=True,
    )
    meta = json.loads(proc.stdout)
    pkgs = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    ws = set(meta["workspace_members"])

    by_name: dict[str, set[str]] = defaultdict(set)
    proc_macros = 0
    build_scripts = 0
    sys_crates = 0
    for pkg in pkgs.values():
        by_name[pkg["name"]].add(pkg["version"])
        for target in pkg["targets"]:
            kinds = target["kind"]
            if "proc-macro" in kinds:
                proc_macros += 1
            if "custom-build" in kinds:
                build_scripts += 1
        if pkg["name"].endswith(("-sys", "_sys")):
            sys_crates += 1

    duplicates = {
        name: sorted(versions) for name, versions in sorted(by_name.items()) if len(versions) > 1
    }

    kp_ids = [pid for pid in ws if pkgs[pid]["name"] == "keeppeek"]
    kp_normal = 0
    kp_dev = 0
    if kp_ids:
        kp_id = kp_ids[0]

        def reachable(include_dev: bool) -> int:
            seen: set[str] = set()
            stack = [kp_id]
            while stack:
                cur = stack.pop()
                if cur in seen:
                    continue
                seen.add(cur)
                for dep in nodes[cur]["deps"]:
                    kinds = [k.get("kind") for k in dep.get("dep_kinds", [])]
                    is_dev_only = bool(kinds) and all(k == "dev" for k in kinds)
                    if is_dev_only and (not include_dev or cur != kp_id):
                        continue
                    stack.append(dep["pkg"])
            return len(seen)

        kp_normal = reachable(False)
        kp_dev = reachable(True)

    return {
        "total_packages": len(pkgs),
        "workspace_members": len(ws),
        "keeppeek_normal_build_crates": kp_normal,
        "keeppeek_with_dev_crates": kp_dev,
        "duplicate_crate_count": len(duplicates),
        "duplicate_crates": duplicates,
        "proc_macro_count": proc_macros,
        "build_script_count": build_scripts,
        "sys_crate_count": sys_crates,
    }


def measure_m1_deps() -> dict[str, Any]:
    return {
        "all_platforms": _metadata_stats(None),
        "windows_x86_64": _metadata_stats("x86_64-pc-windows-msvc"),
        "linux_x86_64": _metadata_stats("x86_64-unknown-linux-gnu"),
    }


def _prebuilt_ui_env() -> dict[str, str]:
    ui_build = UI_ROOT / "build"
    if not (ui_build / "index.html").is_file():
        raise RuntimeError(f"Missing prebuilt UI at {ui_build}; run `bun run build` in ui/ first.")
    return {"KEEPPEEK_PREBUILT_UI_DIR": str(ui_build)}


def _cargo_cold_build(
    cargo_args: list[str],
    *,
    toolchain: str | None = None,
    keep_target: bool = False,
    label: str = "build",
) -> dict[str, Any]:
    prefix = ["cargo"]
    if toolchain:
        prefix.append(f"+{toolchain}")
    target_dir = Path(tempfile.mkdtemp(prefix=f"kp-bench-{label}-"))
    try:
        cmd = [
            *prefix,
            *cargo_args,
            "--locked",
            "--target-dir",
            str(target_dir),
            "--timings",
        ]
        elapsed, rc, err = _run_timed(cmd, env=_prebuilt_ui_env())
        result: dict[str, Any] = {
            "command": " ".join(cmd),
            "wall_s": round(elapsed, 3),
            "exit_code": rc,
        }
        if rc != 0:
            result["stderr_tail"] = err[-2000:]
        result["timings"] = _parse_timing_html(target_dir)
        return result
    finally:
        if not keep_target:
            shutil.rmtree(target_dir, ignore_errors=True)


def measure_m2_cold_dev(toolchain: str | None = None) -> dict[str, Any]:
    return _cargo_cold_build(["build", "--bin", "keeppeek"], toolchain=toolchain, label="m2-dev")


def measure_m3_cold_workspace() -> dict[str, Any]:
    return _cargo_cold_build(["build", "--all"], label="m3-ws")


def measure_m4_cold_release() -> dict[str, Any]:
    target_dir = Path(tempfile.mkdtemp(prefix="kp-bench-m4-rel-"))
    try:
        cmd1 = [
            "cargo",
            "build",
            "--release",
            "--locked",
            "-p",
            "keeppeek",
            "--bin",
            "keeppeek",
            "--bin",
            "keeppeek-service",
            "--target-dir",
            str(target_dir),
            "--timings",
        ]
        e1, rc1, err1 = _run_timed(cmd1, env=_prebuilt_ui_env())
        t1 = _parse_timing_html(target_dir)

        cmd2 = [
            "cargo",
            "build",
            "--release",
            "--locked",
            "-p",
            "keeppeek-supervisor",
            "--bin",
            "keeppeek-supervisor",
            "--target-dir",
            str(target_dir),
            "--timings",
        ]
        e2, rc2, err2 = _run_timed(cmd2, env=_prebuilt_ui_env())

        sizes: dict[str, int] = {}
        rel_dir = target_dir / "release"
        for exe in (
            "keeppeek.exe",
            "keeppeek-service.exe",
            "keeppeek-supervisor.exe",
        ):
            p = rel_dir / exe
            if p.is_file():
                sizes[exe] = p.stat().st_size

        out: dict[str, Any] = {
            "keeppeek_and_service_wall_s": round(e1, 3),
            "keeppeek_and_service_rc": rc1,
            "supervisor_wall_s": round(e2, 3),
            "supervisor_rc": rc2,
            "total_wall_s": round(e1 + e2, 3),
            "binary_sizes_bytes": sizes,
            "timings_keeppeek": t1,
        }
        if rc1 != 0:
            out["stderr1_tail"] = err1[-2000:]
        if rc2 != 0:
            out["stderr2_tail"] = err2[-2000:]
        return out
    finally:
        shutil.rmtree(target_dir, ignore_errors=True)


def _touch_marker(path: Path, marker: str) -> bytes:
    original = path.read_bytes()
    updated = original + f"\n// {marker}\n".encode()
    path.write_bytes(updated)
    return original


def _restore_file(path: Path, original: bytes) -> None:
    path.write_bytes(original)


def measure_m5_incremental(toolchain: str | None = None) -> dict[str, Any]:
    prefix = ["cargo"]
    if toolchain:
        prefix.append(f"+{toolchain}")
    env = _prebuilt_ui_env()
    out: dict[str, Any] = {}

    e_warm_bin, rc, err = _run_timed([*prefix, "build", "--locked", "--bin", "keeppeek"], env=env)
    out["warmup_bin_s"] = round(e_warm_bin, 3)
    if rc != 0:
        out["warmup_bin_err"] = err[-1500:]
        return out

    e_noop, rc, _ = _run_timed([*prefix, "build", "--locked", "--bin", "keeppeek"], env=env)
    out["m5a_noop_s"] = round(e_noop, 3)
    out["m5a_noop_rc"] = rc

    # Simulate a git HEAD update by bumping the git HEAD mtime.
    dot_git = REPOSITORY_ROOT / ".git"
    head_path: Path | None = None
    if dot_git.is_dir():
        head_path = dot_git / "HEAD"
    elif dot_git.is_file():
        content = dot_git.read_text(encoding="utf-8").strip()
        if content.startswith("gitdir:"):
            git_dir = Path(content.removeprefix("gitdir:").strip())
            if not git_dir.is_absolute():
                git_dir = REPOSITORY_ROOT / git_dir
            head_path = git_dir / "HEAD"
    if head_path and head_path.is_file():
        now = time.time()
        os.utime(head_path, (now, now))
        e_head, rc, _ = _run_timed([*prefix, "build", "--locked", "--bin", "keeppeek"], env=env)
        out["m5b_git_head_touch_s"] = round(e_head, 3)
        out["m5b_git_head_touch_rc"] = rc

    # M5c: 1-line edit in src/bin/keeppeek.rs (isolates bin compile + link time).
    bin_rs = REPOSITORY_ROOT / "src" / "bin" / "keeppeek.rs"
    orig_bin = _touch_marker(bin_rs, "build-perf-bench-m5c")
    try:
        e_link, rc, err = _run_timed([*prefix, "build", "--locked", "--bin", "keeppeek"], env=env)
        out["m5c_bin_edit_link_s"] = round(e_link, 3)
        out["m5c_bin_edit_link_rc"] = rc
        if rc != 0:
            out["m5c_err"] = err[-1000:]
    finally:
        _restore_file(bin_rs, orig_bin)
        _run_timed([*prefix, "build", "--locked", "--bin", "keeppeek"], env=env)

    # M5d: 1-line edit in src/server.rs (lib check + bin build + lib test build).
    server_rs = REPOSITORY_ROOT / "src" / "server.rs"
    orig_srv = _touch_marker(server_rs, "build-perf-bench-m5d")
    try:
        e_chk, rc_chk, _ = _run_timed([*prefix, "check", "--locked", "--bin", "keeppeek"], env=env)
        out["m5d_server_edit_check_s"] = round(e_chk, 3)
        out["m5d_server_edit_check_rc"] = rc_chk

        e_bld, rc_bld, _ = _run_timed([*prefix, "build", "--locked", "--bin", "keeppeek"], env=env)
        out["m5d_server_edit_build_s"] = round(e_bld, 3)
        out["m5d_server_edit_build_rc"] = rc_bld

        e_tst, rc_tst, _ = _run_timed(
            [*prefix, "test", "--locked", "--no-run", "-p", "keeppeek", "--lib"],
            env=env,
        )
        out["m5d_server_edit_test_norun_s"] = round(e_tst, 3)
        out["m5d_server_edit_test_norun_rc"] = rc_tst
    finally:
        _restore_file(server_rs, orig_srv)

    return out


def measure_m6_tests_and_fast() -> dict[str, Any]:
    env = _prebuilt_ui_env()
    out: dict[str, Any] = {}
    e_norun, rc_norun, err_norun = _run_timed(
        ["cargo", "test", "--locked", "--no-run", "--all"], env=env
    )
    out["test_norun_all_s"] = round(e_norun, 3)
    out["test_norun_all_rc"] = rc_norun
    if rc_norun != 0:
        out["test_norun_all_err"] = err_norun[-2000:]

    e_clippy, rc_clippy, err_clippy = _run_timed(
        [
            "cargo",
            "clippy",
            "--locked",
            "--all",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
        env=env,
    )
    out["clippy_all_warm_s"] = round(e_clippy, 3)
    out["clippy_all_warm_rc"] = rc_clippy
    if rc_clippy != 0:
        out["clippy_all_warm_err"] = err_clippy[-1500:]

    e_fast, rc_fast, fast_stdout = _run_timed(
        [sys.executable, str(REPOSITORY_ROOT / "scripts" / "check_fast.py")], capture=True
    )
    out["check_fast_wall_s"] = round(e_fast, 3)
    out["check_fast_rc"] = rc_fast
    out["check_fast_tail"] = fast_stdout[-2000:]
    return out


def measure_m7_ui() -> dict[str, Any]:
    e1, rc1, err1 = _run_timed(["bun", "run", "build"], cwd=UI_ROOT, capture=True)
    e2, rc2, _ = _run_timed(["bun", "run", "build"], cwd=UI_ROOT, capture=True)
    out: dict[str, Any] = {
        "ui_build_first_s": round(e1, 3),
        "ui_build_first_rc": rc1,
        "ui_build_second_s": round(e2, 3),
        "ui_build_second_rc": rc2,
    }
    if rc1 != 0:
        out["ui_build_err"] = err1[-1500:]
    return out


def measure_m8_toolchains() -> dict[str, Any]:
    results: dict[str, Any] = {}
    for tc in ("1.98.1", "1.99.0", "1.100.0", "1.101.0"):
        chk = subprocess.run(
            ["rustc", f"+{tc}", "--version"],
            capture_output=True,
            text=True,
            check=False,
        )
        if chk.returncode != 0:
            results[tc] = {"skipped": True}
            continue
        results[tc] = {
            "rustc": chk.stdout.strip(),
            "m2_cold_dev": measure_m2_cold_dev(toolchain=tc),
        }
    return results


def main() -> int:
    parser = argparse.ArgumentParser(description="KeepPeek build performance benchmark.")
    parser.add_argument("--label", default="snapshot", help="Output JSON label.")
    parser.add_argument(
        "--metrics",
        default="m1,m2,m3,m4,m5,m6,m7",
        help="Comma-separated list of metrics: m1,m2,m3,m4,m5,m6,m7,m8",
    )
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9._-]+", args.label):
        raise SystemExit(f"Invalid --label: {args.label!r}")
    wanted = {m.strip().lower() for m in args.metrics.split(",") if m.strip()}

    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    report: dict[str, Any] = {
        "label": args.label,
        "timestamp_utc": datetime.now(UTC).isoformat(),
        "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        "cargo": subprocess.check_output(["cargo", "--version"], text=True).strip(),
        "metrics": {},
    }

    runners = {
        "m1": ("M1 dep graph", measure_m1_deps),
        "m2": ("M2 cold dev keeppeek", measure_m2_cold_dev),
        "m3": ("M3 cold workspace", measure_m3_cold_workspace),
        "m4": ("M4 cold release", measure_m4_cold_release),
        "m5": ("M5 incremental loop", measure_m5_incremental),
        "m6": ("M6 tests/clippy/check-fast", measure_m6_tests_and_fast),
        "m7": ("M7 UI build", measure_m7_ui),
        "m8": ("M8 toolchains", measure_m8_toolchains),
    }
    for key in ("m1", "m7", "m2", "m3", "m4", "m5", "m6", "m8"):
        if key not in wanted:
            continue
        title, fn = runners[key]
        print(f"=== Running {title} ===", flush=True)
        started = time.perf_counter()
        report["metrics"][key] = fn()
        print(f"=== Finished {title} in {time.perf_counter() - started:.2f}s ===", flush=True)

    out_path = RESULTS_DIR / f"{args.label}.json"
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Saved report to {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
