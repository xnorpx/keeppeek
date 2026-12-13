//! The float build's `celt_log2` and `celt_exp2` (libopus mathops.h:346-347,
//! without FLOAT_APPROX): the natural logarithm and exponential in double
//! precision, rounded to float.

#[cfg(not(feature = "std"))]
use crate::compat::Math;

pub fn celt_log2(x: f32) -> f32 {
    (core::f64::consts::LOG2_E * f64::from(x).ln()) as f32
}

pub fn celt_exp2(x: f32) -> f32 {
    (core::f64::consts::LN_2 * f64::from(x)).exp() as f32
}
