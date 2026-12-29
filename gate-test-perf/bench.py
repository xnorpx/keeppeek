#!/usr/bin/env python3
"""Measure KeepPeek PR gate test timings, shard skew, and UI test performance."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

REPOSITORY_ROOT = Path(__file__).resolve().parent.parent
UI_ROOT = REPOSITORY_ROOT / "ui"
RESULTS_DIR = REPOSITORY_ROOT / "gate-test-perf" / "results"
NEXTEST_PASS_RE = re.compile(
    r"^\s*(?:PASS|FAIL|LEAK|TIMEOUT)\s+\[\s*([0-9.]+)s\]\s+(?:\([^)]+\)\s+)?(\S+)\s+(.+?)\s*$"
)
ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
WINDOWS_POST_MERGE_FILTERS = (
    "storage::volumes::runtime::",
    "storage::catalog::maintenance::",
    "storage::catalog::locations::",
    "config::metadata::pending::",
    "server::state_store_durable::qualification::",
    "server::state_store_durable::tests::continuous_churn_reuses_disk_without_restart",
    "server::state_store_durable::tests::churn_holds_a_steady_disk_ceiling_and_reclaims_quota",
)


def _strip_ansi(text: str) -> str:
    return ANSI_RE.sub("", text)


def _base_env() -> dict[str, str]:
    env = os.environ.copy()
    env.setdefault("CARGO_INCREMENTAL", "0")
    ui_build = UI_ROOT / "build"
    if (ui_build / "index.html").is_file():
        env.setdefault("KEEPPEEK_PREBUILT_UI_DIR", str(ui_build))
    return env


def _run_timed(
    cmd: list[str],
    *,
    cwd: Path = REPOSITORY_ROOT,
    env: dict[str, str] | None = None,
) -> tuple[float, int, str]:
    merged_env = _base_env()
    if env:
        merged_env.update(env)
    start = time.perf_counter()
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


def _parse_nextest_output(text: str) -> dict[str, Any]:
    by_key: dict[tuple[str, str], dict[str, Any]] = {}
    for raw_line in text.splitlines():
        line = _strip_ansi(raw_line)
        match = NEXTEST_PASS_RE.match(line)
        if not match:
            continue
        dur_s = float(match.group(1))
        binary = match.group(2)
        name = match.group(3)
        by_key[(binary, name)] = {"duration_s": dur_s, "binary": binary, "name": name}
    tests = sorted(by_key.values(), key=lambda t: t["duration_s"], reverse=True)
    total_cpu_s = round(sum(t["duration_s"] for t in tests), 3)
    return {
        "parsed_test_count": len(tests),
        "total_test_cpu_s": total_cpu_s,
        "top_50": tests[:50],
        "shard_sim_3_way": _simulate_3_way_shards(tests),
    }


def _simulate_3_way_shards(tests: list[dict[str, Any]]) -> dict[str, Any]:
    if not tests:
        return {}
    by_name = sorted(tests, key=lambda t: (t["binary"], t["name"]))
    count_loads = [0.0, 0.0, 0.0]
    hash_loads = [0.0, 0.0, 0.0]
    for idx, test in enumerate(by_name):
        count_loads[idx % 3] += test["duration_s"]
        key = f"{test['binary']}::{test['name']}".encode()
        bucket = int.from_bytes(hashlib.blake2b(key, digest_size=4).digest(), "little") % 3
        hash_loads[bucket] += test["duration_s"]
    return {
        "count_cpu_s": [round(x, 2) for x in count_loads],
        "count_skew_s": round(max(count_loads) - min(count_loads), 2),
        "hash_cpu_s": [round(x, 2) for x in hash_loads],
        "hash_skew_s": round(max(hash_loads) - min(hash_loads), 2),
    }


def _parse_playwright_reports(report_root: Path) -> dict[str, Any]:
    if not report_root.is_dir():
        return {"skipped": True, "reason": f"Missing {report_root}"}
    shard_totals: dict[str, float] = {}
    cases: list[dict[str, Any]] = []
    for json_path in sorted(report_root.rglob("playwright.json")):
        shard_name = json_path.parent.parent.name
        data = json.loads(json_path.read_text(encoding="utf-8", errors="replace"))
        total_ms = 0.0

        def walk(suite: dict[str, Any], prefix: str, shard: str = shard_name) -> None:
            nonlocal total_ms
            title = suite.get("title") or ""
            next_prefix = f"{prefix} > {title}" if prefix and title else (prefix or title)
            for spec in suite.get("specs", []):
                spec_title = spec.get("title") or ""
                for test in spec.get("tests", []):
                    for res in test.get("results", []):
                        dur_ms = float(res.get("duration") or 0.0)
                        total_ms += dur_ms
                        cases.append(
                            {
                                "shard": shard,
                                "file": spec.get("file") or suite.get("file") or "",
                                "title": f"{next_prefix} :: {spec_title}",
                                "duration_s": round(dur_ms / 1000.0, 3),
                                "status": res.get("status") or "",
                            }
                        )
            for child in suite.get("suites", []):
                walk(child, next_prefix, shard)

        for root_suite in data.get("suites", []):
            walk(root_suite, "")
        shard_totals[shard_name] = round(total_ms / 1000.0, 2)
    cases.sort(key=lambda c: c["duration_s"], reverse=True)
    return {
        "case_count": len(cases),
        "shard_sum_cpu_s": shard_totals,
        "shard_cpu_skew_s": (
            round(max(shard_totals.values()) - min(shard_totals.values()), 2)
            if shard_totals
            else 0.0
        ),
        "top_20": cases[:20],
    }


def measure_t1_nextest_all() -> dict[str, Any]:
    cmd = [
        "cargo",
        "nextest",
        "run",
        "--locked",
        "--workspace",
        "--lib",
        "--bins",
        "--tests",
        "--no-fail-fast",
        "--success-output",
        "never",
        "--status-level",
        "pass",
        "--final-status-level",
        "pass",
    ]
    elapsed, rc, out = _run_timed(cmd)
    parsed = _parse_nextest_output(out)
    parsed["wall_s"] = round(elapsed, 3)
    parsed["exit_code"] = rc
    parsed["command"] = " ".join(cmd)
    if rc != 0:
        parsed["output_tail"] = _strip_ansi(out)[-2500:]
    return parsed


def measure_t2_durable_state() -> dict[str, Any]:
    cmd = [
        "cargo",
        "nextest",
        "run",
        "--locked",
        "-p",
        "keeppeek",
        "--lib",
        "--test-threads=2",
        "--no-fail-fast",
        "--status-level",
        "pass",
        "--final-status-level",
        "pass",
        "-E",
        "test(/server::state_store_durable::/)",
    ]
    elapsed, rc, out = _run_timed(cmd)
    parsed = _parse_nextest_output(out)
    parsed["wall_s"] = round(elapsed, 3)
    parsed["exit_code"] = rc
    parsed["command"] = " ".join(cmd)
    if rc != 0:
        parsed["output_tail"] = _strip_ansi(out)[-2500:]
    return parsed


def measure_t3_windows_pr() -> dict[str, Any]:
    steps: list[dict[str, Any]] = []
    durable_cmd = [
        "cargo",
        "test",
        "--locked",
        "-p",
        "keeppeek",
        "--lib",
        "server::state_store_durable::",
        "--",
        "--test-threads=2",
    ]
    for flt in WINDOWS_POST_MERGE_FILTERS:
        durable_cmd.extend(["--skip", flt])
    cmds = [
        ("durable_state_pr", durable_cmd),
        (
            "windows_lib_targeted",
            [
                "cargo",
                "test",
                "--locked",
                "-p",
                "keeppeek",
                "--lib",
                "--",
                "--test-threads=1",
                "runtime_profile_",
                "volume_roots_reject_windows_devices_and_ambiguous_paths",
                "acknowledged_retirement_cleans_receipts_and_retries_without_media_deletion",
            ],
        ),
        (
            "tui_terminal",
            [
                "cargo",
                "test",
                "--locked",
                "-p",
                "keeppeek",
                "--test",
                "tui_terminal",
                "--",
                "--test-threads=1",
            ],
        ),
        (
            "supervisor_lib",
            [
                "cargo",
                "test",
                "--locked",
                "-p",
                "keeppeek-supervisor",
                "--lib",
                "--",
                "--test-threads=1",
            ],
        ),
        (
            "tui_recording_continuity",
            [
                "cargo",
                "test",
                "--locked",
                "-p",
                "test-camera",
                "--test",
                "tui_recording_continuity",
                "--",
                "--test-threads=1",
            ],
        ),
    ]
    total_s = 0.0
    for name, cmd in cmds:
        elapsed, rc, out = _run_timed(cmd)
        total_s += elapsed
        item: dict[str, Any] = {
            "name": name,
            "wall_s": round(elapsed, 3),
            "exit_code": rc,
        }
        if rc != 0:
            item["output_tail"] = _strip_ansi(out)[-2000:]
        steps.append(item)
    return {"total_wall_s": round(total_s, 3), "steps": steps}


def measure_t4_e2e_builds() -> dict[str, Any]:
    out: dict[str, Any] = {}
    e_prep, rc_prep, log_prep = _run_timed(["bun", "run", "test:e2e:prepare"], cwd=UI_ROOT)
    out["test_e2e_prepare_s"] = round(e_prep, 3)
    out["test_e2e_prepare_rc"] = rc_prep
    if rc_prep != 0:
        out["test_e2e_prepare_tail"] = _strip_ansi(log_prep)[-2000:]

    e_auth, rc_auth, log_auth = _run_timed(
        [
            "cargo",
            "test",
            "--locked",
            "--release",
            "--lib",
            "issue123_browser_fixture",
            "--no-run",
        ]
    )
    out["auth_fixture_norun_s"] = round(e_auth, 3)
    out["auth_fixture_norun_rc"] = rc_auth
    if rc_auth != 0:
        out["auth_fixture_norun_tail"] = _strip_ansi(log_auth)[-2000:]
    return out


def measure_t5_ui_tests() -> dict[str, Any]:
    out: dict[str, Any] = {}
    e_static, rc_static, log_static = _run_timed(["bun", "run", "quality:static"], cwd=UI_ROOT)
    out["quality_static_s"] = round(e_static, 3)
    out["quality_static_rc"] = rc_static
    if rc_static != 0:
        out["quality_static_tail"] = _strip_ansi(log_static)[-2000:]

    e_cov, rc_cov, log_cov = _run_timed(["bun", "run", "test:unit:coverage:ci"], cwd=UI_ROOT)
    out["unit_coverage_ci_s"] = round(e_cov, 3)
    out["unit_coverage_ci_rc"] = rc_cov
    if rc_cov != 0:
        out["unit_coverage_ci_tail"] = _strip_ansi(log_cov)[-2000:]

    out["pr726_playwright_reports"] = _parse_playwright_reports(RESULTS_DIR / "pr726-ci-logs")
    return out


def measure_t6_check_fast() -> dict[str, Any]:
    cmd = [sys.executable, str(REPOSITORY_ROOT / "scripts" / "check_fast.py")]
    elapsed, rc, out = _run_timed(cmd)
    res: dict[str, Any] = {"wall_s": round(elapsed, 3), "exit_code": rc}
    if rc != 0:
        res["output_tail"] = _strip_ansi(out)[-2500:]
    return res


def measure_t7_doctest_and_export() -> dict[str, Any]:
    e_doc, rc_doc, out_doc = _run_timed(["cargo", "test", "--locked", "--doc", "--all"])
    e_exp, rc_exp, out_exp = _run_timed(
        [
            "cargo",
            "test",
            "--locked",
            "server::tests::export_job_runs_reports_gaps_and_downloads_verified_file",
            "--lib",
        ],
        env={"KEEPPEEK_VALIDATE_EXPORT_MEDIA": "1"},
    )
    res: dict[str, Any] = {
        "doctests_wall_s": round(e_doc, 3),
        "doctests_rc": rc_doc,
        "export_media_test_wall_s": round(e_exp, 3),
        "export_media_test_rc": rc_exp,
    }
    if rc_doc != 0:
        res["doctests_tail"] = _strip_ansi(out_doc)[-2000:]
    if rc_exp != 0:
        res["export_media_tail"] = _strip_ansi(out_exp)[-2000:]
    return res


def measure_t8_pr_gate_profiles() -> dict[str, Any]:
    cmd_pr = [
        "cargo",
        "nextest",
        "run",
        "--locked",
        "--workspace",
        "--lib",
        "--profile",
        "pr-gate",
        "--no-fail-fast",
        "--success-output",
        "never",
        "--status-level",
        "pass",
        "--final-status-level",
        "pass",
    ]
    e_pr, rc_pr, out_pr = _run_timed(cmd_pr)
    pr_parsed = _parse_nextest_output(out_pr)
    pr_parsed["wall_s"] = round(e_pr, 3)
    pr_parsed["exit_code"] = rc_pr
    pr_parsed["command"] = " ".join(cmd_pr)
    if rc_pr != 0:
        pr_parsed["output_tail"] = _strip_ansi(out_pr)[-2500:]

    res: dict[str, Any] = {"pr_gate": pr_parsed}
    if sys.platform == "win32":
        cmd_win = [
            "cargo",
            "nextest",
            "run",
            "--locked",
            "-p",
            "keeppeek",
            "-p",
            "keeppeek-supervisor",
            "-p",
            "keeppeek-webrtc",
            "-p",
            "rouille",
            "--lib",
            "--profile",
            "pr-gate-windows",
            "--no-fail-fast",
            "--status-level",
            "pass",
            "--final-status-level",
            "pass",
        ]
        e_win, rc_win, out_win = _run_timed(cmd_win)
        win_parsed = _parse_nextest_output(out_win)
        win_parsed["wall_s"] = round(e_win, 3)
        win_parsed["exit_code"] = rc_win
        win_parsed["command"] = " ".join(cmd_win)
        if rc_win != 0:
            win_parsed["output_tail"] = _strip_ansi(out_win)[-2500:]
        res["pr_gate_windows"] = win_parsed
    return res


def main() -> int:
    parser = argparse.ArgumentParser(description="KeepPeek PR gate test performance benchmark.")
    parser.add_argument("--label", default="snapshot", help="Output JSON label.")
    parser.add_argument(
        "--metrics",
        default="t1,t2,t5,t6,t7",
        help="Comma-separated list: t1,t2,t3,t4,t5,t6,t7,t8",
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
        "nextest": subprocess.check_output(["cargo", "nextest", "--version"], text=True)
        .splitlines()[0]
        .strip(),
        "metrics": {},
    }

    runners = {
        "t1": ("T1 nextest workspace", measure_t1_nextest_all),
        "t2": ("T2 durable-state", measure_t2_durable_state),
        "t3": ("T3 Windows PR tests", measure_t3_windows_pr),
        "t4": ("T4 E2E builds", measure_t4_e2e_builds),
        "t5": ("T5 UI static/unit/Playwright", measure_t5_ui_tests),
        "t6": ("T6 warm check_fast", measure_t6_check_fast),
        "t7": ("T7 doctests and export test", measure_t7_doctest_and_export),
        "t8": ("T8 PR-gate profiles", measure_t8_pr_gate_profiles),
    }
    for key in ("t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8"):
        if key not in wanted:
            continue
        title, fn = runners[key]
        print(f"=== Running {title} ===", flush=True)
        started = time.perf_counter()
        report["metrics"][key] = fn()
        print(
            f"=== Finished {title} in {time.perf_counter() - started:.2f}s ===",
            flush=True,
        )

    out_path = RESULTS_DIR / f"{args.label}.json"
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Saved report to {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
