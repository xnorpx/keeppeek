//! Reproducible I/O, syscall, CPU, and allocation benchmark using fake cameras and real 4K fixtures.

use bytes::Bytes;
use keeppeek::{
    storage::{VideoCodec, nal},
    webrtc::dependency_descriptor::{MAX_RTP_VIDEO_PAYLOAD_BYTES, packetize_avcc},
};
use mp4::{
    AacConfig, AvcConfig, FourCC, FragmentedMp4Writer, FragmentedTrackConfig, MediaConfig,
    Mp4Config, Mp4Reader, Mp4Sample, TrackConfig, TrackType,
    normalize_fragment_sample_description_indices_in_place,
};
use polling::{Event as PollEvent, Events as PollEvents, PollMode, Poller};
use reo_proto::{
    BcUdpConfig, BcUdpOutput, BcUdpPacket, BcUdpTransport, UdpData,
    encryption::{AesCipherState, bc_xor},
};
use retina::{
    client::core::{ClientOptions, Command, Event, Input, Output, RtspClient, Time, UdpPacketKind},
    codec::CodecItem,
    server::RtspServer,
};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy, without_recording};
use seismograph::snapshot::{EventBufferDisposition, SnapshotOptions, decode};
use seismograph::{recorder, snapshot};
use seismograph_rallocator::{
    callers::{Callers, EventKind},
    events::callers,
};
use std::{
    env,
    fs::{self, File},
    io::{self, BufReader, BufWriter, IoSlice, Read, Seek, SeekFrom, Write},
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

rallocator::rallocator!(backend = dynamic, default = snmalloc);

// 65,536 events (~21 MiB/thread) keeps multi-threaded HTTP workloads inside 7.6 GiB VMs.
const BUFFER_CAPACITY_PER_THREAD: usize = 65_536;

#[derive(Default)]
struct IoCounters {
    reads: AtomicU64,
    read_bytes: AtomicU64,
    writes: AtomicU64,
    write_vectored: AtomicU64,
    write_bytes: AtomicU64,
    seeks: AtomicU64,
    flushes: AtomicU64,
}

#[derive(Clone, Copy, Default)]
struct IoSnapshot {
    reads: u64,
    read_bytes: u64,
    writes: u64,
    write_vectored: u64,
    write_bytes: u64,
    seeks: u64,
    flushes: u64,
}

impl IoCounters {
    fn snapshot(&self) -> IoSnapshot {
        IoSnapshot {
            reads: self.reads.load(Ordering::Relaxed),
            read_bytes: self.read_bytes.load(Ordering::Relaxed),
            writes: self.writes.load(Ordering::Relaxed),
            write_vectored: self.write_vectored.load(Ordering::Relaxed),
            write_bytes: self.write_bytes.load(Ordering::Relaxed),
            seeks: self.seeks.load(Ordering::Relaxed),
            flushes: self.flushes.load(Ordering::Relaxed),
        }
    }
}

struct CountingIo<T> {
    inner: T,
    counters: Arc<IoCounters>,
}

impl<T> CountingIo<T> {
    const fn new(inner: T, counters: Arc<IoCounters>) -> Self {
        Self { inner, counters }
    }
}

impl<T: Read> Read for CountingIo<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.counters.reads.fetch_add(1, Ordering::Relaxed);
        let n = self.inner.read(buf)?;
        self.counters
            .read_bytes
            .fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl<T: Write> Write for CountingIo<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.counters.writes.fetch_add(1, Ordering::Relaxed);
        let n = self.inner.write(buf)?;
        self.counters
            .write_bytes
            .fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        self.counters.write_vectored.fetch_add(1, Ordering::Relaxed);
        let n = self.inner.write_vectored(bufs)?;
        self.counters
            .write_bytes
            .fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.counters.flushes.fetch_add(1, Ordering::Relaxed);
        self.inner.flush()
    }
}

impl<T: Seek> Seek for CountingIo<T> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.counters.seeks.fetch_add(1, Ordering::Relaxed);
        self.inner.seek(pos)
    }
}

struct RealFixture {
    sps: Vec<u8>,
    pps: Vec<u8>,
    width: u16,
    height: u16,
    avcc_frames: Vec<(bool, Bytes)>,
    annexb_keyframe: Vec<u8>,
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata")
        .join(name)
}

fn load_real_4k_h264_fixture() -> RealFixture {
    let path = fixture_path("cc-4k-3840x2160-h264.mp4");
    let mut reader = mp4::read_mp4(File::open(&path).expect("open 4K H.264 fixture"))
        .expect("parse 4K H.264 fixture");
    let (&track_id, track) = reader
        .tracks()
        .iter()
        .find(|(_, track)| track.track_type().ok() == Some(TrackType::Video))
        .expect("video track in fixture");
    let MediaConfig::AvcConfig(avc) = track
        .media_config_for_description(1)
        .expect("AVC config in fixture")
    else {
        panic!("expected H.264 AVC fixture");
    };
    let count = track.sample_count();
    let mut avcc_frames = Vec::with_capacity(count as usize);
    for sample_id in 1..=count {
        let sample = reader
            .read_sample(track_id, sample_id)
            .expect("read fixture sample")
            .expect("fixture sample present");
        let mut payload = Vec::with_capacity(sample.bytes.len() + avc.seq_param_set.len() + 32);
        if sample.is_sync {
            payload.extend_from_slice(&(avc.seq_param_set.len() as u32).to_be_bytes());
            payload.extend_from_slice(&avc.seq_param_set);
            payload.extend_from_slice(&(avc.pic_param_set.len() as u32).to_be_bytes());
            payload.extend_from_slice(&avc.pic_param_set);
        }
        payload.extend_from_slice(&sample.bytes);
        avcc_frames.push((sample.is_sync, Bytes::from(payload)));
    }
    let key_avcc = &avcc_frames
        .iter()
        .find(|(is_sync, _)| *is_sync)
        .expect("at least one keyframe")
        .1;
    let annexb_keyframe = nal::avcc_to_annexb(key_avcc);
    RealFixture {
        sps: avc.seq_param_set,
        pps: avc.pic_param_set,
        width: avc.width,
        height: avc.height,
        avcc_frames,
        annexb_keyframe,
    }
}

