# Automatic updates and security

Supervised KeepPeek installations (`keeppeek-service.exe` on Windows and `keeppeek-supervisor` on Linux and macOS) check, stage, and apply signed updates automatically. Updates use immutable A/B executable slots. Automatic installation stays off by default (`[updates].mode = "notify"`).

> **Security guidance:** Automatic updates trade manual review for convenience. **If you want to avoid supply-chain attacks, compromised build systems, or unattended code execution on your host, set updates to Manual (`mode = "manual"`). Check and install every release yourself.**

## Update policies

Administrators configure updates in **Settings → System & updates** or under `[updates]` in `config.toml`. Policy changes save to `config.toml` and reload live without restarting recordings.

| Policy               | `[updates]` configuration              | Behavior                                                                                       | Best for                                                                                   |
| -------------------- | -------------------------------------- | ---------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| **Manual**           | `mode = "manual"`                      | Disables all background update checks and downloads. Zero update network traffic.              | High-security hosts and operators who want full manual review before running new binaries. |
| **Notify (default)** | `mode = "notify"`                      | Checks periodically and reports available updates in **About**. Never installs automatically.  | Operators who want visibility into new builds while keeping manual control over timing.    |
| **Releases**         | `channel = "release"`, `mode = "auto"` | Automatically downloads, checks, and applies signed SemVer releases on the current major line. | Production hosts that want unattended security and bug-fix updates with lower churn.       |
| **Master builds**    | `channel = "main"`, `mode = "auto"`    | Automatically downloads, checks, and applies rolling signed `master` CI builds.                | Testing environments and early adopters who accept higher risk and churn for quick fixes.  |

## How automatic updates work

When supervised and enabled (`mode = "auto"`):

1. **Scheduled polling:** The supervisor waits `30 s` after startup. It then checks GitHub Releases every `5 minutes` on the `main` channel and every `1 hour` on the `release` channel using conditional `ETag` requests.
2. **Immutable A/B staging:** Compatible binaries download into a new content-addressed slot under `<config_dir>/supervisor/versions/<slot_id>/keeppeek[.exe]` without overwriting the running executable.
3. **Readiness, probation, and rollback:** On swap, the supervisor enforces a `30 s` readiness probe and a `5 s` probation window. If a new slot fails to start or crashes 3 times, the supervisor quarantines it and rolls back to the previous slot.
4. **Fresh-installer gate:** KeepPeek refuses unattended in-place swaps when `runner_protocol_version` increases or `min_supervisor_version` exceeds the installed supervisor. It also blocks swaps for an irreversible storage schema change or a major version boundary (`>= 1.0.0`). **About** shows **Installer required** with the official download link.

### Checking the running version and update status

- **Web UI:** Open **Settings → System & updates → About** to view the running version, build channel, commit SHA, and build sequence. It also shows the active supervisor slot, last check timestamp, and update state.
- **CLI:** Run `keeppeek-supervisor status --root <config_dir>/supervisor`.
- **MCP:** Call `get_server_health` and inspect `system.supervisor`.

## Built-in security controls

The supervisor enforces defense-in-depth checks before staging or executing any update:

- **Pinned Ed25519 Manifest v2 signature:** Every update requires a domain-separated Ed25519 signature (`keeppeek.release-manifest.v2`, checked with `aws-lc-rs`). The manifest binds channel, component, version, `build_seq`, commit SHA, platform, binary name, exact byte size, SHA-256 digest, schema compatibility, and validity window (`<= 365` days). KeepPeek rechecks both the manifest signature and binary SHA-256 before every start, not only at download time.
- **Channel key isolation:** Release builds (`keeppeek-release-2026`) and `master` CI builds (`keeppeek-main-2026`) use separate compiled-in public keys. A `main` signing key cannot sign a `release` update.
- **Unsigned execution disabled by default:** `keeppeek-service.exe` runs with `allow_local = false` and `allow_unsigned_main = false`. Unsigned developer flags never persist in `config.toml`.
- **Strict HTTPS download transport:** Downloads require HTTPS on port `443` using the host OS TLS verifier (`NativeTls` / `PlatformVerifier`). Automatic redirects stay disabled. Up to `3` redirect hops pass manual checks against a fixed GitHub host allowlist (`api.github.com`, `github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com`) with strict byte-size and `Content-Length` enforcement.
- **Anti-downgrade protection:** The supervisor persists a monotonic floor (`release_floor` / `main_floor`). An attacker cannot replay an older signed build with known vulnerabilities.
- **Fail-closed filesystem ACL checks:** Before starting binaries, the supervisor rejects symbolic links and Windows reparse points. It checks that unprivileged local users cannot write to `<config_dir>/supervisor` (`0700` owner-only on Unix, and owner/`SYSTEM`/Administrators-only DACL on Windows).

## Security risks and trade-offs

Even with cryptographic signatures and transport hardening, automatic updates expand your trust boundary. Review these risks before enabling `mode = "auto"`:

- **Upstream or CI compromise (highest risk on `Master builds`):**
  - Automatic updates trust whoever controls the signing key for your selected channel.
  - CI builds and signs `Master builds` (`channel = "main"`) continuously, so the `main` signing key must exist online in GitHub Actions. If an attacker compromises the GitHub repository, `master` branch, or CI signing secret, a signed `main` binary installs within minutes without human review.
  - `Releases` (`channel = "release"`) reduces this exposure with an isolated release signing key and deliberate release cuts. It still runs new releases unattended once signed.
- **Unattended regressions:** On `Master builds`, a bug that survives the `30 s` readiness check and `5 s` probation window stays active until a later fix or manual rollback.
- **Elevated host privilege:** On Windows, `KeepPeekService` runs under `LocalSystem`. Any binary accepted by the updater runs with full machine privileges.
- **Path-based host firewalls:** Each applied slot runs from a new versioned path (`<config_dir>/supervisor/versions/<slot_id>/keeppeek.exe`). On Windows, configure the upgrade-safe `Private` profile rules (`NotifyOnListen False` and `Program: Any` TCP/UDP rules) in [Windows Defender Firewall](./battery-cameras-and-push-ingest.md#windows-defender-firewall-including-supervised-upgrades-and-routed-vlans). This prevents Windows from auto-blocking inbound camera ingest or WebRTC traffic after an update.

## When to update manually instead

Choose **Manual** (`mode = "manual"`) whenever:

- Your host runs on a sensitive network or under high privileges (such as Windows `LocalSystem`) and you want zero unattended binary downloads.
- You want to inspect release notes, commit history, and community feedback before upgrading.
- You require explicit change windows so recordings never restart unexpectedly.

To disable automatic updates in `config.toml`:

```toml
[updates]
mode = "manual"
```

When updating manually, download the release from [GitHub Releases](https://github.com/xnorpx/keeppeek/releases). Check its `.sha256` checksum (and Authenticode or notarized signature where published), and follow [Upgrades and migrations](./upgrades-and-migrations.md).
