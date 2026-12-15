# Agent Skills

All repository and bundled KeepPeek agent skills live in one directory: `.agents/skills/`.

## Development skills

- `tiger-style`: Safety-first engineering discipline (excluding TigerBeetle's static-allocation
  policy).
- `ponytail`: Minimal-diff, stdlib-first, YAGNI discipline (vendored from
  [DietrichGebert/ponytail](https://github.com/DietrichGebert/ponytail), MIT).
- `asd-ste100`: Simplified Technical English discipline for documentation, user-facing messages, and
  code comments (adapted from
  [danyuchn/asd-ste100-skill](https://github.com/danyuchn/asd-ste100-skill), MIT).

## KeepPeek operational and repository skills

- `keeppeek-mcp`: Bundled into the `keeppeek` binary (`keeppeek mcp skill`), container image, and
  release packages for AI assistants operating KeepPeek over MCP.
- `keeppeek-camera-debug`: Bundled into the `keeppeek` binary (`keeppeek mcp skill camera-debug`),
  container image, and release packages for camera protocol debugging and offline replay.
- `keeppeek-camera-setup`: Discover, authenticate, test, and configure IP cameras locally.
- `keeppeek-configuration`: Inspect, validate, and extend `config.toml` and `secrets.toml`.
- `keeppeek-file-bug`: Investigate, draft, and file reproducible KeepPeek GitHub bug issues.
- `setup-repo`: Install, repair, and verify KeepPeek developer prerequisites.
