# KeepPeek Build Performance & Dependency Cleanup Journal

Session start: `2026-12-27T18:22:57-08:00`
Branch: `optimize_build_performance`

## Environment

- **OS**: Windows (PowerShell 5.1)
- **CPU**: AMD Ryzen 5 5600G (6 cores / 12 logical threads)
- **RAM**: 15.3 GB
- **Active Toolchain**: `rustc 1.98.1 (48a229cea 2026-09-01)` / `cargo 1.98.1 (797e8a9bc 2026-08-05)`
- **Other Installed Toolchains**: `1.99.0`, `1.100.0`, `1.101.0`
- **Linkers**: MSVC `link.exe`, bundled `rust-lld`, LLVM in `C:\Program Files\LLVM\bin`
- **Build Tools**: `bun 1.4.5`, `nasm`, `cargo-nextest`, `cargo-machete`, `cargo-deny`, `cargo-audit`

## Executive Progression Summary

### M1: Dependency Graph

| Metric (All Platforms)      | Baseline | Wave 1+2 | Final (Post-Rebase) |    Delta |
| --------------------------- | -------: | -------: | ------------------: | -------: |
| Total resolved packages     |      753 |      598 |                 625 | **-128** |
| Workspace members           |       70 |       30 |                  32 |  **-38** |
| `keeppeek` normal+build     |      666 |      552 |                 589 |  **-77** |
| `keeppeek` normal+build+dev |      699 |      586 |                 613 |  **-86** |
| Duplicate crate names       |       61 |       27 |                  34 |  **-27** |
| Proc-macro crates           |       52 |       44 |                  44 |   **-8** |
| Build scripts               |       99 |       91 |                  90 |   **-9** |
| `*-sys` crates              |       13 |       10 |                   9 |   **-4** |

| Metric (Windows x86_64)     | Baseline | Wave 1+2 | Final (Post-Rebase) |    Delta |
| --------------------------- | -------: | -------: | ------------------: | -------: |
| Total resolved packages     |      670 |      514 |                 544 | **-126** |
| `keeppeek` normal+build     |      583 |      470 |                 510 |  **-73** |
| `keeppeek` normal+build+dev |      616 |      504 |                 534 |  **-82** |
| Duplicate crate names       |       55 |       23 |                  30 |  **-25** |
| Proc-macro crates           |       49 |       40 |                  40 |   **-9** |
| Build scripts               |       71 |       64 |                  63 |   **-8** |
| `*-sys` crates              |        6 |        5 |                   4 |   **-2** |

| Metric (Linux x86_64)       | Baseline | Wave 1+2 | Final (Post-Rebase) |   Delta |
| --------------------------- | -------: | -------: | ------------------: | ------: |
| Total resolved packages     |      626 |      497 |                 527 | **-99** |
| `keeppeek` normal+build     |      544 |      456 |                 496 | **-48** |
| `keeppeek` normal+build+dev |      573 |      487 |                 517 | **-56** |
| Duplicate crate names       |       44 |       22 |                  29 | **-15** |
| Proc-macro crates           |       45 |       38 |                  38 |  **-7** |
| Build scripts               |       72 |       64 |                  63 |  **-9** |
| `*-sys` crates              |        5 |        3 |                   2 |  **-3** |

Zero active `aws-lc-rs`, `aws-lc-sys`, `str0m-aws-lc-rs`, or `ring` dependencies remain across all targets and dependency kinds:

- `cargo tree --locked --target=all -e normal,build,dev -i aws-lc-rs`: `did not match any packages`
- `cargo tree --locked --target=all -e normal,build,dev -i aws-lc-sys`: `did not match any packages`
- `cargo tree --locked --target=all -e normal,build,dev -i str0m-aws-lc-rs`: `did not match any packages`
- `cargo tree --locked --target=all -e normal,build,dev -i ring`: `nothing to print`

`ring 0.17.14` appears only as an unactivated optional metadata entry of `rustls-webpki 0.103.16` in `Cargo.lock`.

### M2–M7: Build & Verification Timings

