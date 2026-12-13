# Support crates

These are some of the crates KeepPeek depends on. A few are forks, usually because the upstream project has gone quiet or because KeepPeek's changes are too large and specific to ask the maintainers to take on. Keeping them here saves everyone time.

## Special shoutout

- [Retina](https://github.com/scottlamb/retina) is an excellent high-level RTSP library and did
  much of the difficult camera-interoperability work that KeepPeek builds on. KeepPeek carries a
  local fork for its recording and compatibility needs.
- [ONVIF-rs](https://github.com/lumeohq/onvif-rs) did the hard work of making ONVIF discovery,
  schemas, authentication, and camera operations usable from Rust. KeepPeek carries a local fork
  for its supported camera surface.
- [str0m](https://github.com/algesten/str0m) is the upstream WebRTC implementation used by KeepPeek.
  Its Sans I/O design, explicit inputs, RTP and frame APIs, and data-channel support make it an
  exceptional fit for a focused Rust media service.
- [Project Symphonia](https://github.com/pdeljanov/Symphonia) built a clean, pure-Rust AAC-LC
  decoder (`symphonia-codec-aac`). KeepPeek carries a minimal zero-dependency fork in
  [aac-lc](aac-lc/UPSTREAM.md) so camera audio decoding needs no C libraries or FFmpeg.
- [opus-rs](https://github.com/restsend/opus-rs) is a safe, pure-Rust RFC 6716 / `libopus`
  implementation. KeepPeek carries a modernized fork in [opus-rs](opus-rs/UPSTREAM.md) without
  C/FFI wrappers or neural-weight blobs.

Thank you to the original authors, maintainers, and everyone who contributed to these projects. The
local forks retain their upstream authorship and licenses.

## KeepPeek Desktop

[keeppeek-desktop](keeppeek-desktop/) provides the native Tauri v2 desktop client for Windows and
macOS. It connects to an independently managed local or remote KeepPeek server, stores its optional
default origin under `[desktop].server_url` in `config.toml`, enforces strict launcher CSP and
navigation allowlists, and keeps all platform-independent validation and security tests runnable on
Linux, macOS, and Windows. Companion workspace patches in [urlpattern-compat](urlpattern-compat/)
(forwarding `tauri-utils`'s `urlpattern` 0.3 requirement to maintained `urlpattern` 0.6) and
[linux-desktop-unsupported](linux-desktop-unsupported/) (compile-time guards for excluded Linux
GTK3/WebKit2GTK desktop targets) keep `Cargo.lock` free of unmaintained or vulnerable transitive
crates.

## ISAPI

[isapi](isapi/README.md) implements Hikvision/Annke HTTP event parsing in plain
Rust, with a Sans-I/O protocol core and an optional `ureq` adapter. Its
[provenance notes](isapi/UPSTREAM.md) distinguish reused PTZ payload conventions
from inspected Python, JavaScript, and native SDK references. It does not load a
Hikvision SDK binary. The [operational guide](../docs/hikvision-isapi.md) documents
the Rust camera diagnostic, typed management operations, callback activation and
device compatibility limits.

## Fake Hikvision

[test-hikvision](test-hikvision/README.md) provides the shared, stateful ISAPI HTTP
camera used by integration tests. It is independent of KeepPeek and the ISAPI
client, verifies Digest authentication, supports configurable event streams and
callbacks, and binds only to loopback with ephemeral ports. The existing
`test_camera hikvision` command exposes it for local protocol testing.

## Audio Codecs and Transcoding

KeepPeek keeps its real-time audio path 100% pure Rust (`#![forbid(unsafe_code)]`, zero FFmpeg
runtime dependencies) across four workspace crates:

- [aac-lc](aac-lc/UPSTREAM.md): zero-dependency AAC-LC decoder forked from Project Symphonia
  (MPL-2.0).
- [opus-rs](opus-rs/UPSTREAM.md): safe pure-Rust Opus encoder and decoder forked from
  `restsend/opus-rs` (BSD-3-Clause).
- [g711](g711/): zero-dependency ITU-T G.711 μ-law (PCMU) and A-law (PCMA) codec.
- [audio-transcode](audio-transcode/): streaming transcoding pipeline combining `aac-lc`, `g711`,
  `opus-rs`, and `rubato` for sample-rate conversion when camera rates are not native Opus rates.
