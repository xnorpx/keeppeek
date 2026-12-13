use bytes::Bytes;
use keeppeek::{
    buffer_pool,
    config::StorageToml,
    keeppeek::StreamKind,
    storage::{
        MediaFrame, RecordingCatalog, RecordingFrame, StorageConfig, StorageEngine, VideoCodec,
        VideoFrame,
        benchmark::{
            RecordingCoverageCorpusConfig, build_recording_coverage_corpus,
            measure_recording_coverage,
        },
        nal,
        short_term::ShortTermBuffer,
    },
    webrtc::{Source, WebRtc},
};
use mp4::{
    AvcConfig, FourCC, FragmentedMp4Writer, MediaConfig, Mp4Config, Mp4Sample, TrackConfig,
    TrackType,
};
use plurality::Pool;
use retina::{
    PacketContext, Timestamp,
    codec::{CodecItem, Depacketizer},
    rtp::ReceivedPacketBuilder,
    rtsp::{inputs::Contiguous, parse::Parser},
};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy, without_recording};
use seismograph::snapshot::{EventBufferDisposition, SnapshotOptions, Symbol, decode};
use seismograph::{recorder, snapshot};
use seismograph_rallocator::{
    callers::{Callers, EventKind},
    events::callers,
    snapshot::{BackendState, decode as decode_allocator_state},
    source as allocator_source,
};
use std::{
    collections::HashMap,
    env,
    fs::{create_dir_all, remove_dir_all},
    io::Cursor,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    path::PathBuf,
    sync::{Arc, mpsc::sync_channel},
    time::{Duration, Instant},
};
use str0m::{
    Candidate, Event, Input, Output, Rtc, RtcConfig,
    media::{Direction, MediaKind, MediaTime},
    net::Receive,
};

rallocator::rallocator!(backend = dynamic, default = snmalloc);

const BUFFER_CAPACITY_PER_THREAD: usize = 1_048_576;
const TOP_CALLERS_LIMIT: usize = 15;

struct SiteStats {
    alloc_count: u64,
    realloc_count: u64,
    alloc_bytes: u64,
    live_count: u64,
    live_bytes: u64,
}

impl SiteStats {
    const fn new() -> Self {
        Self {
            alloc_count: 0,
            realloc_count: 0,
            alloc_bytes: 0,
            live_count: 0,
            live_bytes: 0,
        }
    }
}

fn main() {
    let personality = env::var("RALLOCATOR_DYNAMIC_PERSONALITY")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "default(snmalloc)".to_owned());
    let backtraces = env::var("KEEPPEEK_MEM_BACKTRACES")
        .map(|value| !matches!(value.trim(), "0" | "false" | "FALSE"))
        .unwrap_or(true);
    let filter = env::var("KEEPPEEK_MEM_WORKLOAD").ok();

    println!(
        "KeepPeek Seismograph Memory Allocation Benchmark (personality={personality}, backtraces={backtraces})"
    );
    println!("{}", "=".repeat(96));

    run_selected(
        &filter,
        "nal_and_mp4_mux",
        backtraces,
        bench_nal_and_mp4_mux,
    );
    run_selected(
        &filter,
        "storage_engine_ingest",
        backtraces,
        bench_storage_engine_ingest,
    );
    run_selected(
        &filter,
        "recording_admission",
        backtraces,
        bench_recording_admission,
    );
    run_selected(&filter, "webrtc_publish", backtraces, bench_webrtc_publish);
    run_selected(
        &filter,
        "retina_rtsp_and_rtp",
        backtraces,
        bench_retina_rtsp_and_rtp,
    );
    run_selected(
        &filter,
        "recording_coverage_query",
        backtraces,
        bench_recording_coverage_query,
    );
    run_selected(
        &filter,
        "str0m_rtp_transmit_no_recycle",
        backtraces,
        bench_str0m_rtp_transmit_no_recycle,
    );
    run_selected(
        &filter,
        "str0m_rtp_transmit_recycle",
        backtraces,
        bench_str0m_rtp_transmit_recycle,
    );
    run_selected(
        &filter,
        "cross_thread_frames_unpooled",
        backtraces,
        bench_cross_thread_frames_unpooled,
    );
    run_selected(
        &filter,
        "cross_thread_frames_pooled",
        backtraces,
        bench_cross_thread_frames_pooled,
    );
}

