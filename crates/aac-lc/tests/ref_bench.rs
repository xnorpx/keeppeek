use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Instant;

use aac_lc::{AacLcDecoder, strip_adts_header};

fn split_adts_frames(data: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let mut pos = 0;
    while pos + 7 <= data.len() {
        assert_eq!(data[pos], 0xFF, "missing ADTS sync at byte {pos}");
        assert_eq!(data[pos + 1] & 0xF6, 0xF0, "bad ADTS header at byte {pos}");
        let frame_len = (usize::from(data[pos + 3] & 0x03) << 11)
            | (usize::from(data[pos + 4]) << 3)
            | usize::from((data[pos + 5] >> 5) & 0x07);
        assert!(
            frame_len >= 7 && pos + frame_len <= data.len(),
            "invalid ADTS frame_len {frame_len} at byte {pos}"
        );
        frames.push(&data[pos..pos + frame_len]);
        pos += frame_len;
    }
    frames
}

fn read_f32_le(path: &Path) -> Vec<f32> {
    let bytes = fs::read(path).expect("read reference f32");
    assert_eq!(bytes.len() % 4, 0);
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| f32::from_le_bytes(c))
        .collect()
}

fn streams_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("AAC_C_REF_STREAMS") {
        let path = PathBuf::from(dir);
        return path.is_dir().then_some(path);
    }
    let temp = std::env::var_os("TEMP").or_else(|| std::env::var_os("TMP"))?;
    let path = PathBuf::from(temp).join("aac-c-ref").join("streams");
    path.is_dir().then_some(path)
}

