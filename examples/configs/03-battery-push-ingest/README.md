<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# 03 — Battery camera with local FTP and SMTP push ingest

A low-power configuration for battery- and solar-powered cameras (such as Reolink Argus models) using KeepPeek's local FTP and SMTP push listeners (`[camera_ingest]`) and `sleep_when_idle = true` ("Peek") mode.

## What this pack configures

- **Reolink Argus camera (`[cameras.argus_solar]`):** Baichuan UDP (`backend = "reo-proto"`, `transport = "udp"`), `recording_mode = "event-only"`, and a placeholder P2P `uid`.
- **Local FTP listener (`[camera_ingest.ftp]`):** Passive FTP on TCP `2121` with data ports `2122–2150` and a 64 MiB per-file limit.
- **Local SMTP listener (`[camera_ingest.smtp]`):** Plaintext LAN SMTP on TCP `2525` with a 16 MiB per-message limit.
- **Per-camera push source (`[[camera_ingest.sources]]`):** Dedicated `{secret:ARGUS_INGEST_PASSWORD}` credential, `sleep_when_idle = true` (keeps the camera in `battery_sleeping` state until someone opens live view), `smtp_wake_snapshot = true`, and `smtp_wake_record_secs = 0`.
- **Optional `[battery_wake]`:** Disabled by default (`enabled = false`); enable only if your LAN topology requires KeepPeek's local wake middleman on UDP `9999` and `58200`.

## Firewall and Docker notes

1. Allow **inbound** TCP `2121`, `2122–2150`, and `2525` plus **inbound** UDP from your camera subnet on the KeepPeek host firewall.
2. Never expose FTP or SMTP ports to the public internet—both listeners are unencrypted LAN-only services.
3. On Linux Docker hosts, prefer the `hostnet` profile in [examples/deploy/docker-compose.yml](../../deploy/docker-compose.yml) so FTP `PASV` and BCUDP UDP replies work without NAT. If you use bridge port publishing, set `camera_ingest.ftp.public_ip` to your host LAN IPv4 address.

## How to use it

1. Copy `config.toml` and `secrets.toml.example` (renamed to `secrets.toml`, `chmod 600`) into your KeepPeek config directory.
2. Replace `198.51.100.20` and `95270001EXAMPLE0` with your camera's LAN IPv4 address and Reolink UID.
3. In the Reolink app, configure the camera's FTP server (`<KeepPeek-LAN-IP>:2121`, passive mode) and/or Email alert server (`<KeepPeek-LAN-IP>:2525`, no TLS) with username `argus_solar` and the password from `ARGUS_INGEST_PASSWORD`.
4. Start KeepPeek and verify the camera enters `battery_sleeping` when idle and wakes cleanly on live view.

## Related documentation

- [Battery cameras and push ingest](../../../book/src/battery-cameras-and-push-ingest.md)
- [Configuration reference — Camera push ingest](../../../book/src/configuration-reference.md#camera-push-ingest)