fn run_selected(filter: &Option<String>, name: &str, backtraces: bool, workload: fn()) {
    if filter
        .as_deref()
        .is_some_and(|wanted| !name.contains(wanted))
    {
        return;
    }
    profile_workload(name, backtraces, workload);
}

fn profile_workload(name: &str, backtraces: bool, workload: fn()) {
    without_recording(workload);

    let policy = Policy::enabled().capture_backtraces(backtraces);
    recorder(
        Configuration::new()
            .event_capacity_per_thread(EventBufferCapacity::new(BUFFER_CAPACITY_PER_THREAD))
            .allocations(policy),
    );
    let started = Instant::now();
    workload();
    let elapsed = started.elapsed();

    let capture = snapshot(SnapshotOptions::default().event_buffers(EventBufferDisposition::Stop))
        .expect("seismograph snapshot must capture");
    without_recording(|| report_snapshot(name, elapsed, backtraces, capture.as_bytes()));
}

fn report_snapshot(name: &str, elapsed: Duration, backtraces: bool, bytes: &[u8]) {
    let decoded = decode(bytes).expect("seismograph snapshot must decode");
    let projected = callers(&decoded.events);
    let totals = summarize_callers(&projected);

    println!(
        "\n[{name}] wall={:.2}ms snapshot_bytes={} total_events={} lost_events={} capture_ms={:.2}",
        elapsed.as_secs_f64() * 1_000.0,
        bytes.len(),
        projected.total_events,
        projected.lost_events,
        decoded.capture_duration.as_secs_f64() * 1_000.0,
    );
    println!(
        "  allocs={} alloc_bytes={} ({:.2} MiB) reallocs={} realloc_bytes={} deallocs={} unmatched_live={} unmatched_bytes={} ({:.2} MiB)",
        totals.alloc_count,
        totals.alloc_bytes,
        totals.alloc_bytes as f64 / 1_048_576.0,
        totals.realloc_count,
        totals.realloc_bytes,
        totals.dealloc_count,
        totals.live_count,
        totals.live_bytes,
        totals.live_bytes as f64 / 1_048_576.0,
    );
    print_backend_state(&decoded.sources);
    if backtraces {
        print_top_call_sites(&projected, &decoded.symbols);
    }
}

struct CallerTotals {
    alloc_count: u64,
    realloc_count: u64,
    dealloc_count: u64,
    alloc_bytes: u64,
    realloc_bytes: u64,
    live_count: u64,
    live_bytes: u64,
}

fn summarize_callers(projected: &Callers) -> CallerTotals {
    let mut totals = CallerTotals {
        alloc_count: 0,
        realloc_count: 0,
        dealloc_count: 0,
        alloc_bytes: 0,
        realloc_bytes: 0,
        live_count: 0,
        live_bytes: 0,
    };
    let mut deallocated = std::collections::HashSet::with_capacity(projected.events.len() / 2);
    for event in &projected.events {
        if event.kind == EventKind::Deallocated {
            deallocated.insert(event.allocation_id);
        }
    }
    for event in &projected.events {
        match event.kind {
            EventKind::Allocated => {
                totals.alloc_count += 1;
                totals.alloc_bytes += event.size;
                if !deallocated.contains(&event.allocation_id) {
                    totals.live_count += 1;
                    totals.live_bytes += event.resized_size.unwrap_or(event.size);
                }
            }
            EventKind::Reallocated => {
                totals.realloc_count += 1;
                totals.realloc_bytes += event.size;
                if !event.allocation_recorded && !deallocated.contains(&event.allocation_id) {
                    totals.live_count += 1;
                    totals.live_bytes += event.resized_size.unwrap_or(event.size);
                }
            }
            EventKind::Deallocated => {
                totals.dealloc_count += 1;
            }
            _ => {}
        }
    }
    totals
}

