# Upstream Provenance

`crates/aac-lc` is a minimal, zero-dependency pure-Rust fork of the AAC-LC decoder from Project Symphonia.

- **Upstream repository:** <https://github.com/pdeljanov/Symphonia>
- **Upstream commit:** `a0fded45fa47152393f544ce1a65fa56c9b3a46a`
- **Upstream license:** Mozilla Public License Version 2.0 (`MPL-2.0`, preserved verbatim in `LICENSE`)
- **Upstream crates used:** `symphonia-codec-aac` (`src/aac/*`), `symphonia-core` (`src/io/bit.rs`, `src/util.rs`, `src/dsp/mdct.rs`, `src/dsp/fft/no_simd.rs`)
- **Modifications in KeepPeek:**
  - Replaced `lazy_static` with `std::sync::LazyLock` and `num_complex::Complex<f32>` with an internal `Complex<f32>` struct so `aac-lc` compiles with zero external crates.io dependencies.
  - Added a direct frame-oriented `AacLcDecoder` API supporting raw AAC-LC access units, AudioSpecificConfig initialization, and optional ADTS frame headers.
  - Modernized to Rust Edition 2024 with `[lints] workspace = true`, `#![forbid(unsafe_code)]`, zero crate-level lint suppressions, and unused Symphonia I/O and FFT helpers removed.