| Metric                                          |   Baseline |   Wave 1+2 | Final Post-Rebase (`1.98.1` O0) | Final Post-Rebase (`1.101.0` O0) | Speedup vs Baseline |
| ----------------------------------------------- | ---------: | ---------: | ------------------------------: | -------------------------------: | ------------------: |
| M2 cold dev `--bin keeppeek` wall (`--timings`) |   539.36 s |   223.21 s |                        220.45 s |                         189.03 s |   **2.45x / 2.85x** |
| M2 cold dev total CPU time                      | 3,153.45 s | 1,256.53 s |                      1,301.26 s |                       1,094.45 s |   **2.42x / 2.88x** |
| M2 compile units                                |        764 |        593 |                             635 |                              635 |            **-129** |
| M2 `keeppeek` lib compile                       |   222.49 s |    97.92 s |                         93.91 s |                          82.45 s |   **2.37x / 2.70x** |
| M2 `turso_core` compile (O0)                    |   215.28 s |          — |                         54.90 s |                          47.69 s |   **3.92x / 4.51x** |
| M4 cold release (`keeppeek`+`service`+`sup`)    |          — |   460.99 s |                        413.25 s |                                — |     **-47.74 s W3** |
| M4 `keeppeek-supervisor` release                |          — |    46.98 s |                         28.00 s |                                — |           **1.68x** |
| M7 UI build (`bun run build`, warm)             |    30.86 s |    11.32 s |                         10.41 s |                                — |           **2.96x** |

### M4 Release Binary Sizes

| Binary                    | Pre-Wave-3 (`aws-lc-sys`) | Final Post-Rebase |                  Delta |
| ------------------------- | ------------------------: | ----------------: | ---------------------: |
| `keeppeek.exe`            |              58,189,824 B |      58,747,904 B |                +558 KB |
| `keeppeek-service.exe`    |              18,696,704 B |       4,832,768 B | **-13.86 MB (-74.2%)** |
| `keeppeek-supervisor.exe` |               4,260,864 B |       3,212,288 B |  **-1.05 MB (-24.6%)** |

### M8: Rust Toolchain Comparison (`M2` cold dev, `turso_core` O1)

| Toolchain | `rustc` Build Date | M2 Wall (s) | Total CPU (s) | `keeppeek` lib (s) | vs `1.98.1` |
| --------- | ------------------ | ----------: | ------------: | -----------------: | ----------: |
| `1.98.1`  | `2026-09-01`       |    293.89 s |    1,784.73 s |           137.47 s |    baseline |
| `1.99.0`  | `2026-09-28`       |    221.20 s |    1,232.11 s |           101.92 s |  **-24.7%** |
| `1.100.0` | `2026-11-09`       |    210.82 s |    1,157.49 s |            99.16 s |  **-28.3%** |
| `1.101.0` | `2026-12-22`       |    204.54 s |    1,123.89 s |            95.44 s |  **-30.4%** |

Upgrading CI and developer toolchains from `1.98.1` to `1.101.0` cuts another ~30% off cold dev builds with zero code changes. This repo keeps `rust-version = "1.98"` for compatibility.

## Top-20 Compile Units Comparison (`M2`)

### Baseline (`539.36 s` wall, `3,153.45 s` CPU)

1. `aws-lc-sys` build-script (run): `224.80 s`
2. `keeppeek` lib: `222.49 s`
3. `turso_core`: `215.28 s`
4. `windows 0.62.2`: `109.75 s`
5. `str0m`: `93.48 s`
6. `onvif-xsd`: `79.19 s`
7. `moxcms`: `70.29 s`
8. `opus-rs`: `70.23 s`
9. `audio-transcode`: `58.03 s`
10. `image`: `47.92 s`
11. `regex-automata`: `41.90 s`
12. `dimpl`: `40.60 s`
13. `retina`: `33.95 s`
14. `turso_parser`: `31.04 s`
15. `jiff 1.0.1`: `28.28 s`
16. `pxfm`: `27.64 s`
17. `isapi`: `27.53 s`
18. `aac-lc`: `27.50 s`
19. `onvif`: `27.02 s`
20. `clap_builder`: `26.92 s`

### Final (`turso_core` O1, `253.93 s` wall, `1,384.23 s` CPU)

1. `keeppeek` lib: `125.30 s`
2. `turso_core` (O1): `101.14 s` (`49.37 s` at pure O0)
3. `windows 0.62.2`: `75.00 s`
4. `str0m`: `26.70 s`
5. `keeppeek-proto`: `24.71 s`
6. `opus-rs`: `23.36 s`
7. `audio-transcode`: `20.02 s`
8. `windows-sys 0.61.2`: `15.78 s`
9. `fearless_simd`: `14.86 s`
10. `aac-lc`: `13.71 s`
11. `tapo`: `13.06 s`
12. `windows-sys 0.101.0`: `12.82 s`
13. `rustls`: `11.96 s`
14. `isapi`: `11.56 s`
15. `keeppeek` bin: `11.50 s`
16. `onvif`: `11.46 s`
17. `regex-automata`: `11.17 s`
18. `mp4`: `11.16 s`
19. `syn 2.0.119`: `10.69 s`
20. `reo-proto`: `10.39 s`