fn print_backend_state(sources: &[seismograph::snapshot::SourceSnapshot]) {
    for src in sources {
        if src.id != allocator_source::ID && src.id != allocator_source::MIMALLOC_ID {
            continue;
        }
        if let Ok(state) = decode_allocator_state(&src.data) {
            match state.backend {
                BackendState::Snmalloc(sn) => {
                    println!(
                        "  backend=snmalloc owners={} reserved_bytes={} pagemap_reserved={} range_classes={}",
                        sn.owners.len(),
                        sn.global.reserved_bytes,
                        sn.global.pagemap_reserved_bytes,
                        sn.global.ranges.counts.len(),
                    );
                }
                BackendState::Mimalloc(mi) => {
                    println!(
                        "  backend=mimalloc owners={} arenas={} reserved_bytes={} committed_bytes={} metadata_bytes={} os_committed={}",
                        mi.owners.len(),
                        mi.global.arena_count,
                        mi.global.reserved_bytes,
                        mi.global.committed_bytes,
                        mi.global.metadata_bytes,
                        mi.global.os_committed_bytes,
                    );
                }
            }
        }
    }
}

fn print_top_call_sites(projected: &Callers, symbols: &[Symbol]) {
    let symbol_map: HashMap<u64, &Symbol> = symbols
        .iter()
        .map(|symbol| (symbol.address.get(), symbol))
        .collect();
    let mut deallocated = std::collections::HashSet::with_capacity(projected.events.len() / 2);
    for event in &projected.events {
        if event.kind == EventKind::Deallocated {
            deallocated.insert(event.allocation_id);
        }
    }

    let mut by_site: HashMap<String, SiteStats> = HashMap::new();
    for event in &projected.events {
        if !matches!(event.kind, EventKind::Allocated | EventKind::Reallocated) {
            continue;
        }
        let site = format_call_site(&event.call_stack, &symbol_map);
        let entry = by_site.entry(site).or_insert_with(SiteStats::new);
        match event.kind {
            EventKind::Allocated => {
                entry.alloc_count += 1;
                entry.alloc_bytes += event.size;
                if !deallocated.contains(&event.allocation_id) {
                    entry.live_count += 1;
                    entry.live_bytes += event.resized_size.unwrap_or(event.size);
                }
            }
            EventKind::Reallocated => {
                entry.realloc_count += 1;
                let delta = event.reallocation.map_or(event.size, |resize| {
                    event.size.saturating_sub(resize.old_size)
                });
                entry.alloc_bytes += delta;
                if !event.allocation_recorded && !deallocated.contains(&event.allocation_id) {
                    entry.live_count += 1;
                    entry.live_bytes += event.resized_size.unwrap_or(event.size);
                }
            }
            EventKind::Deallocated => {}
            _ => {}
        }
    }

    let mut ranked: Vec<(String, SiteStats)> = by_site.into_iter().collect();
    ranked.sort_by(|left, right| {
        right
            .1
            .alloc_bytes
            .cmp(&left.1.alloc_bytes)
            .then_with(|| right.1.alloc_count.cmp(&left.1.alloc_count))
    });
    println!("  Top allocating call sites (by bytes allocated):");
    for (idx, (site, stats)) in ranked.into_iter().take(TOP_CALLERS_LIMIT).enumerate() {
        println!(
            "    {:2}. {:>9} B | allocs={:<7} reallocs={:<6} live={} B ({}) | {site}",
            idx + 1,
            stats.alloc_bytes,
            stats.alloc_count,
            stats.realloc_count,
            stats.live_bytes,
            stats.live_count,
        );
    }
}

fn format_call_site(stack: &[u64], symbols: &HashMap<u64, &Symbol>) -> String {
    let mut chosen = Vec::with_capacity(2);
    for addr in stack {
        let label = symbols
            .get(addr)
            .and_then(|sym| sym.name.as_deref())
            .map(simplify_symbol);
        if let Some(name) = label {
            if is_allocator_wrapper(&name) {
                continue;
            }
            let loc = symbols
                .get(addr)
                .and_then(|sym| sym.filename.as_deref().zip(sym.line))
                .map(|(file, line)| format!(" ({file}:{line})"))
                .unwrap_or_default();
            chosen.push(format!("{name}{loc}"));
            if chosen.len() == 2 {
                break;
            }
        }
    }
    if chosen.is_empty() {
        stack
            .first()
            .map_or_else(|| "<empty stack>".to_owned(), |addr| format!("0x{addr:x}"))
    } else {
        chosen.join(" <- ")
    }
}

