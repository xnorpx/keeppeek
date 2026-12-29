# KeepPeek PR Gate Test Performance Journal

## Session Goal

This journal records three optimization waves that cut KeepPeek PR gate time to about 5 minutes.
The PR gate now runs only fast, deterministic, non-realtime unit tests and Sans-IO UI tests.
Cross-platform checks run on Linux only during PRs.
All realtime, browser, container, and duplicate Windows checks run post-merge and gate `Main Release Gate`.

- Branch: `gate_test_perf`
- Base commit: `65637a4241ab774acc1987ad2075a3fafbd473f3` (`origin/main` after PR `#726`)
- Local hardware: AMD Ryzen 5 5600G (6 cores, 12 threads), 15.3 GB RAM, Windows PowerShell 5.1
- Toolchain: `cargo-nextest 0.9.143`, `rustc` stable and `1.101.0`, Bun `1.4.5`, Python `3.12`

## Guardrails

- Zero tests deleted or weakened.
- Zero changes to `api/`.
- Zero pushes, pull requests, or merges.
- `ui/scripts/workflow-security.spec.ts` passes after every workflow edit (`7/7` tests, `605` assertions).
- `ui/scripts/ui-sans-io.spec.ts` guards PR-gate UI specs against Playwright imports, child spawns, and real timers.

## Baseline CI Timings (PR #726 Run `52337331038`)

| Job                                         | Total (s) | Largest Steps                                                             |
| ------------------------------------------- | --------: | ------------------------------------------------------------------------- |
| `Rust Build (windows-latest)`               |      1201 | `Run Windows PR Rust tests=573s`, `Build Rust workspace=370s`, `NSIS=88s` |
| `UI Authentication E2E Build`               |       772 | `Build shared authentication browser fixture=747s`                        |
| `Rust Test (ubuntu-latest, core-3)`         |       633 | `Run Rust tests=546s` (`history_scan_limit=121.89s`)                      |
| `Rust Test (ubuntu-latest, durable-state)`  |       632 | `Run Rust tests=569s` (`value_quota=271.99s`)                             |
| `UI E2E Build`                              |       595 | `Build shared Playwright binaries and fixtures=569s`                      |
| `Fake Cameras Container Build & Smoke Test` |       564 | `docker build=546s`                                                       |
| `Rust Test (ubuntu-latest, core-2)`         |       553 | `Run Rust tests=474s`                                                     |
| `Rust Test (ubuntu-latest, core-1)`         |       535 | `Run Rust tests=439s`                                                     |
| `Container Build & Smoke Test`              |       443 | `docker build=418s`                                                       |
| `Object Detection Integration`              |       434 | `Build integration binaries=132s`, `Verify exported media=83s`            |
| `UI E2E (4/4)`                              |       252 | `Run Playwright shard=204s` (`98s` skew vs `1/4`)                         |
| `Object Detection Example (windows-latest)` |       202 | `Install Python deps=82s`, `setup-ffmpeg=57s`                             |
| `Rust Doctests`                             |       196 | `cargo test --locked --doc --all=169s`                                    |
| `Clippy`                                    |       187 | `cargo clippy=151s`                                                       |
| `Coverage (Rust + UI)`                      |       136 | `Generate Svelte and TypeScript coverage=106s`                            |
| `Object Detection Example (ubuntu-latest)`  |       121 | `Install Python deps=61s`, `setup-python=31s`                             |
| `External Analysis Conformance`             |       117 | `setup-python=30s`                                                        |
| `UI (ubuntu-latest)`                        |        65 | `Run static UI quality checks=41s`                                        |
| `UI Windows Build`                          |        57 | `Install UI deps=21s`, `Build production UI=20s`                          |

## Local Measurements Across Waves (Windows)