Gone from the Top 20: `aws-lc-sys` (`224.80 s`), `onvif-xsd` (`79.19 s`), `moxcms` (`70.29 s`), `image` (`47.92 s`), `jiff 1.0.1` (`28.28 s`), `pxfm` (`27.64 s`), `devicemgmt` (`26.80 s`), `turso_parser` (`31.04 s`), `clap_builder` (`26.92 s`), and `dimpl` (`40.60 s`).

## Landed Commits by Wave

### Wave 0: Harness

- `d4d33df2`: Added `build-perf/bench.py`, `build-perf/JOURNAL.md`, and `.gitignore` rule for `build-perf/results/`.

### Wave 1: Turso, ONVIF, Toolchain, Build Script, JPEG & Tests

- `9f05f7dd` (`turso-slimmer`): Replaced crates.io `turso 0.8.4` with lean local `crates/turso` directly over `turso_core = "=0.8.4"` (features `14 -> 5`: `fs`, `json`, `pure-rust-crypto`, `time`, `uuid`). Eliminated `turso_sdk_kit`, `turso_sync_sdk_kit`, `turso_sync_engine`, `bindgen`, `clang-sys`, `simsimd`, `io-uring`, `env_logger`, `jiff 0.2`, `tracing-appender`, `nom 7`, `rustix 0.38`.
- `6c9d59ed`, `6f3f4035` (`onvif-slimmer`): Removed 45 of 47 ONVIF workspace crates (`70 -> 25` members, net `-92,885` LOC) and replaced `yaserde`/`yaserde_derive`/`xmltree`/`xml-rs` with bounded zero-proc-macro `quick-xml` modules in `crates/onvif/schema` and `crates/onvif/onvif`. ONVIF stack CPU dropped `212.80 s -> 11.72 s` (`-94.5%`).
- `5d816cbf` (`toolchain-build`): Set bundled `linker = "rust-lld"` on `x86_64-pc-windows-msvc` (link time `-32.8%`. `/STACK:2097152` and PDB verified).
- `136bc91d` (`toolchain-build`): Set `[profile.dev] opt-level = 0` (`-26.9%` total CPU. macOS CI and scripts set `CARGO_PROFILE_DEV_OPT_LEVEL=1`).
- `12f70bbe` (`toolchain-build`): Added SHA-256 caching in `build_support/build.rs` for UI inputs, `cameras.zip`, and `webrtc.proto`. Dropped `prost-build/format` and replaced `include_dir!` with a sorted `include_bytes!` table.
- `bf50a509` (`toolchain-build`): Replaced `image` in production code with `zune-jpeg` + `jpeg-encoder` + separable triangle filter. Removed `moxcms` and `pxfm` from normal builds.
- `603124be` (`toolchain-build`): Consolidated 41 `tests/*.rs` targets into `tests/integration/main.rs` (`43 -> 3` integration executables, keeping `tui_terminal` and `storage_pipeline` standalone for CI).

### Wave 2: Dependency Dedup, Crate Splitting, UI & CI