fn simplify_symbol(raw: &str) -> String {
    if let Some((prefix, _hash)) = raw.rsplit_once("::h")
        && prefix.len() > 2
    {
        return prefix.to_owned();
    }
    raw.to_owned()
}

fn is_allocator_wrapper(name: &str) -> bool {
    name.starts_with("rallocator::")
        || name.starts_with("<rallocator::")
        || name.starts_with("seismograph::")
        || name.starts_with("alloc::alloc::")
        || name.starts_with("__rust_alloc")
        || name.starts_with("__rdl_")
        || name.contains("GlobalAlloc::")
        || name.starts_with("std::sys::backtrace")
        || name.starts_with("backtrace::")
}

fn sample_sps() -> Vec<u8> {
    vec![0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40]
}

fn sample_pps() -> Vec<u8> {
    vec![0x68, 0xce, 0x3c, 0x80]
}

fn sample_keyframe_annexb(payload_len: usize) -> Vec<u8> {
    let sps = sample_sps();
    let pps = sample_pps();
    let mut out = Vec::with_capacity(sps.len() + pps.len() + payload_len + 16);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(&sps);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(&pps);
    out.extend_from_slice(&[0, 0, 0, 1, 0x65]);
    out.resize(out.len() + payload_len, 0x42);
    out
}

fn sample_pframe_annexb(payload_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload_len + 5);
    out.extend_from_slice(&[0, 0, 0, 1, 0x41]);
    out.resize(out.len() + payload_len, 0x24);
    out
}