#[test]
#[ignore = "external corpus benchmark and FAAD2 conformance harness"]
fn verify_vs_faad2_and_benchmark() {
    let Some(dir) = streams_dir() else {
        eprintln!("skipping external FAAD2 benchmark: set AAC_C_REF_STREAMS to corpus directory");
        return;
    };
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read streams dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("aac"))
        .collect();
    entries.sort();
    assert!(!entries.is_empty(), "no .aac files found in {dir:?}");

    println!(
        "{:<28} {:>5} {:>2} {:>6} {:>10} {:>10} {:>10} {:>10} {:>11} {:>11}",
        "stream",
        "sr",
        "ch",
        "frames",
        "dec_ns/fr",
        "intlv_ns",
        "tot_us/fr",
        "realtime_x",
        "rms_vs_c",
        "max_vs_c"
    );

    let trials = 5usize;
    let rounds_per_trial = 20usize;
    let mut sum_dec_ns = 0.0f64;
    let mut sum_intlv_ns = 0.0f64;
    let mut stream_count = 0usize;

    for aac_path in entries {
        let name = aac_path.file_stem().unwrap().to_str().unwrap().to_owned();
        let data = fs::read(&aac_path).expect("read aac");
        let frames = split_adts_frames(&data);
        let first = strip_adts_header(frames[0]).expect("valid adts");
        let sr = first.sample_rate;
        let ch = first.channels;
        let ch_usize = usize::from(ch);

        let mut dec = AacLcDecoder::new(sr, ch).expect("init decoder");
        let mut decoded_unclamped = Vec::with_capacity(frames.len() * 1024 * ch_usize);
        let mut decoded_clamped = Vec::with_capacity(frames.len() * 1024 * ch_usize);
        for &fr in &frames {
            let buf = dec.decode(fr).expect("decode frame");
            for s in 0..buf.samples_per_channel() {
                for c in 0..ch_usize {
                    decoded_unclamped.push(buf.plane(c).unwrap()[s]);
                }
            }
            buf.copy_interleaved_f32(&mut decoded_clamped);
        }

        let ref_path = aac_path.with_extension("faad2.f32");
        let ref_pcm = read_f32_le(&ref_path);
        // FAAD2 suppresses the first MDCT priming frame (`hDecoder->frame <= 1`).
        let skip = 1024 * ch_usize;
        let compare_pcm = &decoded_unclamped[skip..];
        let compare_clamped = &decoded_clamped[skip..];
        assert_eq!(
            compare_pcm.len(),
            ref_pcm.len(),
            "sample count mismatch on {name}"
        );

        let mut sum_sq = 0.0f64;
        let mut max_err = 0.0f64;
        let mut max_clamped_err = 0.0f64;
        for ((&a, &ac), &b) in compare_pcm
            .iter()
            .zip(compare_clamped.iter())
            .zip(ref_pcm.iter())
        {
            let d = (f64::from(a) - f64::from(b)).abs();
            sum_sq = d.mul_add(d, sum_sq);
            if d > max_err {
                max_err = d;
            }
            let dc = (f64::from(ac) - f64::from(b.clamp(-1.0, 1.0))).abs();
            if dc > max_clamped_err {
                max_clamped_err = dc;
            }
        }
        let rms = (sum_sq / compare_pcm.len() as f64).sqrt();

        // Warmup
        for _ in 0..3 {
            dec.reset();
            for &fr in &frames {
                let buf = dec.decode(black_box(fr)).unwrap();
                black_box(buf.plane(0));
            }
        }

        // Benchmark decode only (median across trials)
        let mut dec_samples_ns = Vec::with_capacity(trials);
        let mut sink = 0.0f32;
        for _ in 0..trials {
            let t0 = Instant::now();
            for _ in 0..rounds_per_trial {
                dec.reset();
                for &fr in &frames {
                    let buf = dec.decode(black_box(fr)).unwrap();
                    sink += buf.plane(0).unwrap()[0];
                }
            }
            let ns = t0.elapsed().as_nanos() as f64 / (frames.len() * rounds_per_trial) as f64;
            dec_samples_ns.push(ns);
        }
        black_box(sink);
        dec_samples_ns.sort_by(f64::total_cmp);
        let dec_ns = dec_samples_ns[trials / 2];

        // Benchmark copy_interleaved_f32 directly on the last decoded buffer
        let last_buf = dec.decode(frames[frames.len() / 2]).unwrap().clone();
        let mut interleave_buf = Vec::with_capacity(1024 * ch_usize);
        let intlv_iters = 20_000usize;
        let mut intlv_samples_ns = Vec::with_capacity(trials);
        let mut sink2 = 0.0f32;
        for _ in 0..trials {
            let t1 = Instant::now();
            for _ in 0..intlv_iters {
                interleave_buf.clear();
                black_box(&last_buf).copy_interleaved_f32(&mut interleave_buf);
                sink2 += interleave_buf[0];
            }
            let ns = t1.elapsed().as_nanos() as f64 / intlv_iters as f64;
            intlv_samples_ns.push(ns);
        }
        black_box(sink2);
        intlv_samples_ns.sort_by(f64::total_cmp);
        let intlv_ns = intlv_samples_ns[trials / 2];

        let tot_ns = dec_ns + intlv_ns;
        let frame_dur_ns = 1024.0 * 1e9 / f64::from(sr);
        let rt_x = frame_dur_ns / tot_ns;

        sum_dec_ns += dec_ns;
        sum_intlv_ns += intlv_ns;
        stream_count += 1;

        println!(
            "{name:<28} {sr:>5} {ch:>2} {:>6} {dec_ns:>10.1} {intlv_ns:>10.1} {:>10.2} {rt_x:>9.0}x {rms:>11.3e} {max_err:>11.3e}",
            frames.len(),
            tot_ns / 1000.0
        );

        let is_pns_stream = name.ends_with("_pns") && !name.ends_with("_no_pns");
        if !is_pns_stream {
            assert!(rms < 1e-5, "{name}: RMS error {rms:.3e} >= 1e-5 vs FAAD2");
            assert!(
                max_err < 1e-4,
                "{name}: max error {max_err:.3e} >= 1e-4 vs FAAD2"
            );
            assert!(
                max_clamped_err < 1e-4,
                "{name}: clamped max error {max_clamped_err:.3e} >= 1e-4 vs FAAD2"
            );
        }
    }

    let avg_dec = sum_dec_ns / stream_count as f64;
    let avg_intlv = sum_intlv_ns / stream_count as f64;
    let avg_tot = avg_dec + avg_intlv;
    println!(
        "\nMEAN ACROSS {stream_count} STREAMS: dec={avg_dec:.1} ns/fr, intlv={avg_intlv:.1} ns/fr, tot={avg_tot:.1} ns/fr ({:.2} us/fr)",
        avg_tot / 1000.0
    );
}
