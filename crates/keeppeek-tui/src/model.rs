use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

pub const MAX_ROWS: usize = 1024;

pub type Latest = Arc<Mutex<Observation>>;

#[derive(Clone, Default)]
pub struct Observation {
    pub snapshot: Option<Arc<Snapshot>>,
    pub failed_at: Option<Instant>,
    pub unread_snapshot: bool,
}

impl Observation {
    pub fn update(&mut self, snapshot: Option<Arc<Snapshot>>, now: Instant) -> bool {
        if let Some(snapshot) = snapshot {
            let replaced_unread = self.unread_snapshot;
            self.snapshot = Some(snapshot);
            self.unread_snapshot = true;
            self.failed_at = None;
            replaced_unread
        } else {
            self.failed_at.get_or_insert(now);
            false
        }
    }

    pub fn read_for_render(&mut self) -> Self {
        self.unread_snapshot = false;
        self.clone()
    }
}

pub struct Snapshot {
    pub collected: Instant,
    pub version: &'static str,
    pub uptime_s: u64,
    pub health: String,
    pub cpu_percent: Option<f32>,
    pub memory_bytes: Option<u64>,
    pub storage_used: Option<u64>,
    pub storage_free: Option<u64>,
    pub storage_pressure: &'static str,
    pub storage_state: &'static str,
    pub connected_video: usize,
    pub expected_video: usize,
    pub recording_video: usize,
    pub viewer_sessions: usize,
    pub rows: Vec<StreamRow>,
    pub total_rows: usize,
    pub warnings: Vec<String>,
    pub omitted_warnings: usize,
}

pub struct StreamRow {
    pub camera: String,
    pub id: String,
    pub duplicate_name: bool,
    pub stream: &'static str,
    pub medium: &'static str,
    pub health: &'static str,
    pub reason: String,
    pub codec: Option<String>,
    pub resolution: Option<String>,
    pub expected_fps: Option<f64>,
    pub measurement: Option<Measurement>,
}

pub struct Measurement {
    pub connected: Option<bool>,
    pub observed_fps: Option<f64>,
    pub kbit_per_second: Option<f64>,
    pub report_freshness_ms: u64,
    pub frames: Option<u64>,
    pub bytes: Option<u64>,
    pub drops: Option<u64>,
    pub errors: Option<u64>,
    pub reconnects: Option<u64>,
    pub keyframe_age_ms: Option<u64>,
    pub keyframes_per_second: Option<f64>,
    pub session_ms: u64,
    pub report_age_ms: u64,
    pub frame_age_ms: Option<u64>,
    pub recording_requested: Option<bool>,
    pub recording_progress: Option<bool>,
    pub recording_age_ms: Option<u64>,
}
