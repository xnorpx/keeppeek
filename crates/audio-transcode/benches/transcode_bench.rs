//! Release throughput benchmark for `audio-transcode` end-to-end and stage pipelines.

use audio_transcode::{
    AudioTranscoder, InputAudioConfig, InputCodec, OutputAudioConfig, OutputCodec,
};
use rubato::{
    Async, Fft, FixedAsync, FixedSync, Resampler, SincInterpolationParameters,
    SincInterpolationType, WindowFunction, audioadapter_buffers::direct::InterleavedSlice,
};
use std::f32::consts::TAU;
use std::hint::black_box;
use std::time::{Duration, Instant};

const WARMUP_MS: u64 = 150;
const MEASURE_MS: u64 = 450;

fn make_sine_i16(sample_rate_hz: u32, channels: usize, secs: usize) -> Vec<i16> {
    let frames = (sample_rate_hz as usize) * secs;
    let mut out = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let t = (i as f32) / (sample_rate_hz as f32);
        let s_l = (TAU * 1_100.0 * t)
            .sin()
            .mul_add(4_000.0, (TAU * 440.0 * t).sin() * 14_000.0) as i16;
        out.push(s_l);
        if channels == 2 {
            let s_r = (TAU * 1_320.0 * t)
                .sin()
                .mul_add(4_000.0, (TAU * 660.0 * t).sin() * 14_000.0) as i16;
            out.push(s_r);
        }
    }
    out
}

fn i16_to_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    bytes
}

fn i16_to_f32_bytes(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        let v = f32::from(s) / 32_768.0;
        bytes.extend_from_slice(&v.to_ne_bytes());
    }
    bytes
}

fn bench_pipeline(
    name: &str,
    input_cfg: InputAudioConfig,
    output_cfg: OutputAudioConfig,
    packets_1s: &[Vec<u8>],
) {
    let mut transcoder = AudioTranscoder::new(input_cfg, output_cfg).expect("valid config");
    let mut out_packets: Vec<Vec<u8>> = Vec::with_capacity(64);

    let warmup_end = Instant::now() + Duration::from_millis(WARMUP_MS);
    while Instant::now() < warmup_end {
        out_packets.clear();
        for pkt in packets_1s {
            transcoder
                .transcode_into(black_box(pkt), &mut out_packets)
                .expect("transcode");
        }
        black_box(&out_packets);
    }

    let start = Instant::now();
    let deadline = start + Duration::from_millis(MEASURE_MS);
    let mut iters = 0_u64;
    let mut produced = 0_usize;
    while Instant::now() < deadline {
        out_packets.clear();
        for pkt in packets_1s {
            transcoder
                .transcode_into(black_box(pkt), &mut out_packets)
                .expect("transcode");
        }
        produced = out_packets.len();
        black_box(&out_packets);
        iters += 1;
    }
    let elapsed = start.elapsed().as_secs_f64();
    let us_per_sec_audio = (elapsed / (iters as f64)) * 1e6;
    let xrt = 1e6 / us_per_sec_audio;
    println!("  {name:<44}: {us_per_sec_audio:8.1} us/s-audio  ({xrt:7.1}x RT, {produced} pkts/s)");
}

fn chunk_bytes(data: &[u8], chunk_size: usize) -> Vec<Vec<u8>> {
    data.chunks(chunk_size).map(<[u8]>::to_vec).collect()
}

fn make_opus_packets_1s(sample_rate_hz: u32, channels: u8) -> Vec<Vec<u8>> {
    let pcm = make_sine_i16(sample_rate_hz, usize::from(channels), 1);
    let bytes = i16_to_le_bytes(&pcm);
    let mut enc = AudioTranscoder::new(
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz,
            channels,
            aac_specific_config: None,
        },
        OutputAudioConfig {
            codec: OutputCodec::Opus,
            sample_rate_hz,
            channels,
            frame_duration_ms: 20,
            bitrate_bps: 32_000,
            low_delay: true,
        },
    )
    .expect("opus pre-encode");
    let mut pkts = Vec::new();
    for chunk in bytes.chunks(((sample_rate_hz as usize) / 50) * usize::from(channels) * 2) {
        enc.transcode_into(chunk, &mut pkts).expect("encode");
    }
    pkts
}