fn bench_temp_dir(label: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("io-hotpaths-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp bench dir");
    dir
}

struct AllocTotals {
    allocs: u64,
    alloc_bytes: u64,
    reallocs: u64,
    realloc_bytes: u64,
    lost_events: u64,
}

fn summarize_allocs(projected: &Callers) -> AllocTotals {
    let mut totals = AllocTotals {
        allocs: 0,
        alloc_bytes: 0,
        reallocs: 0,
        realloc_bytes: 0,
        lost_events: projected.lost_events,
    };
    for event in &projected.events {
        match event.kind {
            EventKind::Allocated => {
                totals.allocs += 1;
                totals.alloc_bytes += event.size;
            }
            EventKind::Reallocated => {
                totals.reallocs += 1;
                totals.realloc_bytes += event.size;
            }
            _ => {}
        }
    }
    totals
}

fn run_workload<F>(filter: &Option<String>, name: &str, mut f: F)
where
    F: FnMut() -> String,
{
    if filter
        .as_deref()
        .is_some_and(|wanted| !name.contains(wanted))
    {
        return;
    }

    // Warmup + uninstrumented pure timing pass (median of 3 runs for low noise).
    let _ = without_recording(&mut f);
    let mut pure_ms = [0.0f64; 3];
    let mut detail = String::new();
    for slot in &mut pure_ms {
        let started = Instant::now();
        detail = without_recording(&mut f);
        *slot = started.elapsed().as_secs_f64() * 1_000.0;
    }
    pure_ms.sort_by(f64::total_cmp);
    let median_ms = pure_ms[1];

    // Exact allocation pass via Seismograph (backtraces disabled for fast capture).
    let policy = Policy::enabled().capture_backtraces(false);
    recorder(
        Configuration::new()
            .event_capacity_per_thread(EventBufferCapacity::new(BUFFER_CAPACITY_PER_THREAD))
            .allocations(policy),
    );
    let _ = f();
    let capture = snapshot(SnapshotOptions::default().event_buffers(EventBufferDisposition::Stop))
        .expect("seismograph snapshot");
    let totals = without_recording(|| {
        let decoded = decode(capture.as_bytes()).expect("decode snapshot");
        summarize_allocs(&callers(&decoded.events))
    });

    println!(
        "[{name}] median={median_ms:.3}ms allocs={} alloc_mib={:.2} reallocs={} lost={} | {detail}",
        totals.allocs,
        totals.alloc_bytes as f64 / 1_048_576.0,
        totals.reallocs,
        totals.lost_events,
    );
}

fn write_fmp4_gops<W: Write + Seek>(
    writer: W,
    fixture: &RealFixture,
    gops: usize,
) -> (W, Vec<mp4::Mp4FragmentInfo>) {
    let mp4_config = Mp4Config {
        major_brand: FourCC::from(*b"iso6"),
        minor_version: 1,
        compatible_brands: vec![FourCC::from(*b"iso6"), FourCC::from(*b"isom")],
        timescale: 1_000,
    };
    let tracks = [
        TrackConfig {
            track_type: TrackType::Video,
            timescale: 90_000,
            language: "und".to_owned(),
            media_conf: MediaConfig::AvcConfig(AvcConfig {
                width: fixture.width,
                height: fixture.height,
                seq_param_set: fixture.sps.clone(),
                pic_param_set: fixture.pps.clone(),
            }),
        },
        TrackConfig {
            track_type: TrackType::Audio,
            timescale: 48_000,
            language: "und".to_owned(),
            media_conf: MediaConfig::AacConfig(AacConfig::default()),
        },
    ];
    let mut mp4_writer =
        FragmentedMp4Writer::write_start(writer, &mp4_config, &tracks).expect("fmp4 write_start");
    let aac_frame = Bytes::from_static(&[0x21u8; 160]);
    let mut video_pts = 0u64;
    let mut audio_pts = 0u64;
    let mut fragments = Vec::with_capacity(gops);

    for gop in 0..gops {
        for (idx, (is_sync, data)) in fixture.avcc_frames.iter().enumerate() {
            let sync = idx == 0 || *is_sync;
            if sync
                && idx == 0
                && gop > 0
                && let Some(info) = mp4_writer.flush_fragment().expect("flush fragment")
            {
                fragments.push(info);
            }
            mp4_writer
                .write_sample(
                    1,
                    Mp4Sample {
                        start_time: video_pts,
                        duration: 3_000,
                        rendering_offset: 0,
                        is_sync: sync,
                        bytes: data.clone(),
                    },
                )
                .expect("write video sample");
            video_pts += 3_000;
            // ~47 Hz AAC alongside 30 fps video (~1.5 AAC frames per video frame).
            let aac_count = if idx % 2 == 0 { 2 } else { 1 };
            for _ in 0..aac_count {
                mp4_writer
                    .write_sample(
                        2,
                        Mp4Sample {
                            start_time: audio_pts,
                            duration: 1_024,
                            rendering_offset: 0,
                            is_sync: true,
                            bytes: aac_frame.clone(),
                        },
                    )
                    .expect("write audio sample");
                audio_pts += 1_024;
            }
        }
    }
    if let Some(info) = mp4_writer.write_end().expect("write_end") {
        fragments.push(info);
    }
    (mp4_writer.into_writer(), fragments)
}