fn sample_h265_keyframe_avcc() -> Vec<u8> {
    let mut out = Vec::new();
    for nal in [
        &[0x40u8, 0x01, 0xAA][..],
        &[0x42, 0x01, 0xBB],
        &[0x44, 0x01, 0xCC],
        &[0x26, 0x01, 0xDD],
    ] {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

fn bench_nal_and_mp4_mux() {
    let key_annexb = sample_keyframe_annexb(16 * 1024);
    let p_annexb = sample_pframe_annexb(2 * 1024);
    let h265_avcc = sample_h265_keyframe_avcc();

    let mp4_config = Mp4Config {
        major_brand: FourCC::from(*b"iso6"),
        minor_version: 1,
        compatible_brands: vec![FourCC::from(*b"iso6"), FourCC::from(*b"isom")],
        timescale: 1_000,
    };
    let track = TrackConfig {
        track_type: TrackType::Video,
        timescale: 90_000,
        language: "und".to_owned(),
        media_conf: MediaConfig::AvcConfig(AvcConfig {
            width: 1920,
            height: 1080,
            seq_param_set: sample_sps(),
            pic_param_set: sample_pps(),
        }),
    };

    let mut writer = FragmentedMp4Writer::write_start(
        Cursor::new(Vec::with_capacity(2 * 1024 * 1024)),
        &mp4_config,
        &[track],
    )
    .expect("fragmented writer start");
    let mut avcc_scratch = Vec::with_capacity(32 * 1024);
    let mut annexb_scratch = Vec::with_capacity(32 * 1024);

    for index in 0..300u64 {
        let is_key = index % 30 == 0;
        let annexb = if is_key { &key_annexb } else { &p_annexb };
        nal::annexb_to_avcc_into(annexb, &mut avcc_scratch);
        if is_key {
            std::hint::black_box(nal::extract_h264_sps_pps_slices(&avcc_scratch));
            std::hint::black_box(nal::extract_h265_param_slices(&h265_avcc));
            if index > 0 {
                std::hint::black_box(writer.flush_fragment().expect("flush fragment"));
            }
        }
        nal::avcc_to_annexb_into(&avcc_scratch, &mut annexb_scratch);
        std::hint::black_box(annexb_scratch.len());
        writer
            .write_sample(
                1,
                Mp4Sample {
                    start_time: index * 3_000,
                    duration: 3_000,
                    rendering_offset: 0,
                    is_sync: is_key,
                    bytes: Bytes::copy_from_slice(&avcc_scratch),
                },
            )
            .expect("write video sample");
    }
    std::hint::black_box(writer.write_end().expect("write end"));
}

fn bench_storage_engine_ingest() {
    let root = bench_temp_dir("storage-engine-ingest");
    let (catalog, engine, key_avcc, p_avcc) = without_recording(|| {
        let _ = remove_dir_all(&root);
        create_dir_all(&root).unwrap();
        let storage_toml: StorageToml = toml::from_str(&format!(
            "medium_term_path = {root:?}\n\
             long_term_path = {root:?}\n\
             recording_catalog_path = {:?}\n\
             event_thumbnail_path = {:?}\n\
             short_term_secs = 2\n\
             medium_term_secs = 2\n\
             flush_interval_secs = 1\n\
             long_term_max_gb = 0\n\
             minimum_free_gb = 1\n\
             warning_free_gb = 1\n\
             critical_free_gb = 1\n\
             cleanup_hysteresis_gb = 1\n",
            root.join("recordings.db"),
            root.join(".event-thumbnails"),
        ))
        .unwrap();
        let config = StorageConfig::from_toml(&storage_toml);
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let engine = StorageEngine::start_with_catalog(config, catalog.handle());
        let key_avcc = Bytes::from(nal::annexb_to_avcc(&sample_keyframe_annexb(8 * 1024)));
        let p_avcc = Bytes::from(nal::annexb_to_avcc(&sample_pframe_annexb(1024)));
        (catalog, engine, key_avcc, p_avcc)
    });
    let start = Instant::now();

    for index in 0..120u64 {
        let is_key = index % 30 == 0;
        let data = if is_key {
            key_avcc.clone()
        } else {
            p_avcc.clone()
        };
        for stream in ["cam-0/main", "cam-0/sub", "cam-1/main", "cam-1/sub"] {
            engine.ingest(
                stream,
                RecordingFrame {
                    received_at: start + Duration::from_millis(index * 40),
                    timestamp: Some(Duration::from_millis(index * 40)),
                    source_rtp: None,
                    frame: MediaFrame::Video(VideoFrame {
                        codec: VideoCodec::H264,
                        is_keyframe: is_key,
                        width: 1280,
                        height: 720,
                        data: data.clone(),
                    }),
                },
            );
        }
    }

    engine.shutdown();
    without_recording(|| {
        catalog.shutdown();
        let _ = remove_dir_all(root);
    });
}

fn bench_recording_admission() {
    let key_avcc = Bytes::from(nal::annexb_to_avcc(&sample_keyframe_annexb(8 * 1024)));
    let p_avcc = Bytes::from(nal::annexb_to_avcc(&sample_pframe_annexb(1024)));
    let start = Instant::now();
    let mut buffers: Vec<ShortTermBuffer> = (0..16)
        .map(|_| ShortTermBuffer::new(Duration::from_secs(2)))
        .collect();

    for index in 0..300u64 {
        let is_keyframe = index % 30 == 0;
        let received_at = start + Duration::from_millis(index * 40);
        let data = if is_keyframe {
            key_avcc.clone()
        } else {
            p_avcc.clone()
        };
        for buf in &mut buffers {
            buf.push(RecordingFrame {
                received_at,
                timestamp: Some(Duration::from_millis(index * 40)),
                source_rtp: None,
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H264,
                    is_keyframe,
                    width: 1280,
                    height: 720,
                    data: data.clone(),
                }),
            });
            if index > 60 && index % 30 == 0 {
                let cutoff = received_at - Duration::from_secs(2);
                std::hint::black_box(buf.drain_before(cutoff));
            }
        }
    }
}