fn main() {
    println!("=== End-to-End Audio Transcode Pipelines (1s audio in 20ms packets) ===");

    // 1. G.711 u-law 8kHz mono -> HomeKit Opus 16kHz mono
    let pcm_8k_m = make_sine_i16(8_000, 1, 1);
    let mut ulaw_8k = Vec::with_capacity(8_000);
    g711::encode_ulaw_into(&pcm_8k_m, &mut ulaw_8k);
    let ulaw_8k_pkts = chunk_bytes(&ulaw_8k, 160);
    bench_pipeline(
        "G711-ulaw 8k mono -> Opus 16k mono",
        InputAudioConfig {
            codec: InputCodec::G711Ulaw,
            sample_rate_hz: 8_000,
            channels: 1,
            aac_specific_config: None,
        },
        OutputAudioConfig::homekit_opus(16_000, 24),
        &ulaw_8k_pkts,
    );

    // 2. G.711 A-law 8kHz mono -> Opus 24kHz mono
    let mut alaw_8k = Vec::with_capacity(8_000);
    g711::encode_alaw_into(&pcm_8k_m, &mut alaw_8k);
    let alaw_8k_pkts = chunk_bytes(&alaw_8k, 160);
    bench_pipeline(
        "G711-alaw 8k mono -> Opus 24k mono",
        InputAudioConfig {
            codec: InputCodec::G711Alaw,
            sample_rate_hz: 8_000,
            channels: 1,
            aac_specific_config: None,
        },
        OutputAudioConfig::homekit_opus(24_000, 32),
        &alaw_8k_pkts,
    );

    // 3. AAC-LC 48kHz mono -> HomeKit Opus 16kHz mono (47 frames ~1.003s)
    let aac_pkts: Vec<Vec<u8>> = (0..47).map(|_| vec![0x00_u8, 0x00, 0x00, 0x07]).collect();
    bench_pipeline(
        "AAC-LC 48k mono -> Opus 16k mono",
        InputAudioConfig {
            codec: InputCodec::AacLc,
            sample_rate_hz: 48_000,
            channels: 1,
            aac_specific_config: Some(vec![0x11, 0x88]),
        },
        OutputAudioConfig::homekit_opus(16_000, 24),
        &aac_pkts,
    );

    // 4. Stereo 44.1kHz PCM -> Mono 16kHz Opus
    let pcm_44k_s = make_sine_i16(44_100, 2, 1);
    let pcm_44k_s_pkts = chunk_bytes(&i16_to_le_bytes(&pcm_44k_s), 882 * 4);
    bench_pipeline(
        "PCM-S16 44.1k stereo -> Opus 16k mono",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 44_100,
            channels: 2,
            aac_specific_config: None,
        },
        OutputAudioConfig::homekit_opus(16_000, 24),
        &pcm_44k_s_pkts,
    );

    // 5. Mono 44.1kHz PCM -> Mono 48kHz Opus
    let pcm_44k_m = make_sine_i16(44_100, 1, 1);
    let pcm_44k_m_pkts = chunk_bytes(&i16_to_le_bytes(&pcm_44k_m), 882 * 2);
    bench_pipeline(
        "PCM-S16 44.1k mono -> Opus 48k mono",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 44_100,
            channels: 1,
            aac_specific_config: None,
        },
        OutputAudioConfig::opus_for_input_rate(44_100, 1, 32),
        &pcm_44k_m_pkts,
    );

    // 6. Stereo 48kHz PCM -> Stereo 48kHz Opus (pass-through resampler)
    let pcm_48k_s = make_sine_i16(48_000, 2, 1);
    let pcm_48k_s_pkts = chunk_bytes(&i16_to_le_bytes(&pcm_48k_s), 960 * 4);
    bench_pipeline(
        "PCM-S16 48k stereo -> Opus 48k stereo",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 48_000,
            channels: 2,
            aac_specific_config: None,
        },
        OutputAudioConfig::opus_for_input_rate(48_000, 2, 64),
        &pcm_48k_s_pkts,
    );

    // 7. Opus 48kHz mono -> G.711 u-law 8kHz mono
    let opus_48k_pkts = make_opus_packets_1s(48_000, 1);
    bench_pipeline(
        "Opus 48k mono -> G711-ulaw 8k mono",
        InputAudioConfig {
            codec: InputCodec::Opus,
            sample_rate_hz: 48_000,
            channels: 1,
            aac_specific_config: None,
        },
        OutputAudioConfig {
            codec: OutputCodec::G711Ulaw,
            sample_rate_hz: 8_000,
            channels: 1,
            frame_duration_ms: 20,
            bitrate_bps: 0,
            low_delay: true,
        },
        &opus_48k_pkts,
    );

    println!("\n=== Resampler & Glue Stage Pipelines (no Opus/AAC codec) ===");

    let pcm_8k_m_pkts = chunk_bytes(&i16_to_le_bytes(&pcm_8k_m), 160 * 2);
    let pcm_48k_m = make_sine_i16(48_000, 1, 1);
    let pcm_48k_m_pkts = chunk_bytes(&i16_to_le_bytes(&pcm_48k_m), 960 * 2);
    let pcm_f32_48k_s_pkts = chunk_bytes(&i16_to_f32_bytes(&pcm_48k_s), 960 * 8);
    let pcm_32k_m = make_sine_i16(32_000, 1, 1);
    let pcm_32k_m_pkts = chunk_bytes(&i16_to_le_bytes(&pcm_32k_m), 640 * 2);
    let pcm_22k_m = make_sine_i16(22_050, 1, 1);
    let pcm_22k_m_pkts = chunk_bytes(&i16_to_le_bytes(&pcm_22k_m), 441 * 2);

    let pcm_out = |sr: u32, ch: u8, codec: OutputCodec| OutputAudioConfig {
        codec,
        sample_rate_hz: sr,
        channels: ch,
        frame_duration_ms: 20,
        bitrate_bps: 0,
        low_delay: true,
    };

    bench_pipeline(
        "G711-ulaw 8k mono -> PCM-S16 16k mono (2x)",
        InputAudioConfig {
            codec: InputCodec::G711Ulaw,
            sample_rate_hz: 8_000,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(16_000, 1, OutputCodec::PcmS16Le),
        &ulaw_8k_pkts,
    );

    bench_pipeline(
        "PCM-S16 8k mono -> PCM-S16 48k mono (6x)",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 8_000,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(48_000, 1, OutputCodec::PcmS16Le),
        &pcm_8k_m_pkts,
    );

    bench_pipeline(
        "PCM-S16 48k mono -> G711-ulaw 8k mono (1/6)",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 48_000,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(8_000, 1, OutputCodec::G711Ulaw),
        &pcm_48k_m_pkts,
    );

    bench_pipeline(
        "PCM-S16 48k mono -> G711-alaw 16k mono (1/3)",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 48_000,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(16_000, 1, OutputCodec::G711Alaw),
        &pcm_48k_m_pkts,
    );

    bench_pipeline(
        "PCM-F32 48k stereo -> PCM-S16 16k mono",
        InputAudioConfig {
            codec: InputCodec::PcmF32,
            sample_rate_hz: 48_000,
            channels: 2,
            aac_specific_config: None,
        },
        pcm_out(16_000, 1, OutputCodec::PcmS16Le),
        &pcm_f32_48k_s_pkts,
    );

    bench_pipeline(
        "PCM-S16 48k stereo -> PCM-S16 16k stereo",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 48_000,
            channels: 2,
            aac_specific_config: None,
        },
        pcm_out(16_000, 2, OutputCodec::PcmS16Le),
        &pcm_48k_s_pkts,
    );

    bench_pipeline(
        "PCM-S16 44.1k mono -> PCM-S16 48k mono",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 44_100,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(48_000, 1, OutputCodec::PcmS16Le),
        &pcm_44k_m_pkts,
    );

    bench_pipeline(
        "PCM-S16 44.1k stereo -> PCM-S16 16k mono",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 44_100,
            channels: 2,
            aac_specific_config: None,
        },
        pcm_out(16_000, 1, OutputCodec::PcmS16Le),
        &pcm_44k_s_pkts,
    );

    bench_pipeline(
        "PCM-S16 32k mono -> PCM-S16 48k mono (3/2)",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 32_000,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(48_000, 1, OutputCodec::PcmS16Le),
        &pcm_32k_m_pkts,
    );

    bench_pipeline(
        "PCM-S16 22.05k mono -> PCM-S16 24k mono",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 22_050,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(24_000, 1, OutputCodec::PcmS16Le),
        &pcm_22k_m_pkts,
    );

    bench_pipeline(
        "PCM-S16 48k stereo -> PCM-S16 48k mono (mix)",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 48_000,
            channels: 2,
            aac_specific_config: None,
        },
        pcm_out(48_000, 1, OutputCodec::PcmS16Le),
        &pcm_48k_s_pkts,
    );

    bench_pipeline(
        "PCM-S16 48k mono -> PCM-S16 48k stereo (dup)",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 48_000,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(48_000, 2, OutputCodec::PcmS16Le),
        &pcm_48k_m_pkts,
    );

    bench_pipeline(
        "PCM-S16 48k mono -> G711-ulaw 48k mono (enc)",
        InputAudioConfig {
            codec: InputCodec::PcmS16Le,
            sample_rate_hz: 48_000,
            channels: 1,
            aac_specific_config: None,
        },
        pcm_out(48_000, 1, OutputCodec::G711Ulaw),
        &pcm_48k_m_pkts,
    );

    println!("\n=== Direct Rubato Baseline Reference (resampler-only, 1s audio) ===");
    for &(in_r, out_r, ch) in &[
        (8_000_u32, 16_000_u32, 1_usize),
        (8_000, 48_000, 1),
        (48_000, 16_000, 1),
        (48_000, 8_000, 1),
        (48_000, 16_000, 2),
        (44_100, 48_000, 1),
        (44_100, 16_000, 1),
        (32_000, 48_000, 1),
        (22_050, 24_000, 1),
    ] {
        bench_rubato_only(in_r, out_r, ch);
    }
}