fn bench_mp4_fragment_write(fixture: &RealFixture, buffered: bool, gops: usize) -> String {
    let dir = without_recording(|| bench_temp_dir("mp4-write"));
    let path = dir.join("out.mp4");
    let counters = Arc::new(IoCounters::default());
    let file = File::create(&path).expect("create fmp4");
    let fragments = if buffered {
        let writer = BufWriter::with_capacity(256 * 1024, CountingIo::new(file, counters.clone()));
        let (mut writer, frags) = write_fmp4_gops(writer, fixture, gops);
        writer.flush().expect("final flush");
        frags
    } else {
        let writer = CountingIo::new(file, counters.clone());
        let (_, frags) = write_fmp4_gops(writer, fixture, gops);
        frags
    };
    let io = counters.snapshot();
    without_recording(|| {
        let _ = fs::remove_dir_all(&dir);
    });
    format!(
        "gops={} writes={} writev={} seeks={} flushes={} written_mib={:.2}",
        fragments.len(),
        io.writes,
        io.write_vectored,
        io.seeks,
        io.flushes,
        io.write_bytes as f64 / 1_048_576.0,
    )
}

fn bench_mp4_read_and_samples(fmp4_path: &Path) -> String {
    let counters = Arc::new(IoCounters::default());
    let file = File::open(fmp4_path).expect("open seeded fmp4");
    let size = file.metadata().expect("fmp4 metadata").len();
    let reader = BufReader::with_capacity(
        mp4::READ_MP4_BUFFER_BYTES,
        CountingIo::new(file, counters.clone()),
    );
    let mut mp4 = Mp4Reader::read_header(reader, size).expect("read fmp4 header");
    let track_ids: Vec<(u32, u32)> = mp4
        .tracks()
        .values()
        .map(|track| (track.track_id(), track.sample_count()))
        .collect();
    let mut total_samples = 0u64;
    let mut total_payload = 0u64;
    for (track_id, count) in track_ids {
        for sample_id in 1..=count {
            let sample = mp4
                .read_sample(track_id, sample_id)
                .expect("read sample")
                .expect("sample exists");
            total_samples += 1;
            total_payload += sample.bytes.len() as u64;
        }
    }
    let io = counters.snapshot();
    format!(
        "samples={total_samples} payload_mib={:.2} reads={} seeks={} os_read_mib={:.2}",
        total_payload as f64 / 1_048_576.0,
        io.reads,
        io.seeks,
        io.read_bytes as f64 / 1_048_576.0,
    )
}

fn bench_mp4_read_samples_arena(fmp4_path: &Path) -> String {
    let counters = Arc::new(IoCounters::default());
    let file = File::open(fmp4_path).expect("open seeded fmp4");
    let size = file.metadata().expect("fmp4 metadata").len();
    let reader = BufReader::with_capacity(
        mp4::READ_MP4_BUFFER_BYTES,
        CountingIo::new(file, counters.clone()),
    );
    let mut mp4 = Mp4Reader::read_header(reader, size).expect("read fmp4 header");
    let track_ids: Vec<(u32, u32)> = mp4
        .tracks()
        .values()
        .map(|track| (track.track_id(), track.sample_count()))
        .collect();
    let mut arena = bytes::BytesMut::new();
    let mut total_samples = 0u64;
    let mut total_payload = 0u64;
    for (track_id, count) in track_ids {
        for sample_id in 1..=count {
            let sample = mp4
                .read_sample_into(track_id, sample_id, &mut arena)
                .expect("read sample")
                .expect("sample exists");
            total_samples += 1;
            total_payload += sample.bytes.len() as u64;
        }
    }
    let io = counters.snapshot();
    format!(
        "samples={total_samples} payload_mib={:.2} reads={} seeks={} os_read_mib={:.2}",
        total_payload as f64 / 1_048_576.0,
        io.reads,
        io.seeks,
        io.read_bytes as f64 / 1_048_576.0,
    )
}

fn bench_mp4_read_header(fmp4_path: &Path, iterations: usize) -> String {
    let counters = Arc::new(IoCounters::default());
    let mut fragments = 0usize;
    for _ in 0..iterations {
        let file = File::open(fmp4_path).expect("open seeded fmp4");
        let size = file.metadata().expect("fmp4 metadata").len();
        let reader = BufReader::with_capacity(
            mp4::READ_MP4_BUFFER_BYTES,
            CountingIo::new(file, counters.clone()),
        );
        let mp4 = Mp4Reader::read_header(reader, size).expect("read fmp4 header");
        fragments = mp4.moofs.len();
    }
    let io = counters.snapshot();
    format!(
        "iterations={iterations} fragments={fragments} reads={} seeks={} os_read_mib={:.2}",
        io.reads,
        io.seeks,
        io.read_bytes as f64 / 1_048_576.0,
    )
}

