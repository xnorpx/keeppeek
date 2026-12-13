<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# 04 — Small business with RBAC, privacy, retention, MQTT, HomeKit, and guest review

A hardened multi-camera starter configuration for a small business or managed office, combining reverse-proxy remote access, camera groups for role-based access control (RBAC), recurring privacy windows, time-based retention rules, MQTT 5 forwarding, selective Apple HomeKit export, and isolated guest review sharing.

## What this pack configures

- **Reverse-proxy access hardening (`[access]`):** Binds KeepPeek to `127.0.0.1:8081`, narrows `local_networks` to loopback + a dedicated management subnet (`192.0.2.0/24`), trusts `X-Forwarded-For` solely from `127.0.0.1/32`, enforces `require_secure_remote = true`, and caps remote sessions and auth retries. Pair this with a template in [examples/deploy/reverse-proxy/](../../deploy/reverse-proxy/).
- **Camera groups for RBAC (`[entrances.*]`, `[interior.*]`):** Organizes cameras into top-level namespaces so Administrators can grant the `entrances` group to reception/security **User** credentials in **Settings → Access** without exposing `interior` cameras.
- **Recurring privacy schedule (`[privacy.cameras."203.0.113.20"]`):** Blocks live viewing and recording on the Break Room camera Monday–Friday from `08:00` to `18:00` (`America/New_York`) while keeping camera ingress warm (`keep_camera_connected = true`).
- **Time-based retention (`[storage.retention]`):** Retains continuous footage for `3` days, motion for `14` days, and `person`/`vehicle` events for `30` days, while disabling continuous retention (`continuous_days = 0.0`) on the Break Room camera.
- **MQTT 5 forwarding (`[event_forwarder.mqtt]`):** Connects over TLS (`mqtts://mqtt.office.example:8883`) using `{secret:MQTT_USERNAME}` and `{secret:MQTT_PASSWORD}` to publish `schema_version = 1` event snapshots and retained health status.
- **Selective Apple HomeKit export (`[homekit]`):** Enables local HAP export globally while opting in **only** `Front Lobby` via its `profile_identity` UUID—`Loading Dock` and `Break Room` remain excluded.
- **Isolated guest review (`[sharing]`):** Enables temporary, bounded guest review links on `https://review.office.example`.

## Setting up RBAC credentials after startup

Named credentials and per-user camera/group grants live in server-managed `[access_credentials]` (which stores SHA-256 verifiers rather than raw keys). After starting KeepPeek:

1. Connect from a trusted-local browser (`127.0.0.1` or your management subnet), open `/setup`, and claim the generated **Initial Administrator** key.
2. Open **Settings → Access** and create dedicated **User** credentials for staff or dashboards (for example, `Front Desk` granted only the `entrances` group).
3. Test each restricted credential from a genuinely remote address through your HTTPS reverse proxy to confirm denied cameras and **Settings** stay blocked.

## Related documentation

- [Authentication and access control](../../../book/src/authentication.md)
- [Recording and evidence](../../../book/src/recording-and-evidence.md)
- [Notifications and integrations](../../../book/src/notifications-and-integrations.md)
- [Apple HomeKit camera export](../../../book/src/homekit.md)
- [Guest review](../../../book/src/guest-review.md)
- [Configuration reference](../../../book/src/configuration-reference.md)