| Metric                            |   Baseline (`baseline.json`) | Wave 1+2 (`final.json`) | Wave 3 (PR Gate) | Speedup vs Baseline |
| --------------------------------- | ---------------------------: | ----------------------: | ---------------: | ------------------: |
| Full workspace `nextest` (`T1`)   | `1783.29s` (2 contend fails) | `450.48s` (`5359` pass) |              n/a |             `3.96x` |
| `durable-state` CPU (`T2`)        |                    `608.28s` |                 `9.07s` |     in `pr-gate` |             `67.1x` |
| `pr-gate` Rust lib (`3582` tests) |                          n/a |                     n/a |        `103.45s` |     `~35s`/CI shard |
| `pr-gate-windows` (`107` tests)   |        `573s` CI (`235s` T3) |               `235.45s` |          `4.45s` |   `>100x` test step |
| `quality:static` (`T5`)           |                     `61.92s` |                `24.73s` |         `18.72s` |             `3.31x` |
| `test:unit:bun` (Sans-IO UI)      |               `721` (`7.6s`) |          `721` (`7.6s`) |  `764` (`4.86s`) |         `+43` tests |
| `test:unit:coverage:ci` (`T5`)    |                    `272.98s` |                `63.65s` |         `61.36s` |             `4.45x` |
| `ui` production build             |                          n/a |                     n/a |         `16.64s` |                 n/a |
| `doctest` (`T7` / Option A)       |                     `54.16s` |                `38.38s` |     `88` ex-keep |             `1.41x` |
| `export_media_test` (`T7`)        |                      `4.74s` |                 `3.56s` |       post-merge |             `1.33x` |

### Key Individual Test Speedups (Wave 1+2)

| Test                                                                          |        Before |   After | Speedup |
| ----------------------------------------------------------------------------- | ------------: | ------: | ------: |
| `state_store_durable::qualification::value_quota_rejects_without_mutation...` | `313.80s` Win | `0.86s` |  `365x` |
| `state_store_durable::tests::continuous_churn_reuses_disk_without_restart`    |  `56.18s` Win | `2.27s` | `24.7x` |
| `state_store_durable::tests::churn_holds_a_steady_disk_ceiling...`            |  `43.87s` Win | `1.49s` | `29.5x` |
| `state_store_durable::qualification::latency_distribution_for_127...`         |  `27.46s` Win | `1.81s` | `15.2x` |
| `storage::catalog::maintenance::tests::history_scan_limit...`                 | `125.20s` Win | `3.58s` | `35.0x` |
| `storage::catalog::locations::recordings::bytes_tests::legacy_bytes_10k`      |  `53.86s` Win | `1.29s` | `41.9x` |
| `storage::catalog::turso_profile_tests::event_backwards_search...`            |  `47.05s` Win | `3.68s` | `12.8x` |
| `storage::catalog::tests::startup_and_cleanup_queries...`                     |  `51.02s` Win | `4.29s` | `11.9x` |
| `shares::tests::global_active_grants_are_bounded...`                          |  `13.28s` Win | `0.23s` | `56.8x` |
| `notifications::profile_suppression_tests::timed_out_profile_suppression...`  |   `5.32s` Win | `0.08s` | `68.2x` |
| `recording_retention_media::missing::...`                                     |  `81.82s` Win | `4.35s` | `18.8x` |
| `recording_retention_catalog::catalog_event_query_preserves_half_open...`     |  `38.81s` Win | `1.32s` | `29.3x` |
| `ui/e2e/guest-range-https.e2e.ts:359`                                         |    `48.2s` CI | `15.7s` |  `3.1x` |
| `ui/e2e/dashboard.e2e.ts:373`                                                 |    `20.7s` CI | `0.42s` | `49.3x` |

## Wave 3 Architecture: Sub-5-Minute PR Gate

### Exact Nextest Partition Completeness Proof

`cargo nextest list --locked --workspace --lib --bins --tests --message-format oneline` showed:

- `all = 5,375` tests
- `pr-gate = 3,582` tests (pure `--lib` non-realtime unit tests, includes all 16 new unit tests)
- `post-merge-realtime = 1,793` tests (exact boolean complement of `pr-gate`)
- `pr-gate-windows = 107` tests (Windows-OS-only non-realtime `--lib` tests)
- `overlap = 0`, `missing = 0`, `extra = 0`

### PR Gate vs Post-Merge Job Matrix

| Gate Stage                                                  | Jobs                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Notes                                                                                      |
| ----------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| PR Gate (`~2-4 min` target)                                 | `Format`, `Godzilla`, `Unused Dependencies`, `Dependency Audit`, `Book`, `Clippy` (3-file UI stub), `Rust Doctests` (ex-`keeppeek`/`test-camera`), `Rust Test` (`core-1..3` + `durable-state` via `pr-gate` profile + 3-file UI stub), `Rust Build (windows-latest)` (`cargo check --bins` + `pr-gate-windows` `107` tests + 3-file UI stub), `UI (ubuntu-latest)` (`quality:static` + `test:unit:bun` + `build`), `Coverage (Rust + UI)`, `Object Detection Example (ubuntu-latest)`    | Cross-platform checks run on Linux only during PRs. No Bun or FFmpeg runs in PR Rust jobs. |
| Post-Merge (`push` to `main`, gated by `Main Release Gate`) | `Rust Test (ubuntu-latest, realtime-1/2)`, `Rust Test (windows-latest, core/durable-state)`, `macOS`, `UI E2E Build`, `UI Authentication E2E Build`, `UI E2E (1..4/4)`, `UI Playback Performance`, `Home Assistant Container`, `External Analysis Conformance`, `Object Detection Integration`, `Object Detection Example (windows-latest)`, `UI Windows Build`, `Container Build & Smoke Test`, `Fake Cameras Container Build & Smoke Test`, `Windows Release Build`, `Windows Signing` | Zero deleted tests. Every realtime and duplicate platform job gates `Main Release Gate`.   |

### Added Deterministic Sans-IO Coverage

- **Rust (`+16` tests, all `24-36ms` each)**:
  - `src/tui.rs`: `48`-state `(DashboardMode, TTY, TERM)` resolution and CLI parsing.
  - `src/notifications/cloud_limits.rs`: injected-clock `120/hr` and `500/day` sliding-window caps.
  - `src/storage/retention.rs`: half-open `[start, end)` boundaries and `Protected` selection.
  - `src/storage/archive/worker.rs`: probe, lease, cancel, and `Scan` state transitions in `state_machine_tests`.
  - `src/server/ui_assets.rs`: compressibility, `511`/`512`-byte threshold, ETag matching, and reserved-route 404 guards.
- **UI (`+43` Bun tests, `9` new files, `764/764` in `4.86s`)**:
  - Deleted all 4 real `setTimeout` waits (`KeepExportPanel`, `timeline-repository`, `server-log-stream`, `peek-viewer`).
  - Added Sans-IO specs for `SharedProfileWatch`, `RangeSharePreview`, analytics RPC, event search RPC, `event-keyframe-preview`, HA `direct-talkback` and `direct-audio`, and `camera-inventory`.
  - Added `ui/scripts/ui-sans-io.spec.ts` to block Playwright imports, unapproved child spawns, and real timers `>= 50ms`.

## Experiment Log (Kept and Rejected)