fn build_two_description_fragments(fixture: &RealFixture) -> (Vec<u8>, Vec<u8>) {
    let mp4_config = Mp4Config {
        major_brand: FourCC::from(*b"iso6"),
        minor_version: 1,
        compatible_brands: vec![FourCC::from(*b"iso6"), FourCC::from(*b"isom")],
        timescale: 1_000,
    };
    let desc1 = MediaConfig::AvcConfig(AvcConfig {
        width: fixture.width,
        height: fixture.height,
        seq_param_set: fixture.sps.clone(),
        pic_param_set: fixture.pps.clone(),
    });
    let mut alt_pps = fixture.pps.clone();
    alt_pps.push(0x00);
    let desc2 = MediaConfig::AvcConfig(AvcConfig {
        width: fixture.width,
        height: fixture.height,
        seq_param_set: fixture.sps.clone(),
        pic_param_set: alt_pps,
    });
    let track = FragmentedTrackConfig {
        track_type: TrackType::Video,
        timescale: 90_000,
        language: "und".to_owned(),
        sample_descriptions: vec![desc1, desc2],
    };
    let mut writer = FragmentedMp4Writer::write_start_with_sample_descriptions(
        io::Cursor::new(Vec::with_capacity(1024 * 1024)),
        &mp4_config,
        &[track],
    )
    .expect("two-desc fmp4");

    let mut pts = 0u64;
    for (idx, (is_sync, data)) in fixture.avcc_frames.iter().enumerate() {
        writer
            .write_sample_with_description(
                1,
                1,
                Mp4Sample {
                    start_time: pts,
                    duration: 3_000,
                    rendering_offset: 0,
                    is_sync: idx == 0 || *is_sync,
                    bytes: data.clone(),
                },
            )
            .expect("write desc1");
        pts += 3_000;
    }
    let frag1_info = writer.flush_fragment().expect("flush 1").unwrap();

    for (idx, (is_sync, data)) in fixture.avcc_frames.iter().enumerate() {
        writer
            .write_sample_with_description(
                1,
                2,
                Mp4Sample {
                    start_time: pts,
                    duration: 3_000,
                    rendering_offset: 0,
                    is_sync: idx == 0 || *is_sync,
                    bytes: data.clone(),
                },
            )
            .expect("write desc2");
        pts += 3_000;
    }
    let frag2_info = writer.write_end().expect("flush 2").unwrap();
    let bytes = writer.into_writer().into_inner();
    let f1 = bytes[frag1_info.range.offset as usize
        ..(frag1_info.range.offset + frag1_info.range.size) as usize]
        .to_vec();
    let f2 = bytes[frag2_info.range.offset as usize
        ..(frag2_info.range.offset + frag2_info.range.size) as usize]
        .to_vec();
    (f1, f2)
}

fn bench_stored_fragment_normalize(frag_unmodified: &[u8], frag_desc2: &[u8]) -> String {
    let mut buf1 = without_recording(|| frag_unmodified.to_vec());
    let mut buf2 = without_recording(|| frag_desc2.to_vec());
    let mut total_bytes = 0usize;
    let mut patched = 0usize;
    for _ in 0..100 {
        let m1 = normalize_fragment_sample_description_indices_in_place(&mut buf1)
            .expect("normalize unmodified");
        patched += usize::from(m1);
        total_bytes += std::hint::black_box(buf1.len());

        // Reset desc2 tfhd index to 2 without copying mdat so each iteration exercises patching.
        buf2[..64].copy_from_slice(&frag_desc2[..64]);
        let m2 = normalize_fragment_sample_description_indices_in_place(&mut buf2)
            .expect("normalize desc2");
        patched += usize::from(m2);
        total_bytes += std::hint::black_box(buf2.len());
    }
    format!(
        "fragments=200 patched={patched} total_mib={:.2}",
        total_bytes as f64 / 1_048_576.0
    )
}

fn bench_nal_and_reo_crypto(fixture: &RealFixture) -> String {
    let t_nal = Instant::now();
    let mut avcc_scratch = Vec::with_capacity(fixture.annexb_keyframe.len() + 64);
    let mut nal_bytes = 0usize;
    for _ in 0..500 {
        nal::annexb_to_avcc_into(&fixture.annexb_keyframe, &mut avcc_scratch);
        nal_bytes += std::hint::black_box(avcc_scratch.len());
    }
    let nal_ms = t_nal.elapsed().as_secs_f64() * 1_000.0;

    let t_xor = Instant::now();
    let mut xor_buf = vec![0x5Au8; 64 * 1024];
    for i in 0..500u32 {
        bc_xor(&mut xor_buf, (i & 7) as u8);
    }
    std::hint::black_box(xor_buf[0]);
    let xor_ms = t_xor.elapsed().as_secs_f64() * 1_000.0;

    let t_aes = Instant::now();
    let cipher = AesCipherState::from_credentials("ABCDEF123456", "admin123");
    let mut aes_buf = vec![0x33u8; 4 * 1024];
    for _ in 0..2_000 {
        cipher.decrypt(&mut aes_buf);
    }
    std::hint::black_box(aes_buf[0]);
    let aes_ms = t_aes.elapsed().as_secs_f64() * 1_000.0;

    let t_udp = Instant::now();
    let now = Instant::now();
    let mut transport =
        BcUdpTransport::new(10, 20, now, BcUdpConfig::default()).expect("bcudp transport");
    let datagrams: Vec<Vec<u8>> = without_recording(|| {
        (0..2_000u32)
            .map(|packet_id| {
                BcUdpPacket::Data(UdpData {
                    connection_id: 10,
                    packet_id,
                    payload: vec![0x42u8; 1_200],
                })
                .encode()
                .expect("encode bcudp data")
            })
            .collect()
    });
    let mut delivered_bytes = 0usize;
    for datagram in &datagrams {
        transport
            .handle_datagram(datagram)
            .expect("handle bcudp datagram");
        loop {
            match transport.poll_output(now).expect("poll bcudp") {
                BcUdpOutput::Payload(bytes) => delivered_bytes += bytes.len(),
                BcUdpOutput::Datagram(_) => {}
                BcUdpOutput::Timeout(_) => break,
            }
        }
    }
    let udp_ms = t_udp.elapsed().as_secs_f64() * 1_000.0;

    format!(
        "nal={nal_ms:.2}ms({:.1}MiB) xor={xor_ms:.2}ms aes={aes_ms:.2}ms bcudp={udp_ms:.2}ms({:.1}MiB)",
        nal_bytes as f64 / 1_048_576.0,
        delivered_bytes as f64 / 1_048_576.0,
    )
}

