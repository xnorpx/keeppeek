# Upstream Provenance

`crates/opus-rs` is a pure-Rust fork of `restsend/opus-rs` (a safe `#![forbid(unsafe_code)]` port of RFC 6716 / `libopus`).

- **Upstream repository:** <https://github.com/restsend/opus-rs>
- **Upstream commit:** `91f7e8651f6a758b8a2e892b8641b6b2f53a220c` (`v0.1.42`)
- **Upstream license:** BSD-3-Clause (preserved verbatim in `COPYING`)
- **Modifications in KeepPeek:**
  - Excluded optional neural network weight blobs (`dnn-weights/`, `src/dnn/`, `src/dred.rs`), C API wrappers (`capi/`), fuzzers (`fuzz/`), and C `libopus` dev-dependencies (`opus`/`opusic-sys`) so the crate remains 100% pure Rust with zero C/FFI dependencies.
  - Modernized to Rust Edition 2024 with `[lints] workspace = true`, `#![forbid(unsafe_code)]`, zero crate-level lint suppressions, dead optional-feature `#[cfg]` blocks removed, and all 125 bit-exact RFC 6716 / `libopus` unit tests preserved.
