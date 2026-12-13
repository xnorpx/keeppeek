//! no_std / std compatibility shims — zero external dependencies.

// ---------------------------------------------------------------------------
// No-std slice sorting (`alloc` provides `[T]::sort*` as inherent methods; since
// this crate does not depend on `alloc`, we provide small insertion sorts here).
// ---------------------------------------------------------------------------

/// Sort a slice by a comparator (insertion sort). Intended for the small slices
/// used in this crate (energy bands, NLSF coefficients, median-of-3/5); O(n²) is
/// fine because `n` is tiny.
pub fn sort_by<T>(slice: &mut [T], mut cmp: impl FnMut(&T, &T) -> core::cmp::Ordering) {
    for i in 1..slice.len() {
        let mut j = i;
        while j > 0 && cmp(&slice[j - 1], &slice[j]) == core::cmp::Ordering::Greater {
            slice.swap(j - 1, j);
            j -= 1;
        }
    }
}

/// Sort a slice in ascending order (`Ord` version). See [`sort_by`].
pub fn sort<T: Ord>(slice: &mut [T]) {
    sort_by(slice, |a, b| a.cmp(b));
}

// ---------------------------------------------------------------------------
// Zeroed scratch buffers
// ---------------------------------------------------------------------------

/// Runs `f` on a zeroed stack buffer of `n <= 512` elements, zeroing only the
/// next power of two from 32, so short buffers cost little to initialize.
#[inline(always)]
pub fn with_scratch<T: Copy + Default, R>(n: usize, f: impl FnOnce(&mut [T]) -> R) -> R {
    let z = T::default();
    match n {
        0..=32 => f(&mut [z; 32][..n]),
        33..=64 => f(&mut [z; 64][..n]),
        65..=128 => f(&mut [z; 128][..n]),
        129..=256 => f(&mut [z; 256][..n]),
        _ => f(&mut [z; 512][..n]),
    }
}

// ---------------------------------------------------------------------------
// Float math (no_std needs libm for transcendentals / rounding)
// ---------------------------------------------------------------------------

#[cfg(not(feature = "std"))]
compile_error!("opus-rs in this workspace requires the `std` feature.");