fn bench_fake_rtsp_camera_tcp() -> String {
    let main_mp4 = fixture_path("cc-4k-3840x2160-h264.mp4");
    let sub_mp4 = fixture_path("cc-4k-640x360-h264.mp4");
    let server = without_recording(|| {
        RtspServer::from_mp4_streams_on("127.0.0.1:0".parse().unwrap(), &main_mp4, &sub_mp4)
            .expect("start fake RTSP camera")
    });
    let url = server.high_resolution_url();

    let mut client = RtspClient::new(ClientOptions {
        frame_allocator: |cap| keeppeek::buffer_pool::take(cap).into_raw_vec(),
        ..ClientOptions::default()
    });
    let now_time = || Time {
        monotonic: Instant::now(),
        wall: SystemTime::now(),
    };
    client
        .handle_input(Input::Command {
            time: now_time(),
            command: Command::Describe { url },
        })
        .expect("RTSP describe command");

    let mut stream: Option<(retina::client::core::TcpConnectionId, TcpStream)> = None;
    let mut read_buf = vec![0u8; 64 * 1024];
    let mut described = false;
    let mut playing = false;
    let mut frames = 0usize;
    let mut total_bytes = 0usize;
    let target_frames = 15usize;

    let deadline = Instant::now() + Duration::from_secs(10);
    while frames < target_frames && Instant::now() < deadline {
        loop {
            match client.poll_output() {
                Output::OpenTcp { connection, target } => {
                    let addr = SocketAddr::new(target.host.parse().unwrap(), target.port);
                    let tcp = TcpStream::connect(addr).expect("connect fake RTSP camera");
                    tcp.set_nodelay(true).ok();
                    tcp.set_read_timeout(Some(Duration::from_millis(50))).ok();
                    stream = Some((connection, tcp));
                    client
                        .handle_input(Input::TcpConnected {
                            time: now_time(),
                            connection,
                        })
                        .expect("TcpConnected");
                }
                Output::TcpTransmit { connection, data } => {
                    if let Some((id, tcp)) = &mut stream
                        && *id == connection
                    {
                        tcp.write_all(&data).expect("RTSP TCP write");
                        client
                            .handle_input(Input::TcpWriteCompleted {
                                time: now_time(),
                                connection,
                            })
                            .expect("TcpWriteCompleted");
                    }
                }
                Output::CloseTcp { .. } => {
                    stream = None;
                }
                Output::Event(Event::DescribeResponse { .. }) if !described => {
                    described = true;
                    client
                        .handle_input(Input::Command {
                            time: now_time(),
                            command: Command::Setup { stream: 0 },
                        })
                        .expect("RTSP Setup");
                }
                Output::Event(Event::SetupResponse { .. }) if !playing => {
                    playing = true;
                    client
                        .handle_input(Input::Command {
                            time: now_time(),
                            command: Command::Play,
                        })
                        .expect("RTSP Play");
                }
                Output::Event(Event::CodecItem(CodecItem::VideoFrame(vf))) => {
                    let adopted = keeppeek::buffer_pool::adopt_bytes(vf.into_data());
                    frames += 1;
                    total_bytes += adopted.len();
                    drop(adopted);
                    if frames >= target_frames {
                        break;
                    }
                }
                Output::Event(_) => {}
                Output::Timeout(_) => break,
                _ => {}
            }
        }
        if frames >= target_frames {
            break;
        }
        if let Some((connection, tcp)) = &mut stream {
            match tcp.read(&mut read_buf) {
                Ok(0) => break,
                Ok(n) => {
                    client
                        .handle_input(Input::TcpData {
                            time: now_time(),
                            connection: *connection,
                            data: &read_buf[..n],
                        })
                        .expect("TcpData");
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    client
                        .handle_input(Input::Timeout { time: now_time() })
                        .expect("Timeout");
                }
                Err(err) => panic!("fake RTSP camera TCP read error: {err}"),
            }
        }
    }
    assert!(
        frames >= target_frames,
        "expected {target_frames} frames from fake RTSP camera, got {frames}"
    );
    drop(stream);
    without_recording(|| drop(server));
    format!(
        "frames={frames} payload_mib={:.2}",
        total_bytes as f64 / 1_048_576.0
    )
}

fn bench_webrtc_live_packetize_5_viewers(fixture: &RealFixture) -> String {
    // Mirrors production write_permitted_frame (src/webrtc.rs):
    // 1x direct AVCC -> shared Vec<Arc<[u8]>>, then per viewer Arc::clone(pkt) into RtpWrite.
    let mut total_packets = 0usize;
    let mut total_bytes = 0usize;
    let viewers = 5usize;

    for _round in 0..5 {
        for (_is_sync, avcc) in &fixture.avcc_frames {
            let packets = packetize_avcc(VideoCodec::H264, avcc, MAX_RTP_VIDEO_PAYLOAD_BYTES);
            for _viewer in 0..viewers {
                for pkt in &packets {
                    let arc_pkt = Arc::clone(pkt);
                    total_packets += 1;
                    total_bytes += std::hint::black_box(arc_pkt.len());
                }
            }
        }
    }
    format!(
        "viewers={viewers} packets={total_packets} payload_mib={:.2}",
        total_bytes as f64 / 1_048_576.0
    )
}