fn bench_webrtc_publish() {
    let rtc = WebRtc::new();
    let publisher = rtc.live();
    let key_avcc = Bytes::from(nal::annexb_to_avcc(&sample_keyframe_annexb(8 * 1024)));
    let p_avcc = Bytes::from(nal::annexb_to_avcc(&sample_pframe_annexb(1024)));
    let start = Instant::now();

    for frame_idx in 0..120u64 {
        let is_key = frame_idx % 30 == 0;
        let data = if is_key {
            key_avcc.clone()
        } else {
            p_avcc.clone()
        };
        let ts = Some(Duration::from_millis(frame_idx * 33));
        let at = start + Duration::from_millis(frame_idx * 33);
        for cam in 1..=16u8 {
            let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, cam));
            for stream in [StreamKind::Main, StreamKind::Sub] {
                publisher.publish(
                    Source {
                        camera_ip: ip,
                        stream,
                    },
                    VideoCodec::H264,
                    is_key,
                    at,
                    ts,
                    data.clone(),
                );
            }
        }
    }
    rtc.shutdown();
}

fn bench_retina_rtsp_and_rtp() {
    let mut parser = Parser::default();
    let mut wire = Vec::with_capacity(128 * 1024);
    let rtp_payload = vec![0x41u8; 96];
    wire.extend_from_slice(b"RTSP/1.0 200 OK\r\nCSeq: 1\r\nSession: 123456\r\n\r\n");
    for seq in 0..400u16 {
        let len = (12 + rtp_payload.len()) as u16;
        wire.extend_from_slice(&[b'$', 0x00, (len >> 8) as u8, len as u8]);
        wire.extend_from_slice(&[
            0x80,
            96 | 0x80,
            (seq >> 8) as u8,
            seq as u8,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            42,
        ]);
        wire.extend_from_slice(&rtp_payload);
    }

    let mut input = Contiguous::new(&wire, false);
    while let Some((msg, body)) = parser.feed(&mut input).expect("valid RTSP stream") {
        std::hint::black_box((msg, body.len()));
    }

    let mut depkt = Depacketizer::new(
        "video",
        "h264",
        90_000,
        None,
        Some("packetization-mode=1; sprop-parameter-sets=Z0IAH+WIaEA=,aM48gA=="),
    )
    .expect("H264 depacketizer");

    let clock = NonZeroU32::new(90_000).unwrap();
    let base_ts = Timestamp::new(90_000, clock, 0).unwrap();
    let fua_start: Vec<u8> = std::iter::once(28 | 0x40)
        .chain(std::iter::once(0x80 | 0x05))
        .chain(std::iter::repeat_n(0xAA, 1_100))
        .collect();
    let fua_end: Vec<u8> = std::iter::once(28 | 0x40)
        .chain(std::iter::once(0x40 | 0x05))
        .chain(std::iter::repeat_n(0xBB, 800))
        .collect();

    let mut seq = 1u16;
    for frame in 0..500u16 {
        let ts = base_ts.try_add(u32::from(frame) * 3_000).unwrap();
        let pkt1 = ReceivedPacketBuilder {
            ctx: PacketContext::dummy(),
            stream_id: 0,
            sequence_number: seq,
            timestamp: ts,
            payload_type: 96,
            ssrc: 42,
            mark: false,
            loss: 0,
        }
        .build(fua_start.iter().copied())
        .unwrap();
        seq = seq.wrapping_add(1);
        depkt.push(pkt1).unwrap();

        let pkt2 = ReceivedPacketBuilder {
            ctx: PacketContext::dummy(),
            stream_id: 0,
            sequence_number: seq,
            timestamp: ts,
            payload_type: 96,
            ssrc: 42,
            mark: true,
            loss: 0,
        }
        .build(fua_end.iter().copied())
        .unwrap();
        seq = seq.wrapping_add(1);
        depkt.push(pkt2).unwrap();

        while let Some(item) = depkt.pull() {
            let Ok(CodecItem::VideoFrame(vf)) = item else {
                continue;
            };
            std::hint::black_box(vf.data().len());
        }
    }
}

