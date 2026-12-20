//! Runtime SIMD capability detection and test-level enumeration.

use fearless_simd::Level;

/// Returns the best SIMD level supported by the current CPU.
#[inline]
pub fn detect_level() -> Level {
    Level::try_detect().unwrap_or_else(Level::baseline)
}

#[cfg(test)]
pub fn test_levels() -> Vec<(&'static str, Level)> {
    let detected = detect_level();
    let mut levels = vec![("detected", detected)];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = detected.as_avx2() {
            levels.push(("avx2", Level::Avx2(avx2)));
        }
        if let Some(sse42) = detected.as_sse4_2() {
            levels.push(("sse4_2", Level::Sse4_2(sse42)));
        }
        if let Some(sse2) = detected.as_sse2() {
            levels.push(("sse2", Level::Sse2(sse2)));
        }
    }
    levels.push(("fallback", Level::fallback()));
    levels
}
