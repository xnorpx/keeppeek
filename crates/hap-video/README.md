# hap-video

Sans-I/O HomeKit Accessory Protocol (HAP) and camera RTP/SRTP core for KeepPeek.

The caller owns TCP connections, UDP sockets, persistent storage, timers, and threads. This crate provides deterministic, bounded protocol codecs, pairing state machines, accessory models, SRTP/SRTCP protection, and RTP/RTCP media packetizers.

## Modules

- `tlv8`: Bounded HAP TLV8 encoder and decoder with >255-byte fragmentation and list/pairing separators.
- `crypto`: HKDF-SHA512, HAP nonces, ChaCha20-Poly1305 AEAD, Ed25519 signatures, and X25519 key agreement backed by `aws-lc-rs`.
- `srp`: RFC 5054 3072-bit SRP-6a server (`g = 5`, SHA-512) with zeroized fixed-width modular arithmetic.
- `record`: Encrypted 1024-byte HAP session record framing with monotonic nonces.
- `http`: Bounded HTTP/1.1 request parser, response encoder, and `EVENT/1.0` framing.
- `pair_setup`: Accessory-side Pair Setup M1-M6 state machine with max-tries enforcement and durable storage confirmation.
- `pair_verify`: Accessory-side Pair Verify M1-M4 state machine with TLV8 authentication error responses.
- `pairings`: Encrypted `/pairings` administration state machine for add, remove, and list requests.
- `setup`: `X-HM://` setup URI, Bonjour `sh` hash, TXT record generation, banned PIN blocklist, and Version 2 QR code SVG renderer.
- `model`: Standalone HAP IP camera accessory database with deterministic IIDs, database fingerprinting, and characteristic read/write JSON models.
- `legacy_rtp`: Bounded TLV8 codecs for `SetupEndpoints` and `SelectedRTPStreamConfiguration` (video and audio).
- `srtp`: RFC 3711 `AES_CM_128_HMAC_SHA1_80` SRTP and SRTCP protect/unprotect contexts.
- `rtp`: RFC 6184 H.264 packetizer (AVCC and Annex-B, STAP-A SPS/PPS before IDR, FU-A), Opus packetizer with 20ms/60ms bundling, and RTCP SR/RR helpers.

## Safety and Bounds

- `#![forbid(unsafe_code)]` across the entire crate.
- Explicit size and item bounds on every external parser.
- Secret keys and intermediate plaintexts use `zeroize` and redact secret material in `Debug` output.
