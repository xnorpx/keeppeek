<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# KeepPeek examples and starter packs

Copy-pasteable, CI-validated starter configurations, deployment templates, integration recipes, and reference services for KeepPeek.

Every starter configuration under [`configs/`](configs/) is validated automatically in CI by [`tests/example_configs.rs`](../tests/example_configs.rs) against KeepPeek's real `config.toml` and `secrets.toml` loaders. All examples use RFC 5737 documentation IP addresses (`192.0.2.x`, `198.51.100.x`, `203.0.113.x`), `.example` / `.local` hostnames, and `{secret:KEY}` references with zero inline passwords.

## Starter configurations

| Pack                                                                          | Target scenario                                                                                           |
| ----------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| [`configs/01-home-starter/`](configs/01-home-starter/README.md)               | Two wired H.264/RTSP cameras, shared `[camera_defaults]`, `event-boost` with pre-roll, storage bounds.    |
| [`configs/02-mixed-vendor-fleet/`](configs/02-mixed-vendor-fleet/README.md)   | Reolink (`reo-proto`), ONVIF PullPoint, Dahua, TP-Link Tapo (pinned TLS SHA-256), and manual RTSP URLs.   |
| [`configs/03-battery-push-ingest/`](configs/03-battery-push-ingest/README.md) | Reolink Argus battery camera with local FTP/SMTP push ingest (`[camera_ingest]`) and `sleep_when_idle`.   |
| [`configs/04-small-business-rbac/`](configs/04-small-business-rbac/README.md) | Hardened reverse-proxy access, camera RBAC groups, privacy schedule, retention, MQTT 5, HomeKit, sharing. |

## Deployment templates

See [`deploy/README.md`](deploy/README.md) for host preparation and reverse-proxy security rules.

| Template                                                                             | Purpose                                                                                             |
| ------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------- |
| [`deploy/docker-compose.yml`](deploy/docker-compose.yml)                             | Non-root UID `65532` Docker Compose stack plus Linux `hostnet` profile for HomeKit and push ingest. |
| [`deploy/systemd/keeppeek.service`](deploy/systemd/keeppeek.service)                 | Hardened non-root Linux systemd service unit (`UMask=0077`, strict path sandboxing).                |
| [`deploy/reverse-proxy/Caddyfile`](deploy/reverse-proxy/Caddyfile)                   | Caddy HTTPS reverse proxy enforcing KeepPeek's single-`X-Forwarded-For` trust contract.             |
| [`deploy/reverse-proxy/nginx.conf`](deploy/reverse-proxy/nginx.conf)                 | Nginx HTTPS reverse proxy stripping competing forwarding headers.                                   |
| [`deploy/reverse-proxy/traefik.yml`](deploy/reverse-proxy/traefik.yml)               | Traefik v3 dynamic provider enforcing the same forwarding-header sanitation rules.                  |
| [`deploy/monitoring/prometheus-alerts.yml`](deploy/monitoring/prometheus-alerts.yml) | Prometheus scrape snippet and alerting rules matched to `src/metrics.rs`.                           |

## Integrations

| Integration                                                                                                                    | Purpose                                                                                                      |
| ------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------ |
| [`integrations/home-assistant/lovelace-card.yaml`](integrations/home-assistant/lovelace-card.yaml)                             | Direct WebRTC `custom:keeppeek-card` Lovelace dashboard configuration.                                       |
| [`integrations/home-assistant/mqtt-porch-light-automation.yaml`](integrations/home-assistant/mqtt-porch-light-automation.yaml) | MQTT 5 `schema_version = 1` automation deduplicated by `(instance_id, event_id, revision)`.                  |
| [`integrations/mcp/README.md`](integrations/mcp/README.md)                                                                     | Safe `--read-only` Claude Desktop (`claude_desktop_config.json`) and Cursor (`cursor-mcp.json`) MCP configs. |
| [`integrations/backup/export-config.sh`](integrations/backup/export-config.sh)                                                 | POSIX `sh` script running `keeppeek config export` with `umask 077` and optional pruning.                    |

## Fake-camera Docker sandbox

- [`fake-cameras/`](fake-cameras/README.md) — Complete Docker Compose sandbox running KeepPeek with five emulated cameras (`ghcr.io/xnorpx/keeppeek-fake-cameras`) for Dahua CGI, Hikvision ISAPI, Reolink Baichuan (`reo-proto`), Generic RTSP/ONVIF, and TP-Link Tapo. Includes precomputed `person` and `vehicle` native events plus optional KeepPeek+ GPU profiles and a local CPU Python detector profile.

## External AI service

- [`object_detection_service/`](object_detection_service/README.md) — Small Python 3.12 reference service that subscribes to KeepPeek H.264/H.265 video over WebRTC, decodes keyframes with external `ffmpeg`, runs Ultralytics inference, and publishes `person` / `vehicle` events back through KeepPeek's protobuf API. Includes the vendor-neutral conformance client and CI harness.

## Privacy-preserving telemetry receiver

- [`usage_reporting_receiver/`](usage_reporting_receiver/README.md) — Standalone Rust reference HTTP receiver for KeepPeek opt-in usage reporting (`schemas/usage-reporting/v1.schema.json`), enforcing per-installation proof tokens, zero IP persistence, 60-day expiry, and `k >= 10` aggregate publication with complementary suppression.

## Licensing

Handwritten examples, configuration packs, deployment templates, scripts, and reference services under `examples/` are licensed under **`AGPL-3.0-only`** (see the repository root [LICENSE](../LICENSE)).

The public integration contracts under [`api/`](../api/README.md) (including `api/webrtc.proto` and generated protobuf bindings derived solely from `api/`) are separately **`MIT`**-licensed. Independent external clients and detector services built solely from `api/` are not subject to KeepPeek's or these examples' AGPL-3.0-only license.