fn bench_recording_coverage_query() {
    let root = bench_temp_dir("recording-coverage-query");
    let _ = remove_dir_all(&root);
    create_dir_all(&root).unwrap();
    let config = RecordingCoverageCorpusConfig {
        catalog_path: root.join("recordings.db"),
        camera_count: 16,
        day_count: 7,
        start_time_ms: 1_700_000_000_000,
    };
    without_recording(|| {
        build_recording_coverage_corpus(&config).expect("seed coverage corpus");
    });
    let report = measure_recording_coverage(&config, 5).expect("measure coverage");
    std::hint::black_box(report);
    let _ = remove_dir_all(root);
}

fn bench_str0m_rtp_transmit_no_recycle() {
    bench_str0m_rtp_transmit(false);
}

fn bench_str0m_rtp_transmit_recycle() {
    bench_str0m_rtp_transmit(true);
}

fn str0m_bench_config() -> RtcConfig {
    #[cfg(all(target_os = "macos", feature = "macos-test-aws-crypto"))]
    let provider = {
        use str0m_apple_crypto as _;
        str0m_aws_lc_rs::default_provider()
    };
    #[cfg(all(target_os = "macos", not(feature = "macos-test-aws-crypto")))]
    let provider = str0m_apple_crypto::default_provider();
    #[cfg(not(target_os = "macos"))]
    let provider = str0m::crypto::from_feature_flags();

    RtcConfig::new()
        .set_crypto_provider(Arc::new(provider))
        .set_snap_enabled(true)
        .clear_codecs()
        .enable_h264(true)
}

fn exchange_str0m_packets(
    from: &mut Rtc,
    to: &mut Rtc,
    source: SocketAddr,
    destination: SocketAddr,
    now: Instant,
    use_recycle: bool,
    connected: &mut bool,
) {
    loop {
        match from.poll_output().unwrap() {
            Output::Timeout(_) => break,
            Output::Event(Event::Connected) => *connected = true,
            Output::Event(_) => {}
            Output::Transmit(tx) => {
                to.handle_input(Input::Receive(
                    now,
                    Receive {
                        proto: tx.proto,
                        source,
                        destination,
                        contents: (&tx.contents[..]).try_into().unwrap(),
                    },
                ))
                .unwrap();
                if use_recycle {
                    from.recycle(tx);
                }
            }
        }
    }
}

fn bench_str0m_rtp_transmit(use_recycle: bool) {
    let (mut browser, mut server, browser_addr, server_addr, mid, pt, frame_annexb, mut now) =
        without_recording(|| {
            let mut now = Instant::now();
            let browser_addr: SocketAddr = "127.0.0.1:50000".parse().unwrap();
            let server_addr: SocketAddr = "127.0.0.1:50001".parse().unwrap();
            let mut browser = str0m_bench_config().build(now);
            browser.add_local_candidate(Candidate::host(browser_addr, "udp").unwrap());
            let mut server = str0m_bench_config().set_ice_lite(true).build(now);
            server.add_local_candidate(Candidate::host(server_addr, "udp").unwrap());

            let mut changes = browser.sdp_api();
            let mid = changes.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
            let (offer, pending) = changes.apply().unwrap();
            let answer = server.sdp_api().accept_offer(offer).unwrap();
            browser.sdp_api().accept_answer(pending, answer).unwrap();

            let mut browser_connected = false;
            let mut server_connected = false;
            for _ in 0..128 {
                exchange_str0m_packets(
                    &mut browser,
                    &mut server,
                    browser_addr,
                    server_addr,
                    now,
                    use_recycle,
                    &mut browser_connected,
                );
                exchange_str0m_packets(
                    &mut server,
                    &mut browser,
                    server_addr,
                    browser_addr,
                    now,
                    use_recycle,
                    &mut server_connected,
                );
                if browser_connected && server_connected {
                    break;
                }
                now += Duration::from_millis(20);
                browser.handle_input(Input::Timeout(now)).unwrap();
                server.handle_input(Input::Timeout(now)).unwrap();
            }
            assert!(
                browser_connected && server_connected,
                "loopback str0m peers must connect"
            );
            let pt = server
                .writer(mid)
                .expect("negotiated video mid")
                .payload_params()
                .next()
                .expect("negotiated H264 payload type")
                .pt();
            let frame_annexb: Arc<[u8]> = Arc::from(sample_keyframe_annexb(8 * 1024));
            (
                browser,
                server,
                browser_addr,
                server_addr,
                mid,
                pt,
                frame_annexb,
                now,
            )
        });

    let mut dummy_connected = false;
    for index in 0..300u64 {
        now += Duration::from_millis(33);
        server.handle_input(Input::Timeout(now)).unwrap();
        exchange_str0m_packets(
            &mut server,
            &mut browser,
            server_addr,
            browser_addr,
            now,
            use_recycle,
            &mut dummy_connected,
        );
        browser.handle_input(Input::Timeout(now)).unwrap();
        exchange_str0m_packets(
            &mut browser,
            &mut server,
            browser_addr,
            server_addr,
            now,
            use_recycle,
            &mut dummy_connected,
        );
        exchange_str0m_packets(
            &mut server,
            &mut browser,
            server_addr,
            browser_addr,
            now,
            use_recycle,
            &mut dummy_connected,
        );
        server
            .writer(mid)
            .expect("negotiated video mid")
            .write(
                pt,
                now,
                MediaTime::from_90khz(index * 3_000),
                Arc::clone(&frame_annexb),
            )
            .expect("str0m frame write");
        exchange_str0m_packets(
            &mut server,
            &mut browser,
            server_addr,
            browser_addr,
            now,
            use_recycle,
            &mut dummy_connected,
        );
        exchange_str0m_packets(
            &mut browser,
            &mut server,
            browser_addr,
            server_addr,
            now,
            use_recycle,
            &mut dummy_connected,
        );
        exchange_str0m_packets(
            &mut server,
            &mut browser,
            server_addr,
            browser_addr,
            now,
            use_recycle,
            &mut dummy_connected,
        );
    }
}

