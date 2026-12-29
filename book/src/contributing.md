# Contributing

Follow these scope rules, repository policies (`AGENTS.md`), local validation scripts (`scripts/fix.*`, `scripts/check-fast.*`, `scripts/check.*`), AI-contribution standards, and pull-request steps for every contribution. Read [Users and design choices](./users-and-design-choices.md) before proposing scope changes. File defects through [Reporting bugs](./reporting-bugs.md), and use [GitHub Discussions](https://github.com/xnorpx/keeppeek/discussions) for questions or feature proposals. Join the [KeepPeek Discord](https://discord.gg/sNxh3qJweK) for community and development chat.

## Scope boundaries and high-fit work

KeepPeek guards its core feature set strictly. A completed implementation alone does not justify expanding scope. Open a [GitHub Discussion](https://github.com/xnorpx/keeppeek/discussions) **before** implementing any change to product scope, the public API, storage format, platform contract, or maintenance surface.

Maintainers evaluate feature proposals against five questions:

1. Does this belong in a focused recorder and WebRTC media gateway?
2. Can an independent external service provide it over the MIT-licensed public API instead?
3. Which documented users need it, and does it degrade another user's core workflow?
4. What permanent maintenance, security, storage, resource, compatibility, and licensing cost does it add?
5. Can tests cover it deterministically without depending on one private device, account, or cloud service?

### Contributions that fit well

- **Bug fixes, diagnostics, tests, and docs:** High-signal fixes with deterministic regression coverage that preserve existing boundaries.
- **Camera protocols & RTSP interoperability:** Submit narrow parser, transport, or adapter fixes with model, firmware, and transport details. Include a sanitized repro and a deterministic fixture or fake-camera test. Never weaken rules globally for one camera quirk, and never submit secrets, URLs, or private captures. When recording changes, test real-device main/sub frames, keyframes, MP4 finalization, and independent decode.
- **Protected `api/` contract:** `api/` (OpenAPI, protobuf schemas, protocol docs, generated contract sources) is **read-only by default**. Contract changes require explicit approval for the task, must stay within approved scope, preserve unrelated contracts, and sync docs, bindings, and tests. Build new detectors, transcoders, and bridges outside core first.

## Repository policies and tooling

Follow [`AGENTS.md`](https://github.com/xnorpx/keeppeek/blob/main/AGENTS.md) and these guidelines for every contribution:

| Area                  | Requirement                                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Rust**              | Stable Rust, `cargo-nextest`, `cargo-machete`, public crates.io only (`.cargo/config.toml`). Follow [Pragmatic Rust Guidelines](https://github.com/xnorpx/keeppeek/blob/main/.github/instructions/rust_pragmatic_guidelines.md).                                                                                                                                                                                       |
| **Frontend (`ui/`)**  | **Bun only** (pinned `1.4.5` in `ui/.bun-version`), public npm registry only (`.npmrc`, `ui/bunfig.toml`), `bun install --no-save`, **no npm/pnpm/Yarn lockfiles**, and no committed JS lockfiles. Follow [Pragmatic Svelte 5 Guidelines](https://github.com/xnorpx/keeppeek/blob/main/.github/instructions/svelte5_pragmatic_guidelines.md).                                                                          |
| **Python**            | **Python `3.12`** (`examples/object_detection_service/.python-version`). **Never create or use a virtual environment (`.venv`)**. Install `examples/object_detection_service/requirements.txt` directly into the resolved Python 3.12 interpreter (falling back to `--break-system-packages`). Keep requirements unpinned and fix upstream lint/type breaks instead. Override with absolute `KEEPPEEK_PYTHON`.         |
| **Configuration**     | Store settings in `config.toml` and private strings in `secrets.toml` (`{secret:KEY}`, `{secret:KEY\|url}`). Never add separate settings files. Keep [Configuration reference](./configuration-reference.md) synchronized.                                                                                                                                                                                             |
| **Engineering style** | Follow [TigerStyle](https://github.com/xnorpx/keeppeek/blob/main/.agents/skills/tiger-style/SKILL.md) (excluding static allocation), [Ponytail](https://github.com/xnorpx/keeppeek/blob/main/.agents/skills/ponytail/SKILL.md) minimal-diff discipline, and [ASD-STE100](https://github.com/xnorpx/keeppeek/blob/main/.agents/skills/asd-ste100/SKILL.md) for docs and comments. Comment only non-obvious constraints. |

## Formatting, validation, and CI gates

Run the narrowest relevant test while coding, then pass the fast local check before requesting review:

| Goal                                  | macOS / Linux                                                                                                                                                                                | Windows (PowerShell / cmd)                                        |
| ------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| **Auto-format & refresh Python deps** | `./scripts/fix.sh`                                                                                                                                                                           | `.\scripts\fix.bat`                                               |
| **Fast local check**                  | `./scripts/check-fast.sh`                                                                                                                                                                    | `.\scripts\check-fast.bat`                                        |
| **Canonical full check**              | `./scripts/check.sh`                                                                                                                                                                         | `.\scripts\check.bat`                                             |
| **Full check + slow Rust tests**      | `KEEPPEEK_RUN_SLOW_TESTS=1 ./scripts/check.sh`                                                                                                                                               | `$env:KEEPPEEK_RUN_SLOW_TESTS = '1'; .\scripts\check.bat`         |
| **Docs, mdBook, and Wiki checks**     | `bun run --cwd ui format:markdown:check && mdbook build book && bun run --cwd ui wiki:typecheck && bun run --cwd ui wiki:test && bun run --cwd ui wiki:check && bun run --cwd ui wiki:build` | Same commands (requires `mdbook` and `mdbook-mermaid` on `PATH`). |

Both `scripts/check.sh` (`scripts/check.bat`) and `scripts/check-fast.sh` (`scripts/check-fast.bat`, backed by [`scripts/check_fast.py`](https://github.com/xnorpx/keeppeek/blob/main/scripts/check_fast.py)) run [`scripts/godzilla.py`](https://github.com/xnorpx/keeppeek/blob/main/scripts/godzilla.py) to reject `tokio`, `async`, and `ffmpeg` in Rust crates.

Full `scripts/check.sh` / `scripts/check.bat` also runs:

- Rust workspace build, `cargo nextest` (`--features macos-test-aws-crypto` on macOS), `cargo clippy --all --all-targets -- -D warnings`, and `cargo machete`
- Formatting checks: `cargo fmt --check`, `taplo fmt --check`, and Python `black --check`
- UI suites in `ui/`: `bun run quality:check`, `bun run test:e2e`, and `bun run perf:playback:run`

`scripts/fix.sh` / `scripts/fix.bat` upgrades Python requirements, formats Rust, TOML, Python, Markdown, and UI files, and runs `lint:fix`. Document any test you could not run locally in your PR.

### CI workflow coverage

| Workflow                  | Trigger                                    | What runs                                                                                                                                                                                                                                                           |
| ------------------------- | ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **`CI` (PR / merge)**     | Pull requests & merge groups               | Path-filtered Format, Book (mdBook, Mermaid, Wiki), Clippy, `cargo-machete`, doctests, and Python object-detection integration. Also runs sharded Linux `nextest`, single-runner Windows build + service/NSIS + targeted Rust tests, UI unit/E2E, and HA Container. |
| **`CI` (push to `main`)** | Push to `main`                             | Full Rust core and durable-state suites across Linux, macOS, and Windows, macOS UI/Python checks, plus signed x64 and ARM64 Windows release artifacts.                                                                                                              |
| **`CodeQL`**              | PRs to `main`, push, merge group, weekly   | Actions, JavaScript/TypeScript, Python, and Rust static analysis.                                                                                                                                                                                                   |
| **`Main`**                | After `CI` succeeds on `main`, hourly cron | Opt-in slow Rust tests, Rust coverage (`cargo-llvm-cov`), Linux ARM64 and Windows x64/ARM64 suites, NSIS installer lifecycle, post-merge and nightly single-runner macOS E2E, and Windows E2E shards.                                                               |

## AI-assisted contributions

Contributors may use AI tools under the same review bar as handwritten code. Responsibility never transfers to the model. The submitter is the PR's first reviewer and must:

- Inspect, understand, and explain every changed line, including tests and configuration.
- Check API, security, resource, failure, and compatibility assumptions directly against the repository.
- Delete invented behavior, unnecessary abstractions, unrelated cleanup, and filler commentary.
- Run local checks and investigate failures instead of asking reviewers to debug raw model output.

"The AI wrote it" is not an acceptable design rationale. If you cannot defend control flow, ownership, protocol behavior, or tests, the PR is not ready.

## Pull request workflow and review cadence

Use [`.github/pull_request_template.md`](https://github.com/xnorpx/keeppeek/blob/main/.github/pull_request_template.md) for every PR and complete all sections before requesting review:

1. **Summary:** Describe the user-visible outcome and link the feature Discussion or reproducible bug issue.
2. **Acceptance criteria verification:** Include one row per criterion with observable outcome, verification method, and observed result.
3. **Performance evidence:** Provide reproducible before/after numbers (baseline, environment, workload, command, runs, median/p95), or write `Performance: N/A` explaining which paths cannot change.
4. **Validation & Review evidence:** Report fast local or full CI checks, slow tests, and focused tests. Include sanitized artifacts or CI links with zero secrets or private media.

Scope each PR to one coherent behavioral change with regression tests and synced docs. Omit unrelated formatting or refactors. Open a Draft PR for early feedback once maintainers agree on scope.

**Review cadence:** Maintainers review pull requests on **Sundays**. If a Sunday window passes without review, leave one short, polite ping on the existing PR. Do not open duplicate PRs or Discussions.

## Book, Wiki, and Paper design evidence

- **Single Markdown source:** Edit documentation in `book/src/` (`SUMMARY.md` controls navigation) and selected `docs/` files via PR. Never edit the [GitHub Wiki](https://github.com/xnorpx/keeppeek/wiki) directly. CI generates both the Wiki and the [mdBook site](https://xnorpx.github.io/keeppeek/) from repository Markdown (see [`docs/wiki-publishing.md`](https://github.com/xnorpx/keeppeek/blob/main/docs/wiki-publishing.md)). Update [Feature guide and navigation](./feature-guide.md) when adding or moving screens, and check live handlers before documenting a feature as available.
- **Paper design references:** Versioned UI specs live under [`ui/design/paper/`](https://github.com/xnorpx/keeppeek/tree/main/ui/design/paper). `keeppeek-nvr-alpha` is the active NVR reference. `keeppeek-nvr-v34` stays the historical input for the visual harness and Linux Loki baselines. A Paper export records design intent, not an approved baseline or working behavior. Keep unavailable, loading, denied, empty, and error states explicit.

## Licensing

Maintainers accept contributions under the license of the modified area. See [Open source and licensing](./open-source-and-licensing.md#licensing-model). Submit only work you have the right to contribute under that license, including fixtures, generated files, and AI-assisted output.