fn bench_http_rouille_loopback() -> String {
    let payload = Arc::new(vec![0x5Au8; 64 * 1024]);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback HTTP");
    let addr = listener.local_addr().expect("HTTP local_addr");
    let server_payload = Arc::clone(&payload);
    let http_workers = std::thread::available_parallelism().map_or(8, |n| n.get().clamp(8, 32));
    let server = rouille::Server::from_tcp_listener(listener, move |req| {
        if req.url() == "/asset" {
            rouille::Response::from_data(
                "application/octet-stream",
                server_payload.as_ref().clone(),
            )
        } else {
            rouille::Response::text("{\"ok\":true}")
        }
    })
    .expect("start rouille server")
    .pool_size(http_workers);
    let (handle, stop_tx) = server.stoppable();

    let burst_start = Instant::now();
    let workers = 8usize;
    let per_worker = 20usize;
    let chunked_count = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::with_capacity(workers);
    for _ in 0..workers {
        let chunked = Arc::clone(&chunked_count);
        threads.push(std::thread::spawn(move || {
            for idx in 0..per_worker {
                let path = if idx % 2 == 0 { "/asset" } else { "/health" };
                let mut conn = TcpStream::connect(addr).expect("connect HTTP server");
                conn.set_nodelay(true).ok();
                let req =
                    format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
                conn.write_all(req.as_bytes()).expect("write HTTP req");
                let mut resp = Vec::with_capacity(if idx % 2 == 0 { 66 * 1024 } else { 256 });
                conn.read_to_end(&mut resp).expect("read HTTP resp");
                let header_end = resp
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .expect("HTTP header separator");
                let headers = std::str::from_utf8(&resp[..header_end]).expect("UTF-8 headers");
                if headers
                    .to_ascii_lowercase()
                    .contains("transfer-encoding: chunked")
                {
                    chunked.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    for t in threads {
        t.join().expect("HTTP client thread");
    }
    let burst_ms = burst_start.elapsed().as_secs_f64() * 1_000.0;
    let _ = stop_tx.send(());
    handle.join().expect("HTTP server thread");
    format!(
        "requests={} burst_ms={burst_ms:.2} chunked_64k_responses={}",
        workers * per_worker,
        chunked_count.load(Ordering::Relaxed),
    )
}

fn read_http_response(conn: &mut TcpStream, buf: &mut Vec<u8>) -> bool {
    buf.clear();
    let mut tmp = [0u8; 8 * 1024];
    let mut header_end = None;
    let mut content_length = 0usize;
    let mut is_chunked = false;
    loop {
        if let Some(end) = header_end
            && buf.len() >= end + 4 + content_length
        {
            return is_chunked;
        }
        let n = conn.read(&mut tmp).expect("read steady-state HTTP resp");
        assert!(n > 0, "unexpected EOF on keep-alive HTTP response");
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos);
            let headers = std::str::from_utf8(&buf[..pos]).expect("UTF-8 headers");
            for line in headers.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_length = v.trim().parse().expect("valid content-length");
                    } else if k.eq_ignore_ascii_case("transfer-encoding")
                        && v.to_ascii_lowercase().contains("chunked")
                    {
                        is_chunked = true;
                    }
                }
            }
            assert!(
                !is_chunked,
                "steady-state known-length response must not be chunked"
            );
        }
    }
}

fn bench_http_rouille_steady_state(addr: SocketAddr) -> String {
    let workers = 8usize;
    let per_worker = 40usize;
    let chunked_count = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::with_capacity(workers);
    for _ in 0..workers {
        let chunked = Arc::clone(&chunked_count);
        threads.push(std::thread::spawn(move || {
            let mut conn = TcpStream::connect(addr).expect("connect steady-state HTTP");
            conn.set_nodelay(true).ok();
            let mut resp = Vec::with_capacity(66 * 1024);
            for idx in 0..per_worker {
                let req = if idx % 2 == 0 {
                    b"GET /asset HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n"
                        .as_slice()
                } else {
                    b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n"
                        .as_slice()
                };
                conn.write_all(req).expect("write keep-alive HTTP req");
                if read_http_response(&mut conn, &mut resp) {
                    chunked.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    for t in threads {
        t.join().expect("steady-state HTTP worker");
    }
    format!(
        "requests={} keep_alive=true chunked={}",
        workers * per_worker,
        chunked_count.load(Ordering::Relaxed),
    )
}

fn bind_loopback_udp_pair() -> (UdpSocket, UdpSocket, u16) {
    for _ in 0..100 {
        let rtp = UdpSocket::bind("127.0.0.1:0").expect("bind rtp");
        let port = rtp.local_addr().unwrap().port();
        if let Some(rtcp_port) = port.checked_add(1)
            && let Ok(rtcp) = UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], rtcp_port)))
        {
            rtp.set_nonblocking(true).unwrap();
            rtcp.set_nonblocking(true).unwrap();
            return (rtp, rtcp, port);
        }
    }
    panic!("could not bind adjacent UDP ports");
}

fn bench_fake_rtsp_camera_udp() -> String {
    let main_mp4 = fixture_path("cc-4k-3840x2160-h264.mp4");
    let sub_mp4 = fixture_path("cc-4k-640x360-h264.mp4");
    let server = without_recording(|| {
        RtspServer::from_mp4_streams_on("127.0.0.1:0".parse().unwrap(), &main_mp4, &sub_mp4)
            .expect("start fake UDP RTSP camera")
    });
    let url = server.high_resolution_url();
    let (rtp, rtcp, client_port) = bind_loopback_udp_pair();
    let set_udp_rcvbuf = |sock: &UdpSocket| {
        let sock_ref = socket2::SockRef::from(sock);
        for size in [4 * 1024 * 1024, 2 * 1024 * 1024, 1024 * 1024] {
            if sock_ref.set_recv_buffer_size(size).is_ok() {
                break;
            }
        }
    };
    set_udp_rcvbuf(&rtp);
    set_udp_rcvbuf(&rtcp);
    let poller = Poller::new().expect("create poller");
    let mode = if poller.supports_level() {
        PollMode::Level
    } else {
        PollMode::Oneshot
    };
    unsafe {
        poller
            .add_with_mode(&rtp, PollEvent::readable(1), mode)
            .unwrap();
        poller
            .add_with_mode(&rtcp, PollEvent::readable(2), mode)
            .unwrap();
    }
    let mut poll_events = PollEvents::new();

    let mut client = RtspClient::new(ClientOptions {
        frame_allocator: |cap| keeppeek::buffer_pool::take(cap).into_raw_vec(),
        ..ClientOptions::default()
    });
    let now_time = || Time {
        monotonic: Instant::now(),
        wall: SystemTime::now(),
    };
    client
        .handle_input(Input::Command {
            time: now_time(),
            command: Command::Describe { url },
        })
        .expect("RTSP describe");

    let mut stream: Option<(retina::client::core::TcpConnectionId, TcpStream)> = None;
    let mut read_buf = vec![0u8; 16 * 1024];
    let mut udp_buf = vec![0u8; 65_536];
    let mut described = false;
    let mut playing = false;
    let mut frames = 0usize;
    let mut total_bytes = 0usize;
    let mut udp_packets = 0usize;
    let target_frames = 15usize;
    let deadline = Instant::now() + Duration::from_secs(10);

    while frames < target_frames && Instant::now() < deadline {
        loop {
            match client.poll_output() {
                Output::OpenTcp { connection, target } => {
                    let addr = SocketAddr::new(target.host.parse().unwrap(), target.port);
                    let tcp = TcpStream::connect(addr).expect("connect fake RTSP camera");
                    tcp.set_nodelay(true).ok();
                    tcp.set_nonblocking(true).unwrap();
                    unsafe {
                        poller
                            .add_with_mode(&tcp, PollEvent::readable(0), mode)
                            .unwrap();
                    }
                    stream = Some((connection, tcp));
                    client
                        .handle_input(Input::TcpConnected {
                            time: now_time(),
                            connection,
                        })
                        .unwrap();
                }
                Output::TcpTransmit { connection, data } => {
                    if let Some((id, tcp)) = &mut stream
                        && *id == connection
                    {
                        tcp.write_all(&data).unwrap();
                        client
                            .handle_input(Input::TcpWriteCompleted {
                                time: now_time(),
                                connection,
                            })
                            .unwrap();
                    }
                }
                Output::CloseTcp { .. } => {
                    if let Some((_, tcp)) = stream.take() {
                        let _ = poller.delete(&tcp);
                    }
                }
                Output::Event(Event::DescribeResponse { .. }) if !described => {
                    described = true;
                    client
                        .handle_input(Input::Command {
                            time: now_time(),
                            command: Command::SetupUdp {
                                stream: 0,
                                client_port,
                            },
                        })
                        .unwrap();
                }
                Output::Event(Event::UdpSetup {
                    source,
                    server_port,
                    ..
                }) => {
                    let ip = source.unwrap_or_else(|| "127.0.0.1".parse().unwrap());
                    rtp.connect(SocketAddr::new(ip, server_port)).unwrap();
                    rtcp.connect(SocketAddr::new(ip, server_port + 1)).unwrap();
                }
                Output::Event(Event::SetupResponse { .. }) if !playing => {
                    playing = true;
                    client
                        .handle_input(Input::Command {
                            time: now_time(),
                            command: Command::Play,
                        })
                        .unwrap();
                }
                Output::Event(Event::CodecItem(CodecItem::VideoFrame(vf))) => {
                    let adopted = keeppeek::buffer_pool::adopt_bytes(vf.into_data());
                    frames += 1;
                    total_bytes += adopted.len();
                    drop(adopted);
                    if frames >= target_frames {
                        break;
                    }
                }
                Output::Event(_) => {}
                Output::Timeout(_) => break,
                _ => {}
            }
        }
        if frames >= target_frames {
            break;
        }
        poll_events.clear();
        poller
            .wait(&mut poll_events, Some(Duration::from_millis(250)))
            .unwrap();
        let mut tcp_ready = false;
        let mut rtp_ready = false;
        let mut rtcp_ready = false;
        for ev in poll_events.iter() {
            match ev.key {
                0 => tcp_ready = true,
                1 => rtp_ready = true,
                2 => rtcp_ready = true,
                _ => {}
            }
        }
        // Drain TCP control responses before UDP media so PLAY 200 OK activates the stream
        // before processing an unpaced loopback RTP burst.
        if tcp_ready && let Some((connection, tcp)) = &mut stream {
            match tcp.read(&mut read_buf) {
                Ok(0) => break,
                Ok(n) => {
                    client
                        .handle_input(Input::TcpData {
                            time: now_time(),
                            connection: *connection,
                            data: &read_buf[..n],
                        })
                        .unwrap();
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("RTSP TCP read error: {e}"),
            }
            if mode == PollMode::Oneshot {
                let _ = poller.modify_with_mode(tcp, PollEvent::readable(0), mode);
            }
        }
        if rtp_ready {
            loop {
                match rtp.recv(&mut udp_buf) {
                    Ok(n) => {
                        udp_packets += 1;
                        client
                            .handle_input(Input::UdpData {
                                time: now_time(),
                                stream: 0,
                                kind: UdpPacketKind::Rtp,
                                data: &udp_buf[..n],
                            })
                            .unwrap();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionRefused
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::Interrupted
                        ) =>
                    {
                        continue;
                    }
                    Err(e) => panic!("UDP RTP recv error: {e}"),
                }
            }
            if mode == PollMode::Oneshot {
                let _ = poller.modify_with_mode(&rtp, PollEvent::readable(1), mode);
            }
        }
        if rtcp_ready {
            loop {
                match rtcp.recv(&mut udp_buf) {
                    Ok(n) => {
                        client
                            .handle_input(Input::UdpData {
                                time: now_time(),
                                stream: 0,
                                kind: UdpPacketKind::Rtcp,
                                data: &udp_buf[..n],
                            })
                            .unwrap();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::ConnectionRefused
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::Interrupted
                        ) =>
                    {
                        continue;
                    }
                    Err(e) => panic!("UDP RTCP recv error: {e}"),
                }
            }
            if mode == PollMode::Oneshot {
                let _ = poller.modify_with_mode(&rtcp, PollEvent::readable(2), mode);
            }
        }
    }
    if let Some((_, tcp)) = stream.take() {
        let _ = poller.delete(&tcp);
    }
    let _ = poller.delete(&rtp);
    let _ = poller.delete(&rtcp);
    assert!(
        frames >= target_frames,
        "expected {target_frames} UDP frames, got {frames}"
    );
    without_recording(|| drop(server));
    format!(
        "frames={frames} udp_packets={udp_packets} payload_mib={:.2}",
        total_bytes as f64 / 1_048_576.0
    )
}

fn main() {
    let filter = env::var("KEEPPEEK_IO_WORKLOAD").ok();
    let fixture = without_recording(load_real_4k_h264_fixture);

    // Prepare a deterministic 60-GOP 4K fMP4 file on disk for read/sample benchmarks.
    let read_dir = without_recording(|| bench_temp_dir("mp4-read"));
    let read_path = read_dir.join("seeded-4k.mp4");
    without_recording(|| {
        let file = File::create(&read_path).expect("create seeded fmp4");
        let writer = BufWriter::with_capacity(256 * 1024, file);
        let (mut writer, _) = write_fmp4_gops(writer, &fixture, 60);
        writer.flush().expect("flush seeded fmp4");
    });
    let (frag_unmodified, frag_desc2) =
        without_recording(|| build_two_description_fragments(&fixture));

    println!(
        "KeepPeek Reproducible I/O & Fake-Camera Benchmark (4K H.264 frames/gop={})",
        fixture.avcc_frames.len()
    );
    println!("{}", "=".repeat(96));

    run_workload(&filter, "mp4_fragment_write_buffered", || {
        bench_mp4_fragment_write(&fixture, true, 60)
    });
    run_workload(&filter, "mp4_fragment_write_direct", || {
        bench_mp4_fragment_write(&fixture, false, 60)
    });
    run_workload(&filter, "mp4_read_header_and_samples", || {
        bench_mp4_read_and_samples(&read_path)
    });
    run_workload(&filter, "mp4_read_header_only", || {
        bench_mp4_read_header(&read_path, 20)
    });
    run_workload(&filter, "mp4_read_samples_arena", || {
        bench_mp4_read_samples_arena(&read_path)
    });
    run_workload(&filter, "stored_fragment_normalize", || {
        bench_stored_fragment_normalize(&frag_unmodified, &frag_desc2)
    });
    run_workload(&filter, "nal_annexb_and_reo_crypto", || {
        bench_nal_and_reo_crypto(&fixture)
    });
    run_workload(&filter, "fake_rtsp_camera_tcp", bench_fake_rtsp_camera_tcp);
    run_workload(&filter, "fake_rtsp_camera_udp", bench_fake_rtsp_camera_udp);
    run_workload(&filter, "webrtc_live_packetize_5_viewers", || {
        bench_webrtc_live_packetize_5_viewers(&fixture)
    });
    run_workload(
        &filter,
        "http_rouille_loopback",
        bench_http_rouille_loopback,
    );
    if filter
        .as_deref()
        .is_none_or(|wanted| "http_rouille_steady_state".contains(wanted))
    {
        let (addr, handle, stop_tx) = without_recording(|| {
            let payload = Arc::new(vec![0x5Au8; 64 * 1024]);
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind steady-state HTTP");
            let addr = listener.local_addr().expect("steady-state local_addr");
            let http_workers =
                std::thread::available_parallelism().map_or(8, |n| n.get().clamp(8, 32));
            let server = rouille::Server::from_tcp_listener(listener, move |req| {
                if req.url() == "/asset" {
                    rouille::Response::from_data(
                        "application/octet-stream",
                        payload.as_ref().clone(),
                    )
                } else {
                    rouille::Response::text("{\"ok\":true}")
                }
            })
            .expect("start steady-state rouille")
            .pool_size(http_workers);
            let (handle, stop_tx) = server.stoppable();
            (addr, handle, stop_tx)
        });
        run_workload(&filter, "http_rouille_steady_state", || {
            bench_http_rouille_steady_state(addr)
        });
        without_recording(|| {
            let _ = stop_tx.send(());
            handle.join().expect("steady-state HTTP shutdown");
        });
    }

    without_recording(|| {
        let _ = fs::remove_dir_all(&read_dir);
    });
}
