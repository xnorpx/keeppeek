# Windows service

`keeppeek-service.exe` runs KeepPeek through the Windows Service Control Manager as a slim parent supervisor. Its service name is `KeepPeekService`, so another Windows service or an orchestration tool can start and stop it through the standard SCM APIs.

At runtime, `keeppeek-service.exe` embeds `crates/keeppeek-supervisor` to start `keeppeek.exe` as a separate child process inside a Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`). It resolves content-addressed A/B slots under `<config_dir>\supervisor\versions\<slot_id>\keeppeek.exe` and checks owner-only ACLs before start. When no A/B slot exists, it falls back to the sibling `keeppeek.exe` beside `keeppeek-service.exe`.

If a pending upgrade fails startup or HTTP health checks, the supervisor quarantines it and downgrades automatically. If a newly promoted active slot crash-loops or fails HTTP health checks within 24 hours, the supervisor downgrades to `previous` or the installed fallback binary automatically. When paired KeepPeek Plus apps exist, KeepPeek sends an alert notification to all paired devices after an automatic downgrade or degraded-mode transition. If `keeppeek.exe` still exceeds the crash-loop limit, the service stays `RUNNING` in degraded diagnostic mode. It also enters degraded mode when logging initialization or `config.toml` parsing fails.

In degraded mode, the supervisor binds a read-only HTTP server on KeepPeek's configured port, `last_known_bind`, or `0.0.0.0:8081`. Every request returns `503 Service Unavailable` with diagnostic JSON or HTML. When `keeppeek.exe` panics, its panic hook writes a bounded report that the supervisor logs and includes in the degraded diagnostics. Local and private LAN clients see redacted diagnostics and recovery commands. Remote clients see a generic `503` message unless they send `KEEPPEEK_ACCESS_KEY`. Before retrying `keeppeek.exe` after a rollback or restart, the supervisor closes the temporary listener so `keeppeek.exe` reclaims the port.

The service parses only `host`, `port`, and `[logging].service` leniently from `config.toml`. Unknown keys from newer `keeppeek.exe` builds do not block service startup. Early failures before service logging initializes also write a redacted line to `%APPDATA%\keeppeek\keeppeek-service-boot.err` and try to log to the Windows Application event log.

To test local developer builds under the Windows service, an administrator can explicitly pass `--allow-local` (or `--allow-unsigned-main`) in the service `binPath` ImagePath arguments and then drive live swaps with `keeppeek-supervisor update --root <config_dir>\supervisor --channel local --binary <path>\keeppeek.exe --apply --wait`. Neither flag is ever persisted in `config.toml`.

The Windows installer includes `keeppeek.exe`, `keeppeek-service.exe`, and `keeppeek-supervisor.exe` (selecting the service component installs all three). Select **KeepPeek Windows Service** during installation to register and start the service; during installer-based upgrades the installer stops and removes any existing service before replacing binaries, then recreates and starts it. Its uninstaller stops and removes the service.

Install it from an elevated prompt:

```powershell
sc.exe create KeepPeekService binPath= "C:\path\to\keeppeek-service.exe" start= auto
sc.exe failure KeepPeekService reset= 86400 actions= restart/5000/restart/15000/restart/30000
sc.exe failureflag KeepPeekService 1
sc.exe start KeepPeekService
```

The service reads the normal KeepPeek configuration. It defaults to `[logging] service = "file"`, which appends logs to `%APPDATA%\keeppeek\keeppeek-service.log`; set it to `"event_log"` to send logs to the Windows Application event log. Before using `event_log`, create the source once from an elevated PowerShell prompt:

```powershell
New-EventLog -LogName Application -Source KeepPeekService
```

Stop and remove the service with `sc.exe stop KeepPeekService` and `sc.exe delete KeepPeekService`.
