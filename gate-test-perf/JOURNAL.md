# KeepPeek PR Gate Test Performance Journal

## Session Goal

This journal records experiments to make the KeepPeek PR gate faster without losing test coverage.
Every kept change must keep or increase coverage, pass tests, and follow repository rules.

- Branch: `gate_test_perf`
- Base commit: `65637a4241ab774acc1987ad2075a3fafbd473f3` (`origin/main` after PR `#726`)
- Minimum session end time: `2026-12-28T20:48:03-08:00`
- Local hardware: AMD Ryzen 5 5600G (6 cores, 12 threads), 15.3 GB RAM, Windows PowerShell 5.1
- Toolchain: `cargo-nextest 0.9.143`, Bun, Python 3.12

## Guardrails

- Do not delete tests or weaken assertions.
- Do not push branches, open PRs, or merge changes.
- Keep `api/` unchanged.
- Keep `ui/scripts/workflow-security.spec.ts` passing after every workflow edit.
- Set `CARGO_INCREMENTAL=0` and limit parallel Cargo jobs to protect disk space.

## Baseline CI Timings (PR #726 Run `52337331038`)

| Job                                       | Total (s) | Largest Steps                                                                    |
| ----------------------------------------- | --------: | -------------------------------------------------------------------------------- |
| `Rust Build (windows-latest)`             |      1201 | `Run Windows PR Rust tests=573s`, `Build Rust workspace=370s`, `NSIS=88s`        |
| `UI Authentication E2E Build`             |       772 | `Build shared authentication browser fixture=747s`                               |
| `Rust Test (ubuntu-latest, core-3)`       |       633 | `Run Rust tests=546s`                                                            |
| `Rust Test (ubuntu-latest, durable-state)`|       632 | `Run Rust tests=569s`                                                            |
| `UI E2E Build`                            |       595 | `Build shared Playwright binaries and fixtures=569s`                             |
| `Fake Cameras Container Build & Smoke Test`|      564 | `docker build=546s`                                                              |
| `Rust Test (ubuntu-latest, core-2)`       |       553 | `Run Rust tests=474s`                                                            |
| `Rust Test (ubuntu-latest, core-1)`       |       535 | `Run Rust tests=439s`                                                            |
| `Container Build & Smoke Test`            |       443 | `docker build=418s`                                                              |
| `Object Detection Integration`            |       434 | `Build KeepPeek integration binaries=132s`, `Verify exported media=83s`          |
| `UI E2E (4/4)`                            |       252 | `Run Playwright shard=204s`                                                      |
| `UI E2E (3/4)`                            |       220 | `Run Playwright shard=185s`                                                      |
| `Object Detection Example (windows-latest)`|      202 | `Install Python deps=82s`, `setup-ffmpeg=57s`                                    |
| `Rust Doctests`                           |       196 | `cargo test --locked --doc --all=169s`                                           |
| `UI E2E (2/4)`                            |       193 | `Run Playwright shard=161s`                                                      |
| `Clippy`                                  |       187 | `cargo clippy=151s`                                                              |
| `UI E2E (1/4)`                            |       137 | `Run Playwright shard=106s`                                                      |
| `Coverage (Rust + UI)`                    |       136 | `Generate Svelte and TypeScript coverage=106s`                                   |
| `Object Detection Example (ubuntu-latest)`|       121 | `Install Python deps=61s`, `setup-python=31s`                                    |
| `External Analysis Conformance`           |       117 | `setup-python=30s`                                                               |
| `UI (ubuntu-latest)`                      |        65 | `Run static UI quality checks=41s`                                               |
| `UI Windows Build`                        |        57 | `Install UI deps=21s`, `Build production UI=20s`                                 |

## Post-Merge Reference Timings (`main` Run `52358242669`)

| Job                                        | Total (s) | Largest Steps                                     |
| ------------------------------------------ | --------: | ------------------------------------------------- |
| `macOS`                                    |      3260 | `Run macOS Rust tests=2264s`, `Build=792s`        |
| `Rust Test (windows-latest, core)`         |      2556 | `Run Rust tests=2358s`                            |
| `Rust Test (windows-latest, durable-state)`|      1038 | `Run Rust tests=886s`                             |
| `Windows Release Build (windows-x86_64)`   |       854 | `Build Windows release binaries=769s`             |
| `Rust Test (ubuntu-latest, core-3)`        |       635 | `Run Rust tests=580s`                             |
| `UI Authentication E2E Build`              |       614 | `Build shared authentication browser fixture=580s`|
| `UI E2E Build`                             |       593 | `Build shared Playwright binaries=555s`           |
| `Rust Test (ubuntu-latest, durable-state)` |       554 | `Run Rust tests=510s`                             |

## Hypothesis Backlog

1. Decouple `issue123_browser_fixture` from the full unit-test binary in `UI Authentication E2E Build` (`747s`).
2. Cut `durable-state` runtime (`569s` Linux, `886s` Windows) by optimizing `state_store_durable` test setup and quota loops.
3. Switch Windows PR tests in `rust-build` (`573s`) from sequential `cargo test` to `cargo nextest` and remove redundant builds.
4. Cut `UI E2E` shard time and 98s skew (`106s` to `204s`) by serving prebuilt UI instead of `vite dev` and removing fixed waits.
5. Reuse `ui-e2e-linux` artifacts in `Object Detection Integration` (`132s` rebuild) and speed up `export_job_runs_reports_gaps_and_downloads_verified_file` (`83s`).
6. Optimize Top-50 slowest `core-1/2/3` Rust tests and `Rust Doctests` (`169s`).
7. Parallelize `quality:static` (`41s`) and speed up `test:unit:coverage:ci` (`106s`).
8. Evaluate `cargo nextest` partitioning (`hash:` vs `count:`) and archive reuse across Linux shards.
9. Evaluate fast PR NSIS compression and scoped Windows build targets in `Rust Build (windows-latest)`.
10. Evaluate `cargo nextest` in `scripts/check_fast.py` for local developer speed.
11. Evaluate adding more PR gate coverage once fast tests free budget.

## Local Baseline Measurements

Pending baseline run via `gate-test-perf/bench.py --label baseline`.

## Experiment Log

| Wave | Owner | Change | Metric Impact | Status |
| ---- | ----- | ------ | ------------- | ------ |
| 0 | coordinator | Add `gate-test-perf/bench.py` and `JOURNAL.md` | Harness ready | Done |
