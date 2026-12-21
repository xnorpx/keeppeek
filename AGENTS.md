# Repository Agent Instructions

## Agent Skills

All repository and bundled KeepPeek skills live in `.agents/skills/`:

- **Development skills**: [TigerStyle](.agents/skills/tiger-style/SKILL.md),
  [Ponytail](.agents/skills/ponytail/SKILL.md), and
  [ASD-STE100](.agents/skills/asd-ste100/SKILL.md).
- **KeepPeek operational and repository skills**:
  [`keeppeek-mcp`](.agents/skills/keeppeek-mcp/SKILL.md),
  [`keeppeek-camera-debug`](.agents/skills/keeppeek-camera-debug/SKILL.md),
  [`keeppeek-camera-setup`](.agents/skills/keeppeek-camera-setup/SKILL.md),
  [`keeppeek-configuration`](.agents/skills/keeppeek-configuration/SKILL.md),
  [`keeppeek-file-bug`](.agents/skills/keeppeek-file-bug/SKILL.md),
  [`frigate-to-keeppeek-migration`](.agents/skills/frigate-to-keeppeek-migration/SKILL.md), and
  [`setup-repo`](.agents/skills/setup-repo/SKILL.md).

Repository instructions take precedence when they differ from a skill.

## TigerStyle

For production architecture, implementation, debugging, tests, security, performance, and code
review, read and follow [the TigerStyle skill](.agents/skills/tiger-style/SKILL.md). Apply its
safety-first priority, bounded-work rules, invariant checks, and explicit failure handling.

TigerBeetle's static-allocation policy is explicitly excluded. Follow KeepPeek's language-specific
memory and performance rules instead.

## Ponytail

For every coding task in this repository, read and apply
[the ponytail skill](.agents/skills/ponytail/SKILL.md) at full intensity alongside TigerStyle: reuse
before writing, stdlib before dependencies, smallest correct diff, root-cause fixes. Mark deliberate
simplifications with a `ponytail:` ceiling comment. Repository quality bars win on conflict:
committed tests, verification gates, docs sync, and security/accessibility requirements still apply
in full.

## ASD-STE100

For documentation (`book/`, `docs/`, `README.md`), user-facing messages, agent instructions, and
code comments, read and apply [the ASD-STE100 skill](.agents/skills/asd-ste100/SKILL.md). Write
short, direct, active-voice sentences with one idea per sentence, simple tenses, consistent
terminology, and no semicolons, filler, or marketing adjectives. For code comments, delete comments
that restate code, avoid decorative separators or section banners, and explain only non-obvious
constraints without overexplaining. Keep technical identifiers, `ponytail:` ceiling notes, safety
conditions, and uncertainty hedges exact.

## Pragmatic Rust Guidelines

For every Rust implementation, refactor, review, test, or API design task in this repository, read
and follow [the Pragmatic Rust Guidelines](.github/instructions/rust_pragmatic_guidelines.md).

Treat every applicable `M-*` guideline as a repository requirement. If a guideline conflicts with
existing repository behavior or an explicit user request, identify the conflict before changing
behavior.

## Pragmatic Svelte 5 Guidelines

For every Svelte, SvelteKit, or frontend TypeScript implementation, refactor, review, test, or API
design task under `ui/`, read and follow
[the Pragmatic Svelte 5 Guidelines](.github/instructions/svelte5_pragmatic_guidelines.md).

Treat every applicable Svelte `M-*` guideline as a repository requirement. Prefer modern Svelte 5
runes, snippets, callback props, and SvelteKit patterns over legacy Svelte APIs. If a guideline
conflicts with generated third-party component code, existing behavior, or an explicit user request,
identify the conflict before changing behavior.

After any code, config, or UI change, always run only the fast validation script from the repository
root locally:

- macOS or Linux: `./scripts/check-fast.sh`
- Windows: `.\scripts\check-fast.bat`

Do not run full `./scripts/check.sh` or `.\scripts\check.bat` locally unless the user explicitly
requests the full CI suite (CI uses the full checks). Individual commands may be used while
diagnosing failures, but the platform fast-check script must pass before completion.

## Package Registries

- Use Bun as the only package manager and script runner under `ui/`; do not create npm, pnpm, or
  Yarn lockfiles.
- Do not commit JavaScript lockfiles. Install with `--no-save` and keep direct dependency versions
  exact where reproducibility matters.
- Resolve JavaScript packages only from the public npm registry configured in `.npmrc` and
  `ui/bunfig.toml`.
- Resolve Rust packages only from public crates.io using the repository `.cargo/config.toml`.
- Do not replace either public registry with a private mirror or proxy.

## Configuration State

- Keep settings in the existing application configuration file, named `config.toml` by default. Do
  not introduce separate settings files for layouts, permissions, or other features.
- Keep reusable private strings in the existing companion `secrets.toml`; preserve supported
  `{secret:KEY}` and `{secret:KEY|url}` references instead of writing resolved values into settings.
- For configuration work, follow
  [the KeepPeek configuration skill](.agents/skills/keeppeek-configuration/SKILL.md). Keep
  [the configuration reference](book/src/configuration-reference.md) synchronized with supported
  sections, serialized fields, defaults, limits, and secret-reference behavior.

## Python Environment

- Never create, activate, or rely on a Python virtual environment. Do not run `python -m venv`,
  `uv venv`, or `virtualenv`, and do not add `.venv` handling to any script or document.
- Install `examples/object_detection_service/requirements.txt` directly into the Python 3.12
  interpreter that `scripts/fix` and `scripts/check` resolve, falling back to
  `--break-system-packages` on externally managed interpreters.
- Do not pin versions in `examples/object_detection_service/requirements.txt`. The example tracks
  the newest releases on purpose so upstream breakage surfaces immediately instead of accumulating.
- `scripts/fix` upgrades every requirement on each run, matching what CI resolves. When a new Black,
  `ruff`, or `mypy` release fails the build, fix the code it broke; do not add a pin to silence it.
- Point `KEEPPEEK_PYTHON` at an absolute interpreter path when the default resolution is wrong;
  never point it at a virtual environment.

## Protected API Contract

- Treat `api/`, including schemas, protocol documentation, and generated contract sources, as
  read-only by default.
- API changes are allowed with explicit user approval for the current task. Keep changes within the
  approved files and contract scope, and preserve unrelated API and protobuf contracts.
- If a required API change is not covered by approval, explain the proposed change and why it is
  needed, then ask the user for approval before editing. Do not bypass the approval requirement with
  an undocumented endpoint or unrelated command payload.
- Once approval is given, proceed within that scope without asking again. Keep affected
  documentation, generated bindings, and contract tests synchronized; ask before expanding the
  approved scope.

## Code Style

- Do not write comments that restate what the code already says.
- Do not use decorative separators or section headers in comments.
- Add comments only when they explain a non-obvious reason or constraint.
- Use doc comments on public API items when they add context beyond the signature.
- Apply [ASD-STE100](.agents/skills/asd-ste100/SKILL.md) in comments and doc comments: keep them
  short, direct, active-voice, and free of overexplaining.