- `6fa1611e` (`ui-ci-perf`): Skipped redundant SSR CSS/sourcemap/preprocess work in `ui/vite.config.ts` and fixed SvelteKit 3 `$lib` alias warnings (`100/102` emitted files bit-identical).
- `42271d7d` (`ui-ci-perf`): Replaced `openh264-sys2` C++ build in `crates/test-frame` with a zero-dep pure-Rust H.264 Annex-B generator (`44.79 s -> 1.19 s`, `37.6x` faster, verified with `ffmpeg -v error`).
- `54fc9434` (`ui-ci-perf`): Shared prebuilt UI via `KEEPPEEK_PREBUILT_UI_DIR` and parallelized UI lane in `scripts/check_fast.py` (`~24.3 s -> 12.69 s` UI-only wall).
- `932ac4e0` (`ui-ci-perf`): Combined Windows release builds in `release.yml`, shared prebuilt UI across `ci.yml`, and split a cached `ui-builder` stage in `Dockerfile`.
- `6a7e7620` (`deps-dedup`): Replaced `tracing-layer-win-eventlog` with local `src/logging/eventlog.rs` on `windows 0.62.2`.
- `a2dff534` (`deps-dedup`): Unified `keeppeek-supervisor`, `retina`, and `test-camera` onto `windows 0.62.2` (dropped all 12 `windows*-0.101.0` crates).
- `f14c393a` (`deps-dedup`): Slimmed `rouille` onto `flate2`/`sha1`, dropped `postgres` dev-dep, and switched `[dependencies] zip` to `deflate-flate2`.
- `64fa354b` (`deps-dedup`): Slimmed `retina` off `jiff 1.0.1`, `mylog` (`jiff 0.2`), `derive_more`, and `http-auth`. Unified `h264-reader` onto `0.10.0`.
- `ba188245` (`deps-dedup`): Replaced `oauth2 5.0.0` with local zeroize-hardened `src/access/oauth2_pkce.rs`.
- `051485c2` (`deps-dedup`): Unified `reo-proto` onto `aes 0.8.4` and `xml 1.4.0`.
- `291e3c07` (`deps-dedup`): Patched `digest_auth` via local `crates/digest-auth` onto `md-5/sha2 0.11` and `rand 0.10`.
- `392bbbb3` (`crate-splitter`): Extracted standalone `crates/keeppeek-client`.
- `5a9a0102` (`crate-splitter`): Extracted `crates/keeppeek-proto` (13,354 generated `prost` lines + `prost-build`/`protoc-bin-vendored`).
- `57a4b618` (`crate-splitter`): Extracted `crates/keeppeek-event-forwarder` (4,005 LOC, isolates `mqtt-protocol-core`).
- `81af33d9`, `6b61756b`, `c237b145` (`crate-splitter`): Extracted `crates/keeppeek-tui` (1,527 LOC, isolates `ratatui`).

### Wave 3: Pure-Rust Cryptography (Zero `aws-lc-sys`, Zero `ring`) & Test Fixes

- `901cba2e`: Shared `recording_frame` module once in `tests/integration/main.rs` (fixed `clippy::duplicate-mod`).
- `a9a2850a` (`pure-crypto-core`): Switched `jsonwebtoken` to `features = ["rust_crypto"]`.
- `e16b916e` (`pure-crypto-core`): Replaced `aws-lc-rs` Ed25519 in `keeppeek-supervisor` with `ed25519-dalek 3.0.0`.
- `2a41deb4` (`pure-crypto-core`): Replaced `aws-lc-rs` in `notifications` (`ed25519-dalek`, `sha2`) and `homekit` (`rand::rngs::SysRng`).
- `b63e2795` (`pure-crypto-core`): Migrated `hap-video` to pure-Rust HKDF-SHA512, `chacha20poly1305 0.11.0`, `ed25519-dalek 3.0.0`, `x25519-dalek 3.0.0`, `aes 0.8.4` CTR, and `hmac 0.13`/`sha1 0.11`.
- `1af6ae93` (`pure-crypto-core`): Dropped `str0m-aws-lc-rs` and made `macos-test-aws-crypto` a no-op alias using `str0m-apple-crypto`.
- `d36b573c`, `35db6347` (`pure-crypto-core`): Dropped direct `aws-lc-rs` dependency and sorted imports.
- `eefe6956` (`pure-crypto-tls`): Replaced `aws-lc-rs` AES-128-CBC in `tapo` and `test-tapo` with pure-Rust `aes 0.8.4` + constant-time PKCS#7.
- `43bf40be` (`pure-crypto-tls`): Switched `rustls` to `rustls-rustcrypto-azul 0.1.5` (`custom-provider`, zero C deps) and replaced Tapo's legacy RSA-1024 TLS 1.2 verifier with `rsa 0.10.0`.
- `e98bf439` (`pure-crypto-tls`): Switched `rcgen` everywhere to `default-features = false, features = ["pem"]` with shared pure-Rust `P256CertKey` in `crates/test-tapo/src/cert.rs`.
- `bdf5ac6e`: Removed `aws-lc-rs` from `[workspace.dependencies]`.
- `7b622d33`: Added dynamic free-port probing in `src/camera_ingest/tests.rs` (avoids host TCP port `45000..47000` collisions).

### Wave 4: Post-Rebase Follow-Ups & Review Hardening (on `origin/main` `e8a1cfc8`)

