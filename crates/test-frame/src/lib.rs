//! Generates deterministic H.264 Annex-B video streams for media and storage tests.

mod h264;

use h264::{DIMENSION_MAX, DIMENSION_MIN, FPS_MAX, H264Templates};
use std::{
    backtrace::Backtrace,
    fmt::{self, Display, Formatter},
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Selects the video codec produced by [`TestFrameSource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    /// ITU-T H.264 Constrained Baseline Annex-B byte stream.
    H264,
}

/// Configures frame dimensions, pacing, GOP length, and target bitrate for [`TestFrameSource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestFrameConfig {
    /// Frame width in pixels (even integer in `2..=4096`).
    pub width: u32,
    /// Frame height in pixels (even integer in `2..=4096`).
    pub height: u32,
    /// Target frame rate in frames per second (`1..=1000`).
    pub fps: u32,
    /// Output video codec.
    pub codec: Codec,
    /// Number of frames per GOP between IDR keyframes (`>= 1`).
    pub keyframe_interval: u32,
    /// Approximate target bitrate in bits per second (`0` omits filler padding).
    pub bitrate_bps: u32,
}

/// Holds one Annex-B encoded video access unit emitted by [`TestFrameSource`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    /// Start-code delimited H.264 Annex-B NAL units.
    pub data: Vec<u8>,
    /// Whether this access unit begins with an IDR keyframe.
    pub is_keyframe: bool,
    /// Encoded frame width in pixels.
    pub width: u32,
    /// Encoded frame height in pixels.
    pub height: u32,
    /// Zero-based sequential frame index.
    pub frame_index: u64,
    /// Monotonic presentation timestamp from stream start.
    pub pts: Duration,
}

/// Reports failure to start a [`TestFrameSource`].
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    backtrace: Backtrace,
}

#[derive(Debug)]
enum ErrorKind {
    Io(io::Error),
}

impl Error {
    /// Returns whether the failure originated from operating-system thread creation.
    pub const fn is_io(&self) -> bool {
        matches!(self.kind, ErrorKind::Io(_))
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Io(err) => write!(f, "failed to spawn test-frame thread: {err}"),
        }?;
        if self.backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            write!(f, "\n{}", self.backtrace)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Io(err) => Some(err),
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self {
            kind: ErrorKind::Io(err),
            backtrace: Backtrace::capture(),
        }
    }
}

