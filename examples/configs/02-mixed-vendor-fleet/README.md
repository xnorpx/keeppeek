<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# 02 — Mixed-vendor camera fleet

A five-camera starter pack showing how KeepPeek handles multiple camera brands and protocols side by side in one `config.toml`, with every credential stored in `secrets.toml`.

## Cameras included

| Camera key         | Vendor / protocol  | Transport & backend           | Highlights                                                                            |
| ------------------ | ------------------ | ----------------------------- | ------------------------------------------------------------------------------------- |
| `reolink_porch`    | Reolink            | `reo-proto` over TCP          | Native Baichuan streaming, AI events, and controls.                                   |
| `onvif_courtyard`  | Generic ONVIF      | `retina` over TCP             | Explicit ONVIF PullPoint event mode with expanded `{namespace}Local/Path` filters.    |
| `dahua_driveway`   | Dahua / EmpireTech | `retina` over TCP + HTTP `80` | RTSP media with native Dahua HTTP/CGI control and event support.                      |
| `tapo_garage`      | TP-Link Tapo       | `retina` RTSP + HTTPS `443`   | Explicit `[cameras.tapo_garage.tapo]` with `tls_mode = "pinned_sha256"` leaf pinning. |
| `manual_side_gate` | Manual RTSP        | `retina` over TCP             | Explicit `main_rtsp_url` and `sub_rtsp_url` using `{secret:KEY\|url}` encoding.       |

## How to use it

1. Copy `config.toml` and `secrets.toml.example` (renamed to `secrets.toml`, `chmod 600`) into your KeepPeek config directory.
2. Remove any camera blocks that do not apply to your fleet, and replace the RFC 5737 IPs (`192.0.2.20`–`192.0.2.24`) with your cameras' LAN IPv4 addresses.
3. For a TP-Link Tapo camera with `tls_mode = "pinned_sha256"`, inspect the camera's leaf certificate SHA-256 digest and replace `tls_sha256` with the real 64-character hex fingerprint:
   ```sh
   openssl s_client -connect 192.0.2.23:443 </dev/null 2>/dev/null \
     | openssl x509 -outform DER | shasum -a 256
   ```
4. Start KeepPeek and verify stream health under **Cameras** and **Health**.

## Related documentation

- [Camera controls](../../../book/src/camera-controls.md)
- [Native camera events](../../../book/src/native-camera-events.md)
- [TP-Link Tapo cameras](../../../book/src/tapo.md)
- [Configuration reference](../../../book/src/configuration-reference.md)