| Wave | Owner              | Change                                                                                                                                                                                                                     | Impact                                                                      | Status                                    |
| ---- | ------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- | ----------------------------------------- |
| 0    | coordinator        | `gate-test-perf/bench.py` and `JOURNAL.md`                                                                                                                                                                                 | Measurement harness                                                         | Kept (`472ea8b5`, `b2b36604`)             |
| 1    | `ci-gate-arch`     | Unified Windows PR `nextest` graph, PR `zlib` NSIS, `hash:` sharding, `KEEPPEEK_VALIDATE_EXPORT_MEDIA=1` in `rust-test`, reuse `ui-e2e-linux`, overlap `check_fast.py` linters                                             | `-450s+` Win PR, `-239s` OD integration, `-23.3s` warm `check_fast.py`      | Kept (`1172f7ad`)                         |
| 1    | `e2e-auth-opt`     | Standalone `examples/authentication_browser_fixture.rs`, `opt-level=1` E2E builds, `serve-e2e-ui.ts`, LPT shards, `guest-range-https` `48.2s -> 15.7s`, `dashboard` `20.7s -> 0.42s`, parallel `quality:static` and Vitest | `-610s+` auth build, `3.31x` static, `4.45x` coverage                       | Kept (`8970d6c9`)                         |
| 1    | `rust-test-opt`    | `rouille` `stoppable()` `1s -> 20ms`, batched catalog DDL/events/recordings, cached SQL, tightened `#[cfg(test)]` stop budgets, shared retention catalogs, parallel TUI checks                                             | `-570.07s` local test CPU across 31 tests                                   | Kept (`b8a1eeb0`, `72a4b926`, `40cd8e2d`) |
| 1    | `durable-test-opt` | `prepare_cached`, partial expiry index, transactional `NamespaceMeta`, Win32 ACL API, skip empty `jobs::prune` DDL, batched seeding                                                                                        | `durable-state` `347.9s -> 14.9s` O0, `history_scan_limit` `121.9s -> 9.5s` | Kept (`56f3a902`..`555778fe`)             |
| 2    | coordinator        | Sync `main.yml` auth fixture example and track it in `ci.yml` `changes` regex                                                                                                                                              | Prevents post-merge release compile regression                              | Kept (`79ee1aa9`)                         |
| 2    | `ci-gate-arch`     | Option A `doctest` split, UI stubs for `durable-state` and `clippy`, sparse/parallel `sample-videos` fetch                                                                                                                 | `-171s` doctest job, `-30s` durable, `-28s` clippy                          | Kept (`dcf318dd`)                         |
| 2    | coordinator        | Run all 21 `durable-state` tests on Windows PRs (later superseded by Wave 3 cross-platform split)                                                                                                                          | Expanded coverage before Wave 3                                             | Kept (`ab953b33`)                         |
| 2    | coordinator        | `[profile.dev.package.turso_core] opt-level = 2`                                                                                                                                                                           | `durable-state` `19.28s -> 6.68s`, SQL4 `52.93s -> 12.84s` CPU              | Kept (`ff425054`)                         |
| 3    | `ui-sans-io-tests` | Eliminate 4 real `setTimeout` waits, add 8 Sans-IO suites and `ui-sans-io.spec.ts`                                                                                                                                         | `+43` Bun tests, `100%` deterministic                                       | Kept (`97b21c0d`)                         |
| 3    | `rust-unit-tests`  | Add 16 `<50ms` Rust unit tests and check 3-file UI stub                                                                                                                                                                    | Stronger PR coverage, `24-36ms` per test                                    | Kept (`2677145d`)                         |
| 3    | `pr-gate-ci`       | Complementary `pr-gate`/`post-merge-realtime`/`pr-gate-windows` profiles, 3-file UI stub, move 12 realtime and duplicate Windows jobs post-merge                                                                           | `3582` lib tests in `103.45s`, `107` Win tests in `4.45s`, exact partition  | Kept (`296b890b`)                         |
| —    | `ci-gate-arch`     | 2-stage `cargo nextest archive` for Linux shards                                                                                                                                                                           | `~430s + test` vs `~330s + test` (`~100s` slower)                           | Rejected                                  |
| —    | `ci-gate-arch`     | GHA cache for `~/.cache/ms-playwright`                                                                                                                                                                                     | Saves `~2s`, risks evicting `rust-cache` from 10 GB cap                     | Rejected                                  |
| —    | `ci-gate-arch`     | `cargo nextest` default in Windows `check_fast.py`                                                                                                                                                                         | `176.23s` vs `121.83s` in-process `cargo test` (`+54.4s`)                   | Rejected                                  |