- `9d4dbd3b`: Squashed Waves 0-3 onto final `origin/main` (`e8a1cfc8`). Migrated `src/notifications/cloud_e2ee.rs` onto pure-Rust `x25519-dalek`, `hkdf`, `sha2`, `aes-gcm`, `SysRng`, and `crate::storage::events::jpeg`. Switched `[build-dependencies] zip` to `deflate-flate2-zlib-rs` (zero `zopfli`).
- `726785cc`: Removed redundant `svelte-kit sync` before `vite build` in `ui/package.json`. Changed `commit_fault` `ARMED` in `src/server/state_store.rs` to a `Vec` with `swap_remove`. Dropped `[profile.dev.package.turso_core] opt-level = 1` for pure dev O0.
- `746a7b3b`: Extracted `crates/keeppeek-media-core` and `crates/keeppeek-webrtc` (isolates `str0m`, target features, and macOS `str0m-apple-crypto`).
- `0bf33828`: Split inline `mod tests` from `src/server.rs` (`31,256 -> 16,358` lines) into `src/server/tests.rs` (`14,897` lines, all 172 `#[test]` functions kept verbatim).
- `fb8fcf69`: Resolved Rust `1.101.0` Clippy lints in `crates/retina/src/client/auth.rs` and `crates/onvif/onvif/tests/event_auth.rs`.
- Review hardening (Part 1): Exposed `keeppeek::webrtc::default_crypto_provider()` for macOS tests and benches. Fixed `crates/turso` dangling transaction handling across `prepare_cached` and cloned `Connection`.
- Review hardening (Part 2): Hardened `crates/digest-auth` with `char_indices`, bounds, CRLF rejection, case-insensitive scheme parsing, and checked `nc`. Hardened `crates/tapo/src/tls.rs` by removing TLS 1.2 ChaCha20-Poly1305, checking X25519 zero secrets via `OnceLock`, and supporting `RSA_PKCS1_SHA1` and `RSA_PKCS1_SHA384`.
- Review hardening (Part 3): Added `schemas/` to UI cache inputs and set `CARGO_PROFILE_DEV_OPT_LEVEL=1` on macOS CI and scripts. Reused `KEEPPEEK_PREBUILT_UI_DIR` in `doctest` and Windows PR tests.
- Review hardening (Part 4): Removed the ad-hoc tracing subscriber in `tapo_controls.rs`. Added `commit_fault::Guard`, zeroized `encode_client_secret_basic`, and moved UTF-16 truncation with NUL replacement into `report_event`. Updated stale `--test` docs and fixed Ruff and STE100 issues.

## Findings, Completed Follow-Ups & Tradeoffs

1. **`rust-lld` vs `-C linker-features=+lld`**: On `rustc 1.98.1`, `-C linker-features=+lld` still requires `-Z unstable-options`. Using `linker = "rust-lld"` in `.cargo/config.toml` works on stable and cut link time by 32.8%.
2. **`str0m-rust-crypto` skipped**: `str0m` pins `dimpl 0.9.0`, whose `rcgen` feature pulls `aws-lc-rs` back in. Re-evaluate after `str0m` upgrades past `dimpl 0.10.0`.
3. **`turso_core` upstream bloat**: Do not fork `turso_core` locally (high maintenance cost). Upstream `turso_core 0.8.4` unconditionally compiles `icu_collator`/`icu_locale`, `aes`/`aes-gcm`/`aegis`/`softaes`, `roaring`, `bigdecimal`, `miette`, `aristo`, and `fastbloom` even with `encryption` disabled.
4. **`turso_core` O0 vs O1 qualification tradeoff**: Pure dev O0 saves ~55.8 s cold dev wall and ~246.4 s CPU. It passes all 22/22 `state_store_durable` tests and `#707` rate-limit tests. `value_quota_rejects_without_mutation_and_recovers_after_delete` takes `206.99-237.05 s` at O0 vs `112.82 s` at O1. That stays inside CI's 30-minute durable-state timeout.
5. **Completed follow-ups**: All follow-ups are complete. This covers `keeppeek-media-core`, `keeppeek-webrtc`, `[build-dependencies] zip`, `ui/package.json` sync removal, `src/server/tests.rs` split, `commit_fault::Guard`, and macOS `CARGO_PROFILE_DEV_OPT_LEVEL=1`.
6. **Future follow-up**: Upgrading CI and developer toolchains from `1.98.1` to `1.101.0` saves another ~14% cold dev wall (`220.45 s -> 189.03 s`) with zero code changes.