struct BenchFrameData {
    avcc: Bytes,
    _meta: [u64; 8],
}

fn bench_cross_thread_frames_unpooled() {
    let (raw_key, raw_p) = without_recording(|| {
        (
            sample_keyframe_annexb(16 * 1024),
            sample_pframe_annexb(2 * 1024),
        )
    });
    let (tx, rx) = sync_channel::<Arc<BenchFrameData>>(16);
    let consumer = std::thread::spawn(move || {
        while let Ok(frame) = rx.recv() {
            std::hint::black_box(frame.avcc.len());
            drop(frame);
        }
    });
    for index in 0..300u64 {
        let raw = if index % 30 == 0 {
            raw_key.as_slice()
        } else {
            raw_p.as_slice()
        };
        let avcc = Bytes::from(nal::annexb_to_avcc(raw));
        let frame = Arc::new(BenchFrameData {
            avcc,
            _meta: [index; 8],
        });
        tx.send(frame).unwrap();
    }
    drop(tx);
    consumer.join().unwrap();
}

fn bench_cross_thread_frames_pooled() {
    let (raw_key, raw_p, frame_pool) = without_recording(|| {
        (
            sample_keyframe_annexb(16 * 1024),
            sample_pframe_annexb(2 * 1024),
            Pool::<BenchFrameData>::builder().chunk_size(64).build(),
        )
    });
    let (tx, rx) = sync_channel::<plurality::Arc<BenchFrameData>>(16);
    let consumer = std::thread::spawn(move || {
        while let Ok(frame) = rx.recv() {
            std::hint::black_box(frame.avcc.len());
            drop(frame);
        }
    });
    for index in 0..300u64 {
        let raw = if index % 30 == 0 {
            raw_key.as_slice()
        } else {
            raw_p.as_slice()
        };
        let mut avcc_buf = buffer_pool::take(raw.len().saturating_add(16));
        nal::annexb_to_avcc_into(raw, &mut avcc_buf);
        let avcc = avcc_buf.into_bytes();
        let frame = frame_pool.alloc_arc(BenchFrameData {
            avcc,
            _meta: [index; 8],
        });
        tx.send(frame).unwrap();
    }
    drop(tx);
    consumer.join().unwrap();
}

fn bench_temp_dir(label: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("seismograph-{label}-{}", std::process::id()))
}