/// Runs a background thread that delivers paced [`EncodedFrame`] values until stopped.
#[derive(Debug)]
pub struct TestFrameSource {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TestFrameSource {
    /// Starts a paced H.264 Annex-B frame producer invoking `callback` on each frame.
    ///
    /// # Examples
    /// ```no_run
    /// use test_frame::{Codec, TestFrameConfig, TestFrameSource};
    ///
    /// let source = TestFrameSource::start(
    ///     TestFrameConfig {
    ///         width: 320,
    ///         height: 240,
    ///         fps: 30,
    ///         codec: Codec::H264,
    ///         keyframe_interval: 30,
    ///         bitrate_bps: 500_000,
    ///     },
    ///     |_frame| {},
    /// )?;
    /// source.stop();
    /// # Ok::<(), test_frame::Error>(())
    /// ```
    ///
    /// # Errors
    /// Returns [`Error`] if spawning the background producer thread fails.
    ///
    /// # Panics
    /// Panics if `width` or `height` is odd or outside `2..=4096`, `fps` is outside `1..=1000`,
    /// or `keyframe_interval` is `0`.
    pub fn start(
        config: TestFrameConfig,
        callback: impl FnMut(EncodedFrame) + Send + 'static,
    ) -> Result<Self, Error> {
        assert!(
            config.width.is_multiple_of(2)
                && config.height.is_multiple_of(2)
                && (DIMENSION_MIN..=DIMENSION_MAX).contains(&config.width)
                && (DIMENSION_MIN..=DIMENSION_MAX).contains(&config.height),
            "dimensions must be even integers in {DIMENSION_MIN}..={DIMENSION_MAX}, got {}x{}",
            config.width,
            config.height
        );
        assert!(
            (1..=FPS_MAX).contains(&config.fps),
            "fps must be in 1..={FPS_MAX}, got {}",
            config.fps
        );
        assert!(
            config.keyframe_interval > 0,
            "keyframe_interval must be positive"
        );
        let Codec::H264 = config.codec;

        let templates =
            H264Templates::new(config.width, config.height, config.fps, config.bitrate_bps);
        let frame_interval_ns = 1_000_000_000_u64 / u64::from(config.fps);

        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("test-frame".into())
            .spawn(move || {
                run_source(&templates, callback, &stop_clone, config, frame_interval_ns);
            })?;

        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    /// Signals the producer thread to stop and joins it before returning.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(self);
    }
}

impl Drop for TestFrameSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// Intentionally perpetual producer loop until `stop` is set; each iteration sleeps until the next
// monotonic frame deadline and emits exactly one bounded precomputed access unit.
fn run_source(
    templates: &H264Templates,
    mut callback: impl FnMut(EncodedFrame),
    stop: &AtomicBool,
    config: TestFrameConfig,
    frame_interval_ns: u64,
) {
    let start = Instant::now();
    let mut frame_index = 0_u64;

    while !stop.load(Ordering::Relaxed) {
        let offset_ns = frame_interval_ns.saturating_mul(frame_index);
        sleep_until(start + Duration::from_nanos(offset_ns), stop);
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let (data, is_keyframe) =
            templates.encode_access_unit(frame_index, config.keyframe_interval);
        callback(EncodedFrame {
            data,
            is_keyframe,
            width: config.width,
            height: config.height,
            frame_index,
            pts: Duration::from_nanos(offset_ns),
        });
        frame_index = frame_index.saturating_add(1);
    }
}

fn sleep_until(target: Instant, stop: &AtomicBool) {
    loop {
        let now = Instant::now();
        if now >= target || stop.load(Ordering::Relaxed) {
            return;
        }
        let remaining = target - now;
        if remaining > Duration::from_millis(2) {
            thread::sleep(Duration::from_millis(1));
        } else {
            while Instant::now() < target && !stop.load(Ordering::Relaxed) {
                std::hint::spin_loop();
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write as _,
        process::{Command, Stdio},
        sync::mpsc,
    };

    fn collect_nal_types(annexb: &[u8]) -> Vec<u8> {
        let mut types = Vec::new();
        let mut pos = 0usize;
        while pos + 4 < annexb.len() {
            if annexb[pos..pos + 4] == [0, 0, 0, 1] {
                types.push(annexb[pos + 4] & 0x1F);
                pos += 4;
            } else {
                pos += 1;
            }
        }
        types
    }

    #[test]
    fn emits_valid_gop_cadence_and_filler_sizing() {
        let templates = H264Templates::new(320, 240, 30, 500_000);
        for index in 0..45_u64 {
            let (data, is_keyframe) = templates.encode_access_unit(index, 15);
            let nal_types = collect_nal_types(&data);
            if index % 15 == 0 {
                assert!(is_keyframe, "frame {index} must be a keyframe");
                assert_eq!(&nal_types[..3], &[7, 8, 5]);
            } else {
                assert!(!is_keyframe, "frame {index} must not be a keyframe");
                assert_eq!(nal_types[0], 1);
            }
            assert_eq!(*nal_types.last().unwrap(), 12);
            assert_eq!(data.len(), 500_000 / (16 * 30));
        }
    }

    #[test]
    fn zero_bitrate_omits_filler_data_and_preserves_non_zero_tail() {
        let templates = H264Templates::new(640, 360, 25, 0);
        let (idr, idr_key) = templates.encode_access_unit(0, 25);
        assert!(idr_key);
        assert_eq!(collect_nal_types(&idr), vec![7, 8, 5]);
        assert_ne!(*idr.last().unwrap(), 0);

        let (p_frame, p_key) = templates.encode_access_unit(1, 25);
        assert!(!p_key);
        assert_eq!(collect_nal_types(&p_frame), vec![1]);
        assert_ne!(*p_frame.last().unwrap(), 0);
    }

    #[test]
    #[should_panic(expected = "dimensions must be even")]
    fn rejects_odd_dimensions() {
        let _ = TestFrameSource::start(
            TestFrameConfig {
                width: 321,
                height: 240,
                fps: 30,
                codec: Codec::H264,
                keyframe_interval: 15,
                bitrate_bps: 0,
            },
            |_| {},
        );
    }

    #[test]
    fn source_delivers_paced_frames_and_stops_cleanly() {
        let (tx, rx) = mpsc::sync_channel(16);
        let source = TestFrameSource::start(
            TestFrameConfig {
                width: 320,
                height: 240,
                fps: 60,
                codec: Codec::H264,
                keyframe_interval: 3,
                bitrate_bps: 500_000,
            },
            move |frame| {
                let _ = tx.send(frame);
            },
        )
        .unwrap();

        let mut received = Vec::with_capacity(7);
        for _ in 0..7 {
            received.push(rx.recv_timeout(Duration::from_secs(3)).unwrap());
        }
        source.stop();

        let flags: Vec<bool> = received.iter().map(|f| f.is_keyframe).collect();
        assert_eq!(flags, vec![true, false, false, true, false, false, true]);
        for (expected_idx, frame) in received.iter().enumerate() {
            assert_eq!(frame.frame_index, expected_idx as u64);
            assert_eq!((frame.width, frame.height), (320, 240));
        }
    }

    #[test]
    fn generated_bitstream_decodes_cleanly_in_ffmpeg_when_installed() {
        let Ok(version) = Command::new("ffmpeg").arg("-version").output() else {
            return;
        };
        if !version.status.success() {
            return;
        }

        for (width, height, interval) in [(320, 240, 30), (640, 360, 15), (64, 64, 1)] {
            let templates = H264Templates::new(width, height, 30, 500_000);
            let mut stream = Vec::new();
            for index in 0..45_u64 {
                let (au, _) = templates.encode_access_unit(index, interval);
                stream.extend_from_slice(&au);
            }

            let mut child = Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "h264",
                    "-i",
                    "pipe:0",
                    "-vf",
                    &format!("scale={width}:{height}"),
                    "-frames:v",
                    "45",
                    "-f",
                    "null",
                    "-",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&stream).unwrap();
            let output = child.wait_with_output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && stderr.trim().is_empty(),
                "ffmpeg rejected {width}x{height} (interval={interval}): status={} stderr={stderr}",
                output.status
            );
        }
    }
}
