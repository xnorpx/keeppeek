# Reporting bugs

Inspect live logs, export scrubbed diagnostics bundles, use Administrator in-app bug reporting, and file reproducible defects with [`.github/ISSUE_TEMPLATE/bug.yml`](https://github.com/xnorpx/keeppeek/blob/main/.github/ISSUE_TEMPLATE/bug.yml). GitHub Issues track reproducible KeepPeek defects only. Use the channels below for setup help, feature proposals, and security vulnerabilities.

## Choose the right channel

| Need                                           | Destination                                                                           |
| ---------------------------------------------- | ------------------------------------------------------------------------------------- |
| Existing KeepPeek behavior reproducibly fails  | [Bug report](https://github.com/xnorpx/keeppeek/issues/new?template=bug.yml)          |
| Setup help, troubleshooting, or usage guidance | [Q&A](https://github.com/xnorpx/keeppeek/discussions/categories/q-a)                  |
| Live community chat and camera troubleshooting | [KeepPeek Discord](https://discord.gg/sNxh3qJweK)                                     |
| New behavior or a feature proposal             | [Suggestions](https://github.com/xnorpx/keeppeek/discussions/categories/suggestions)  |
| A security vulnerability                       | [Private security report](https://github.com/xnorpx/keeppeek/security/advisories/new) |

Search open and closed Issues before filing so evidence stays in one report. Maintainers may close duplicate, support, feature, or under-documented reports or mark them `needs more info`.

## Inspect logs and download diagnostics (`/settings/logs`)

Open **Settings → Diagnostics → View logs** or **Settings → Logs & diagnostics → Open logs** (`/settings/logs`). You can inspect live **Server** (`LoggingCommand.subscribe_logs`) and **Browser / Svelte** logs, update the **Server capture filter**, pause or clear the view, or export redacted JSONL.

Right after reproducing a defect, select **Download diagnostics** in **Settings → Logs & diagnostics** or on `/settings/logs`. KeepPeek builds `keeppeek-diagnostics-*.json.gz` from WebRTC `LoggingCommand.get_snapshot` (bounded server log buffer with a per-process `generation` epoch), browser logs, health, runtime config, metrics, and collection metadata.

The manifest marks `privacy: scrubbed`, but automated scrubbing can miss private data. Always inspect the bundle before sharing. If KeepPeek cannot generate a bundle, state the exact reason on the issue.

## In-app bug reporting (Administrators)

Administrators can start a bounded capture session from **Settings** (`/settings`) or **Settings → Logs** (`/settings/logs`) via **Report a bug**:

1. Review what KeepPeek collects and choose **Collect logs only** or **Record screen**. Screen capture calls `getDisplayMedia({ video: true, audio: false })` and never requests a webcam, microphone, system audio, or tab audio.
2. Reproduce the defect normally inside KeepPeek. A persistent status bar shows elapsed time, recorded bytes, **Stop**, and **Cancel**. Capture stops automatically at **5 minutes** or **100 MiB** of screen media.
3. Review the scrubbed issue text, log counts, UTC window, artifact sizes, retention window, and private video preview. Check evidence warnings (active filters, buffer eviction, stream gaps, or restarts detected via `LogSnapshotResult.generation`). You can exclude or discard the screen recording before sharing.
4. Confirm once more to submit when `[reporting]` exists in `config.toml`, or download the diagnostics package, optional screen recording, and notes locally. Local download stays available when `[reporting]` is absent or remote submission fails.

### Recorder reporting commands and bounds

Configure `[reporting]` in `config.toml` with a canonical HTTPS `origin`, optional `credential = "{secret:KEY}"` in `secrets.toml`, and `retention_days` `1..=30` (default `7`). The recorder then exposes three Administrator-only actions under WebRTC `ReportingCommand`:

| Action                          | Purpose & bounds                                                                                                                                                                                                                                                                                                                             |
| ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ReportingCommand.get_status`   | Returns `{ configured, origin?, retention_days? }` without credentials or secret references (`{ configured: false }` when `[reporting]` is absent).                                                                                                                                                                                          |
| `ReportingCommand.issue_grant`  | Accepts `<= 128 KiB` `{ idempotencyKey, manifest }` (max 4 in-flight) and rejects invalid v1 manifests. Resolves `{secret:KEY}` locally, calls `POST {origin}/v1/reports` over verified HTTPS (no redirects, 10s timeout), registers the 5-minute grant for log redaction, audits `bug_report_submit`, and returns `{ id, grant, expires }`. |
| `ReportingCommand.record_audit` | Accepts `<= 512 B` closed-enum lifecycle events (`start`, `cancel`, `local_download`, `complete`, `failed`) with optional `mode` and opaque `report_id`. Writes non-sensitive entries to the access audit log.                                                                                                                               |

The recorder checks v1 manifest caps (`diagnostics <= 28 MiB` gzip, optional `screen <= 100 MiB` WebM/MP4, combined `<= 128 MiB`) and rejects oversized manifests. The browser uploads artifacts directly with the single-report bearer grant (`PUT /v1/reports/{id}/artifacts/{kind}`, `POST /v1/reports/{id}/finalize`, `GET`/`DELETE /v1/reports/{id}`). Recorder credentials never leave the recorder. See [Configuration reference](./configuration-reference.md) and [`docs/reporting-service.md`](https://github.com/xnorpx/keeppeek/blob/main/docs/reporting-service.md).

### Browser capability matrix

| Capability                                        | When supported                                                | When unavailable or denied                                                                     |
| ------------------------------------------------- | ------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `navigator.mediaDevices.getDisplayMedia`          | Offers **Record screen** after explicit consent (video-only). | Disables **Record screen**, or falls back to logs-only collection on denial.                   |
| `MediaRecorder` + supported VP8/WebM or MP4 codec | Encodes bounded chunks up to 5 minutes / 100 MiB.             | Disables **Record screen**. Logs-only reporting stays available.                               |
| `CompressionStream('gzip')`                       | Produces gzip-compressed `keeppeek-diagnostics-*.json.gz`.    | Reports that the diagnostics package is unavailable while keeping report notes and recordings. |

### Manual real-browser capture smoke check

When qualifying a release in a real desktop browser:

1. Sign in as an Administrator over HTTPS or `localhost`.
2. Open **Settings** and select **Report a bug**.
3. Choose **Record screen** and pick the current KeepPeek tab. Check that no microphone, webcam, or audio prompt appears.
4. Open **Settings → Logs** and check that the persistent bar updates elapsed time and byte count.
5. End capture with **Stop** or the browser sharing banner.
6. Check that the review dialog opens with a playable preview.
7. Download the recording and run `ffprobe` to check for **one video stream and zero audio streams**.

## Video walkthrough

Watch the Appearance, System, and Logs viewer (`/settings/logs`), scrubbed diagnostics download, and redacted Administrator **Report a bug** flow.

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.logs-diagnostics.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.logs-diagnostics.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.logs-diagnostics.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.logs-diagnostics.mp4">Download the logs and diagnostics bug-reporting demo</a>.
</video>

## Privacy-preserving usage reporting (separate from bug reports)

KeepPeek provides optional, Administrator-controlled **Usage reporting** under **Settings → Usage reporting** (`[usage_reporting]` in `config.toml`) to help prioritize OS, CPU, camera compatibility, and feature work. It stays separate from bug reports and **off by default** on every fresh install and upgrade. KeepPeek never prompts during onboarding, creates no UUID, and sends zero requests unless enabled.

- **Hierarchical opt-in:** Enable **Basic system data** before enabling **Camera compatibility data** or **Feature adoption data**. KeepPeek omits disabled categories completely.
- **Identity and payload bounds:** Usage reporting uses a pseudonymous UUID v4 and server-only proof token in `.keeppeek-usage-reporting-state.json` beside `config.toml`, separate from access keys. Payloads stay within `64 KiB` of allowlisted fields and exclude camera names, IPs, URLs, credentials, firmware, events, logs, and media. Administrators can select **Preview exact JSON payload** locally before opting in.
- **Schedule, retention, and deletion:** KeepPeek sends over HTTPS at most once every 24 hours after a `>= 15` minute startup delay. The receiver expires raw rows within 60 days, stores no source IPs, and enforces `k >= 10` installations with complementary suppression in public aggregates. Disabling usage reporting or selecting **Reset installation ID** sends bounded deletion (`DELETE /v1/installations/{installation_id}`), with **Retry deletion** if offline.

See [Configuration reference](./configuration-reference.md), [`docs/usage-reporting.md`](https://github.com/xnorpx/keeppeek/blob/main/docs/usage-reporting.md), and the reference receiver in [`examples/usage_reporting_receiver/`](https://github.com/xnorpx/keeppeek/tree/main/examples/usage_reporting_receiver).

## Redaction rules

Redact at the source before publishing any issue text, log excerpt, screenshot, or diagnostics package. Never publish:

- Credentials, access keys, tokens, cookies, or authorization headers
- Camera IP addresses, hostnames, private filesystem prefixes, or stream and snapshot URLs
- Faces, license plates, private recordings, notification text, or location details
- Unsanitized logs, screenshots, packet captures, or unreviewed diagnostics bundles

Do not attach evidence that you cannot sanitize reliably. Describe how a maintainer can build an equivalent synthetic fixture instead.

## Complete the GitHub bug form (`bug.yml`)

Focus each issue on one observable defect and complete every required section of `.github/ISSUE_TEMPLATE/bug.yml`:

1. **Before submitting:** Complete all 6 preflight checks truthfully (duplicate search, reproducible defect, current release or exact build, Health/diagnosis/log/console review, redaction, diagnostics attached or reason stated).
2. **Affected area:** Select the primary failing workflow: `Recording and ingest`, `Peek and live video`, `Events, search, and previews`, `Keep, timeline, and recorded playback`, `Export`, `Cameras, discovery, and configuration`, `Camera controls and vendor integration`, `Storage, retention, backup, and restore`, `Authentication, authorization, and privacy`, `Installation, upgrade, and service lifecycle`, `API, WebRTC, and external integrations`, `UI, mobile, and accessibility`, or `Other`.
3. **Bug description & Reproduction steps:** Give the smallest deterministic steps from a known starting state, plus frequency (`always`, `intermittent`, or `N of M attempts`).
4. **Expected and actual behavior:** State observable differences (state, HTTP/error code, file, timing, or resource value), not "it does not work".
5. **Regression, frequency, and impact:** Record prior working status (`yes`, `no`, or `unknown`), last good and first bad builds if known, data-loss risk, and workarounds. Write `unknown` instead of guessing.
6. **Environment:** Fill all 9 fields: version/commit/build profile, OS/arch, install method, browser/client version, and camera make/model/anonymized firmware. Include camera source, stream codec/resolution/FPS/audio, camera count and catalog scale, and storage type and free space. Write `N/A` only when inapplicable.
7. **Diagnostics package and sanitized evidence:** Attach `keeppeek-diagnostics-*.json.gz` (or state why it is unavailable) with correlated timestamps and focused excerpts.
8. **Fix acceptance criteria and verification:** Keep each box unchecked and pair one observable outcome with one concrete test or procedure:

```markdown
- [ ] AC-1: <the reported reproduction produces the correct observable outcome>
  - Expected outcome: <exact state or result>
  - Verification: <regression test, command, or reproducible procedure>
```

9. **Performance evidence:** For runtime, build, memory, storage, network, or latency defects, report metric, unit, baseline/current value, and budget/target. Include workload/dataset, environment, command/harness, and run count with median/p95. For correctness-only defects, write `Performance: N/A` and state which performance paths cannot change.
