# Desktop application (Windows and macOS)

KeepPeek Desktop (`crates/keeppeek-desktop`) puts the KeepPeek web interface in a dedicated native Tauri v2 window for Windows and macOS so you can monitor cameras without juggling browser tabs. By default it runs as a connect-only client to an existing local or remote KeepPeek server; when you explicitly opt in via `--manage-local-server`, `[desktop].manage_local_server = true`, or the local launcher toggle, it embeds `keeppeek-supervisor` to launch and manage a local loopback `keeppeek` child process. Cross-origin OIDC sign-in and popup administrator verification still require a standard browser.

## Deployment model

| Concern               | Default connect-only mode (`manage_local_server = false`)                                     | Opt-in managed local server mode (`--manage-local-server` / `[desktop].manage_local_server = true`)                                                        |
| --------------------- | --------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Recorder startup      | Operator or OS service (`keeppeek`, Windows `KeepPeekService`, macOS `com.keeppeek`, Docker). | Trusted Rust code embeds `keeppeek-supervisor` to start a local loopback `keeppeek` child process (content-addressed A/B slots or sibling binary).         |
| Recorder shutdown     | Operator or OS service manager. Closing or quitting KeepPeek Desktop never stops recording.   | Quitting KeepPeek Desktop stops **only** its own supervised child process; external services (`KeepPeekService`, `com.keeppeek`, Docker) remain untouched. |
| Desktop window and UI | `keeppeek-desktop` Tauri shell + OS webview (`WebView2` on Windows, `WKWebView` on macOS).    | Same native Tauri shell and OS webview connected to the managed loopback server once ready.                                                                |
| Server config and DB  | Target KeepPeek server (`config.toml`, `secrets.toml`, `recordings.db`, media directories).   | Uses the canonical `config.toml` and `<config_dir>/supervisor` (or `[desktop].supervisor_root`) for A/B slots.                                             |
| Saved desktop keys    | `[desktop].server_url` in canonical `config.toml` (`manage_local_server` omitted when false). | Reads and writes only `[desktop]` keys (`server_url`, `manage_local_server`, `supervisor_root`) inside canonical `config.toml`.                            |

Keeping default mode connect-only ensures a 24/7 recorder keeps capturing footage after you close the window and lets one laptop switch cleanly between local and remote recorders. Enable managed local server mode when you want a single desktop launch to run a local loopback recorder automatically (or when testing local supervised builds with `--allow-local`).

## Supported platforms and artifacts

| OS      | Minimum version               | Architectures             | Native webview                     | Release artifacts                                                                                  |
| ------- | ----------------------------- | ------------------------- | ---------------------------------- | -------------------------------------------------------------------------------------------------- |
| Windows | Windows 10 1809+ / Windows 11 | `x86_64`, `aarch64`       | Microsoft Edge WebView2 (Chromium) | `keeppeek-<version>-windows-<arch>-installer.exe`, `keeppeek-desktop-<version>-windows-<arch>.exe` |
| macOS   | macOS 11 (Big Sur)+           | `aarch64` (Apple Silicon) | System `WKWebView` (WebKit)        | `keeppeek-desktop-<version>-macos-aarch64.dmg`                                                     |

Linux and mobile desktop builds are out of scope; use a standard browser on those platforms.

## Installation and uninstall

### Windows

Official Windows releases publish Authenticode-signed, RFC 3161 timestamped executables (`keeppeek.exe`, `keeppeek-service.exe`, `keeppeek-supervisor.exe`, `keeppeek-desktop.exe`, and the unified installer with embedded `uninstall.exe`), with a matching `.sha256` file for every downloadable release asset.

