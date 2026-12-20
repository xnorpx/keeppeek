//! Release throughput benchmark for G.711 μ-law and A-law encode/decode.

use std::hint::black_box;
use std::time::{Duration, Instant};

const WARMUP_MS: u64 = 150;
const MEASURE_MS: u64 = 400;

fn measure_msamples_per_sec(samples_per_iter: usize, mut f: impl FnMut()) -> (f64, f64) {
    let warmup_end = Instant::now() + Duration::from_millis(WARMUP_MS);
    while Instant::now() < warmup_end {
        f();
    }
    let start = Instant::now();
    let deadline = start + Duration::from_millis(MEASURE_MS);
    let mut iters = 0_u64;
    while Instant::now() < deadline {
        f();
        iters += 1;
    }
    let elapsed_secs = start.elapsed().as_secs_f64();
    let total_samples = (iters as f64) * (samples_per_iter as f64);
    let msamples_per_sec = total_samples / elapsed_secs / 1e6;
    let ns_per_sample = (elapsed_secs * 1e9) / total_samples;
    (msamples_per_sec, ns_per_sample)
}

fn bench_size(n: usize) {
    let pcm: Vec<i16> = (0..n)
        .map(|i| (((i.wrapping_mul(13_729)) ^ (i >> 3)) & 0xFFFF) as u16 as i16)
        .collect();
    let mut ulaw = Vec::with_capacity(n);
    g711::encode_ulaw_into(&pcm, &mut ulaw);
    let mut alaw = Vec::with_capacity(n);
    g711::encode_alaw_into(&pcm, &mut alaw);

    let mut out_u8 = Vec::with_capacity(n);
    let mut out_i16 = Vec::with_capacity(n);
    let mut out_f32 = Vec::with_capacity(n);

    println!("=== G.711 batch size: {n} samples ===");

    let (msps, ns) = measure_msamples_per_sec(n, || {
        out_u8.clear();
        g711::encode_ulaw_into(black_box(&pcm), &mut out_u8);
        black_box(&out_u8);
    });
    println!("  encode_ulaw_into     : {msps:8.1} Msamples/s  ({ns:6.3} ns/sample)");

    let (msps, ns) = measure_msamples_per_sec(n, || {
        out_u8.clear();
        g711::encode_alaw_into(black_box(&pcm), &mut out_u8);
        black_box(&out_u8);
    });
    println!("  encode_alaw_into     : {msps:8.1} Msamples/s  ({ns:6.3} ns/sample)");

    let (msps, ns) = measure_msamples_per_sec(n, || {
        out_i16.clear();
        g711::decode_ulaw_into(black_box(&ulaw), &mut out_i16);
        black_box(&out_i16);
    });
    println!("  decode_ulaw_into     : {msps:8.1} Msamples/s  ({ns:6.3} ns/sample)");

    let (msps, ns) = measure_msamples_per_sec(n, || {
        out_i16.clear();
        g711::decode_alaw_into(black_box(&alaw), &mut out_i16);
        black_box(&out_i16);
    });
    println!("  decode_alaw_into     : {msps:8.1} Msamples/s  ({ns:6.3} ns/sample)");

    let (msps, ns) = measure_msamples_per_sec(n, || {
        out_f32.clear();
        g711::decode_ulaw_f32_into(black_box(&ulaw), &mut out_f32);
        black_box(&out_f32);
    });
    println!("  decode_ulaw_f32_into : {msps:8.1} Msamples/s  ({ns:6.3} ns/sample)");

    let pcm_f32: Vec<f32> = pcm.iter().map(|&s| f32::from(s) / 32_768.0).collect();

    let (msps, ns) = measure_msamples_per_sec(n, || {
        out_u8.clear();
        g711::encode_ulaw_f32_into(black_box(&pcm_f32), &mut out_u8);
        black_box(&out_u8);
    });
    println!("  encode_ulaw_f32_into : {msps:8.1} Msamples/s  ({ns:6.3} ns/sample)");

    let (msps, ns) = measure_msamples_per_sec(n, || {
        out_u8.clear();
        g711::encode_alaw_f32_into(black_box(&pcm_f32), &mut out_u8);
        black_box(&out_u8);
    });
    println!("  encode_alaw_f32_into : {msps:8.1} Msamples/s  ({ns:6.3} ns/sample)");

    let (msps, ns) = measure_msamples_per_sec(n, || {
        out_f32.clear();
        g711::decode_alaw_f32_into(black_box(&alaw), &mut out_f32);
        black_box(&out_f32);
    });
    println!("  decode_alaw_f32_into : {msps:8.1} Msamples/s  ({ns:6.3} ns/sample)");
}

fn main() {
    for &n in &[160_usize, 1_600, 65_536] {
        bench_size(n);
    }
}
