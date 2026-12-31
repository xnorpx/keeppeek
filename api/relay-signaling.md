<!-- SPDX-License-Identifier: MIT -->

# Remote Relay Signaling Protocol

This document defines the optional WebSocket signaling protocol (`keeppeek.signal.v1`) between a
KeepPeek recorder, a viewer client, and a compatible relay service. Direct HTTP signaling via
`POST /create` and `POST /delete` remains supported and unchanged.

## Transport and authentication

- All connections use TLS (`wss://` for WebSockets, `https://` for pairing and refresh endpoints).
- Clients send the bearer token in the `Authorization: Bearer <jwt>` HTTP header. Tokens are never
  passed in query parameters.
- WebSocket upgrades negotiate `Sec-WebSocket-Protocol: keeppeek.signal.v1`.
- Maximum frame size is 64 KiB. Maximum wire SDP payload is 32 KiB. Maximum uncompressed SDP payload
  is 256 KiB. Maximum ICE candidate string is 1 KiB. Each direction may send at most 64 candidates
  per session.
- Connections send keepalive pings every 35 seconds (recorder default, clamped `30..=45`). Dead
  links time out after 90 seconds.

## Endpoints

- `GET /api/v1/signal/nvr` — Persistent outbound tunnel opened by the recorder. A newer tunnel for
  the same `nvr_id` supersedes the old one with close code `4009`.
- `GET /api/v1/signal/app` — Short-lived negotiation socket opened by a viewer client. Closes after
  `session_close` with `reason: "connected"`.
- `POST /api/v1/signal/ice-credentials` — Issues ephemeral time-limited TURN credentials for a
  session.
- `POST /api/v1/relay/pairing/codes` — Viewer requests a short-lived single-use pairing code.
- `GET /api/v1/relay/pairing/codes/{code_id}` — Viewer polls pairing code claim status.
- `POST /api/v1/relay/pairing/claim` — Recorder claims a pairing code with `code` (normalized
  8-char Crockford Base32), `nvr_id`, `nvr_pubkey_ed25519`, `ts`, and Base64 `signature` over
  `"keeppeek.pair.claim.v1\0" || code || "\0" || nvr_id || "\0" || ts`. Returns
  `{ nvr_id, signaling_url, signal_token, events_token, rotate_after, expires_at, app_pubkey_ed25519 }`.
- `POST /api/v1/relay/nvr/refresh` — Recorder renews its tokens with `nvr_id`, `ts`, Base64
  16-byte `nonce`, and Base64 `signature` over
  `"keeppeek.nvr.refresh.v1\0" || nvr_id || "\0" || ts || "\0" || nonce_16b`.

## Ephemeral TURN credentials

TURN servers accept time-limited credentials with the following format:

- Username: `<unix_expiry_secs>:<kid>:<16-hex-daily-salted-tag>` (ASCII, at most 64 bytes).
- Password: `Base64(HMAC-SHA1(secret[kid], username))`.
- Wire integrity supports both RFC 5389 `MESSAGE-INTEGRITY` (HMAC-SHA1 with `MD5(user:realm:pass)`)
  and RFC 8489 `MESSAGE-INTEGRITY-SHA256` (HMAC-SHA256 with `SHA-256(user:realm:pass)`).

## JSON envelope (`v: 1`)

Every text frame is a UTF-8 JSON object with `"v": 1` and a `"type"` discriminator. Unknown fields
are rejected.

| `type`             | Direction    | Purpose                                                                                                |
| ------------------ | ------------ | ------------------------------------------------------------------------------------------------------ |
| `hello`            | Both         | Greeting with `role`, optional `nvr_id`, `server_time`, and optional `heartbeat_secs`.                 |
| `ping`             | Both         | Application-level keepalive probe with monotonic `seq`.                                                |
| `pong`             | Both         | Reply to `ping` echoing `seq`.                                                                         |
| `session_open`     | App -> Relay | Opens a session with `session_id`, `nvr_id`, `sdp_offer`, optional `sdp_encoding`, and `e2e_auth`.     |
| `ice_config`       | Relay -> App | Delivers ephemeral STUN/TURN `ice_servers` and `expires_at` for the session.                           |
| `session_incoming` | Relay -> NVR | Forwards `session_id`, `sdp_offer`, optional `sdp_encoding`, `ice_servers`, `expires_at`, `e2e_auth`.  |
| `sdp_answer`       | NVR -> App   | Returns `session_id`, `sdp_answer`, optional `sdp_encoding`, and Ed25519 `nvr_sig` over the answer.    |
| `ice_candidate`    | Both         | Delivers one trickle ICE candidate (`session_id`, `candidate`, optional `sdp_mid`, `sdp_mline_index`). |
| `ice_end`          | Both         | Signals end-of-candidates for `session_id`.                                                            |
| `session_close`    | Both         | Ends negotiation. `reason: "connected"` detaches signaling while keeping WebRTC active.                |
| `session_error`    | Both         | Reports a terminal `code`, optional `session_id`, and optional non-secret `message`.                   |

`sdp_encoding` is optional on `session_open`, `session_incoming`, and `sdp_answer`. When omitted,
the SDP string is plain UTF-8. When set to `"gzip+base64"`, the SDP string is standard Base64 of
gzip-compressed UTF-8 SDP bytes. Receivers reject any other encoding value and cap decompressed SDP
output at 256 KiB.

## End-to-end authentication

Relayed sessions never rely on the relay to authenticate viewer commands or decrypt media.

- The viewer attaches `e2e_auth: { key_id, ts, sig }` to `session_open`. `sig` is the Base64
  Ed25519 signature over `"keeppeek.relay-offer.v1\0" || nvr_id || session_id || ts || sha256(sdp_offer)`
  using the uncompressed plain UTF-8 SDP offer.
- The recorder decodes the offer (bounded to 256 KiB uncompressed) and verifies `e2e_auth` against
  a registered paired mobile Ed25519 public key with a ±60 second clock skew window **before**
  creating any WebRTC session or TURN allocation.
- The recorder signs the uncompressed plain UTF-8 `sdp_answer` as `nvr_sig`, the Base64 Ed25519
  signature over `"keeppeek.relay-answer.v1\0" || nvr_id || session_id || sha256(sdp_answer)`.
- All media and `control-channel` messages are end-to-end encrypted by WebRTC DTLS-SRTP.
- Relayed sessions are classified as remote (`RelayRemote`) and are never treated as trusted local
  network clients.

## WebSocket close codes

| Code   | Meaning                                      |
| ------ | -------------------------------------------- |
| `1001` | Server draining; reconnect with backoff.     |
| `4001` | Token expired; refresh tokens and reconnect. |
| `4002` | Account or relay subscription inactive.      |
| `4003` | Recorder revoked or unpaired.                |
| `4008` | Heartbeat timeout.                           |
| `4009` | Superseded by a newer recorder tunnel.       |
| `4013` | Oversized frame or protocol error.           |
| `4029` | Rate limit exceeded.                         |
