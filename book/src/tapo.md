# TP-Link Tapo cameras

KeepPeek supports TP-Link Tapo cameras, H100/H200 hubs, and doorbells locally on your LAN with no cloud runtime dependency. Wired RTSP-capable Tapo models work with a **Camera Account** over RTSP (`554`) and ONVIF (`2020`).

The optional `[cameras.<id>.tapo]` table adds Legacy HTTPS (`443`), KLAP v1/v2 (`80`), TCP `8800` encrypted media/talkback/`sdvod`, hub child routing, dual-lens probing, and TLS leaf certificate pinning.

For wire-level protocol details, hardware quirks, and firmware verification tables, see [TP-Link Tapo integration notes](https://github.com/xnorpx/keeppeek/blob/main/docs/tapo.md).

## Two separate Tapo credentials

Tapo devices use two independent accounts:

| Credential                | Where configured in Tapo app                             | What it unlocks in KeepPeek                                                                   |
| ------------------------- | -------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| **Camera Account**        | **Device Settings → Advanced Settings → Camera Account** | RTSP (`554`), ONVIF (`2020` PTZ & PullPoint events), and TCP `8800` media/talkback (`Digest`) |
| **TP-Link Cloud Account** | Your TP-Link / Tapo app email and password               | Port `443` Legacy HTTPS control, port `80` KLAP v1/v2, H100/H200 `controlChild`, `sdvod`      |

- **Wired cameras without cloud credentials:** Models such as the Tapo C121, C225, and C200 work with **Camera Account** credentials alone. This covers Retina RTSP video, ONVIF PullPoint events, and ONVIF PTZ on PTZ models.
- **Avoid `-40404` lockouts:** Tapo port `443` counts failed logins (commonly a 10-attempt budget) and suspends login temporarily with `-40404`. KeepPeek avoids unauthenticated port `443` probing during discovery and serializes configured Tapo control through one worker per physical device.

## TLS pinning for port 443 control

Tapo cameras serve self-signed certificates on port `443`. Some models, including the Tapo C225, use TLS 1.2 with X.509 v1 leaf certificates.

KeepPeek defaults to `"strict"` when you omit `tls_sha256` and `"pinned_sha256"` when you set `tls_sha256`. `"insecure_local"` is an explicit LAN-only opt-in. See [the TLS pinning guide](https://github.com/xnorpx/keeppeek/blob/main/docs/tapo.md#tls-pinning-guide) to extract and pin the 64-character SHA-256 leaf fingerprint.

## Example configuration (`secrets.toml` + `config.toml`)

Store passwords and cloud credentials in `secrets.toml` using `{secret:KEY}` references instead of literal plaintext:

```toml
# secrets.toml
TAPO_CAM_USER = "replace-with-camera-account-user"
TAPO_CAM_PASS = "replace-with-camera-account-password"
TPLINK_CLOUD_EMAIL = "replace-with-tplink-cloud-email"
TPLINK_CLOUD_PASS = "replace-with-tplink-cloud-password"
```

```toml
# config.toml
[cameras.front_tapo]
ip = "192.0.2.20"
display_name = "Front Tapo C225"
username = "{secret:TAPO_CAM_USER}"
password = "{secret:TAPO_CAM_PASS}"
onvif_port = 2020

[cameras.front_tapo.tapo]
protocol = "auto"
media_backend = "rtsp"
cloud_email = "{secret:TPLINK_CLOUD_EMAIL}"
cloud_password = "{secret:TPLINK_CLOUD_PASS}"
tls_mode = "pinned_sha256"
tls_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

For every `[cameras.<id>.tapo]` field (`protocol`, `control_port`, `media_port`, `media_backend`, `child_device_id`, `dual_lens`, `doorbell_listen_udp`, `event_poll_interval_secs`, `ptz_step_ms`, and credential/TLS fields), see [Tapo camera settings](./configuration-reference.md#tapo-camera-settings).

Also see [Camera controls](./camera-controls.md), [Native camera events](./native-camera-events.md), and the mixed-vendor starter config (`examples/configs/02-mixed-vendor-fleet/`) in the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).