fn bench_rubato_only(in_rate_hz: u32, out_rate_hz: u32, ch: usize) {
    let mut resampler: Box<dyn Resampler<f32>> = match Fft::<f32>::new(
        in_rate_hz as usize,
        out_rate_hz as usize,
        256,
        ch,
        FixedSync::Input,
    ) {
        Ok(fft) => Box::new(fft),
        Err(_) => {
            let ratio = f64::from(out_rate_hz) / f64::from(in_rate_hz);
            let params = SincInterpolationParameters::new(128, WindowFunction::Blackman2)
                .oversampling_factor(128)
                .interpolation(SincInterpolationType::Linear);
            Box::new(
                Async::<f32>::new_sinc(ratio, 1.1, &params, 256, ch, FixedAsync::Input)
                    .expect("rubato init"),
            )
        }
    };
    let samples: Vec<f32> = make_sine_i16(in_rate_hz, ch, 1)
        .into_iter()
        .map(|s| f32::from(s) / 32_768.0)
        .collect();
    let in_frames = resampler.input_frames_max();
    let out_frames = resampler.output_frames_max();
    let mut out_buf = vec![0.0_f32; out_frames * ch];

    let mut run_1s = || {
        let mut pos = 0_usize;
        let mut total_out = 0_usize;
        while pos + in_frames * ch <= samples.len() {
            let needed = resampler.input_frames_next();
            if pos + needed * ch > samples.len() {
                break;
            }
            let in_ad = InterleavedSlice::new(&samples[pos..pos + needed * ch], ch, needed)
                .expect("in adapter");
            let mut out_ad =
                InterleavedSlice::new_mut(&mut out_buf, ch, out_frames).expect("out adapter");
            let (_, prod) = resampler
                .process_into_buffer(&in_ad, &mut out_ad, None)
                .expect("process");
            total_out += prod;
            pos += needed * ch;
        }
        black_box(total_out);
    };

    let warmup_end = Instant::now() + Duration::from_millis(WARMUP_MS);
    while Instant::now() < warmup_end {
        run_1s();
    }
    let start = Instant::now();
    let deadline = start + Duration::from_millis(MEASURE_MS);
    let mut iters = 0_u64;
    while Instant::now() < deadline {
        run_1s();
        iters += 1;
    }
    let us = (start.elapsed().as_secs_f64() / (iters as f64)) * 1e6;
    let xrt = 1e6 / us;
    let label = format!("rubato {in_rate_hz}->{out_rate_hz} ({ch}ch)");
    println!("  {label:<44}: {us:8.1} us/s-audio  ({xrt:7.1}x RT)");
}