1. Download `keeppeek-<version>-windows-<arch>-installer.exe` (or standalone `keeppeek-desktop-<version>-windows-<arch>.exe` for portable use) and its `.sha256` file from the [releases page](https://github.com/xnorpx/keeppeek/releases).
2. Verify checksum and signature in PowerShell:

```powershell
Get-FileHash keeppeek-<version>-windows-x86_64-installer.exe -Algorithm SHA256
Get-AuthenticodeSignature keeppeek-<version>-windows-x86_64-installer.exe
```

3. Run the installer and select **KeepPeek Desktop** (optionally also **KeepPeek Server with TUI** and/or **KeepPeek Windows Service**). For unattended installs, combine `/S` with `/DESKTOP`, `/SERVER`, `/SERVICE`, `/NO_DESKTOP`, `/NO_SERVER`, or `/NO_SERVICE`—at least one component must stay selected (for example, `/S /DESKTOP /NO_SERVER /NO_SERVICE`).
4. Launch **KeepPeek Desktop** from the Start Menu. On older Windows 10 builds without WebView2, install the Microsoft Edge Evergreen WebView2 Runtime if prompted.
5. Uninstall via Windows **Installed apps** or signed `C:\Program Files\KeepPeek\uninstall.exe`. Uninstalling removes binaries, shortcuts, and `KeepPeekService` if present, while preserving `%APPDATA%\keeppeek\config.toml`.

### macOS

1. Download `keeppeek-desktop-<version>-macos-aarch64.dmg` and its `.sha256` file, then verify:

```sh
shasum -a 256 -c keeppeek-desktop-<version>-macos-aarch64.dmg.sha256
```

2. Open the DMG, drag `KeepPeek Desktop.app` to `/Applications`, and launch it. Official macOS DMGs are signed with Developer ID and notarized when the release workflow's Apple signing and notarization secrets are configured (otherwise unsigned); verify the downloaded artifact's `.sha256` checksum and signature rather than assuming both are present.
3. Uninstall by quitting (`Cmd+Q`) and deleting `/Applications/KeepPeek Desktop.app`. This leaves `KeepPeek.app`, `com.keeppeek`, and `~/Library/Application Support/keeppeek/config.toml` untouched.

## Connecting to a server

### URL resolution precedence

On startup, `keeppeek-desktop` resolves its target origin in this order:

1. `--server-url <URL>` CLI flag
2. `KEEPPEEK_DESKTOP_SERVER_URL` environment variable
3. `[desktop].server_url` in `config.toml` (see [Desktop client settings](./configuration-reference.md#desktop-client-settings))
4. Derived local origin `http://127.0.0.1:<port>` from root `host` and `port` in `config.toml`
5. Fallback `http://127.0.0.1:8081`

| CLI flag                | Purpose                                                                                                                                             |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--server-url <URL>`    | Connect to a specific canonical `http://` or `https://` server origin                                                                               |
| `--no-autoconnect`      | Open the launcher screen instead of auto-connecting on startup                                                                                      |
| `--manage-local-server` | Opt in for this run to supervise a local loopback `keeppeek` child via embedded `keeppeek-supervisor` (can also be persisted in `[desktop]`)        |
| `--allow-local`         | Developer-only runtime flag (never persisted in `config.toml`) permitting `keeppeek-supervisor update --channel local` live swaps on a managed host |
| `-c`, `--config <PATH>` | Read and write `[desktop]` settings in an alternate `config.toml`                                                                                   |

Managed local server mode activates only when the resolved target origin is loopback (`127.0.0.1`, `localhost`, or `[::1]`). When you connect to a remote server URL, KeepPeek Desktop stays strictly in client mode even if `[desktop].manage_local_server = true`.

### Pre-flight probe and launcher controls

Before loading the server UI, the launcher executes a bounded `GET /auth/session` probe (5-second timeout, 0 redirects, 64 KiB response cap, max 64 advertised auth methods).

- **On success:** The webview navigates directly to `<origin>/`. Trusted-local Administrator access, bearer access-key sign-in, and same-origin identity-proxy sessions run directly from the server.
- **On failure:** The launcher stays open with an actionable error message, allowing you to edit **Server URL**, toggle **Save as default in `config.toml`** or the local managed-server toggle, and choose **Connect** or **Retry**.

| Failure state          | Cause and recovery                                                                          |
| ---------------------- | ------------------------------------------------------------------------------------------- |
| Unreachable / timeout  | Server stopped, wrong port, or VPN/network blocked. Start the server and click **Retry**.   |
| TLS verification error | Untrusted certificate. Install/trust the certificate in the OS trust store, then retry.     |
| `HTTP 426`             | Server enforces HTTPS for remote access. Use an `https://` origin or a trusted local host.  |
| Redirect / non-server  | Endpoint redirected or did not return KeepPeek session JSON. Enter the direct server URL.   |
| OIDC redirect / popup  | Blocked by single-origin and no-popup rules. Use a standard browser for OIDC sign-in/proof. |

### Menu actions and shortcuts

| Menu item                              | Windows        | macOS         | Action                                                                           |
| -------------------------------------- | -------------- | ------------- | -------------------------------------------------------------------------------- |
| **Connection → Switch Server...**      | `Ctrl+Shift+S` | `Cmd+Shift+S` | Return to the launcher without auto-connect                                      |
| **Connection → Reconnect**             | `Ctrl+Shift+R` | `Cmd+Shift+R` | Re-probe the active origin and reconnect                                         |
| **Connection → Reload**                | `Ctrl+R`       | `Cmd+R`       | Reload the current server page                                                   |
| **Connection → Quit KeepPeek Desktop** | `Ctrl+Q`       | `Cmd+Q`       | Exit the client (stops only a child launched via opt-in `--manage-local-server`) |

## Window close, reopen, and exit

- **Windows:** Closing the window exits `keeppeek-desktop.exe` and releases WebView2 child processes. Standalone `keeppeek.exe` and `KeepPeekService` keep running; only a child process launched by opt-in managed local server mode is stopped on exit.
- **macOS:** Closing the window navigates back to the launcher (triggering `pagehide` so WebRTC peers close cleanly) and hides the window. Clicking the Dock icon reopens and reconnects. Choosing **Quit KeepPeek Desktop** (`Cmd+Q`) exits the client (stopping only an opt-in managed local child while leaving `com.keeppeek` and external servers running).

## Security boundaries and playback limits

- **Zero native access for server pages:** `crates/keeppeek-desktop/capabilities/default.json` restricts capabilities to `"local": true` on the `"main"` window with `"withGlobalTauri": false`. Once navigated to a server origin, remote pages cannot call native Tauri commands.
- **Strict launcher CSP:** `default-src 'self'` with no inline scripts, inline styles, `eval`, or wildcards.
- **Single-origin navigation and no popups:** The Rust `on_navigation` guard permits only the bundled launcher origin (`tauri://localhost`, `http(s)://tauri.localhost`) and the verified server origin. Disallowed schemes (`file:`, `javascript:`, `data:`), embedded credentials, third-party origins, and all popup windows (`target="_blank"`, `window.open`) are blocked.
- **Server-enforced policy:** Local/remote classification, cookies, CSRF tokens, bearer keys, camera grants, and privacy schedules remain enforced exclusively by the KeepPeek server.
- **Webview codec behavior:** KeepPeek streams without transcoding. Windows `WebView2` matches Microsoft Edge (`H.264` live WebRTC is supported; `H.265` live WebRTC is **not** supported on Edge/`WebView2` on Windows even with OS HEVC extensions installed—use Google Chrome on Windows for live `H.265`, or configure an `H.264` stream). macOS `WKWebView` uses WebKit/VideoToolbox, which can reject non-standard H.264 profiles or high bitrates; retain a compatible H.264 substream. Unsupported codecs remain visibly reported by the UI. Both launcher and server UI preserve keyboard navigation, focus outlines, landmarks, and `role="alert"` / `role="status"` announcements.

For local builds, signing scripts, automated contract tests, and recorded Windows benchmarks, see the [desktop engineering guide](https://github.com/xnorpx/keeppeek/blob/main/docs/desktop-app.md).
