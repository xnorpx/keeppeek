use super::{
    BrokerFailure,
    broker::{BrokerSession, probe},
    config::MqttForwarderConfig,
    home_assistant::{
        DiscoveryCamera, MAX_DISCOVERY_CAMERAS, clear_discovery_publication, discovery_publications,
    },
    model::{NormalizedEvent, Publication, status_topic},
    outbox::{EnqueueResult, Outbox, OutboxStats},
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::JoinHandle,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Cancellation signal polled by forwarder worker threads.
pub trait ShutdownSignal: Clone + Send + Sync + 'static {
    fn is_cancelled(&self) -> bool;
    fn wait_timeout(&self, timeout: Duration) -> bool;
}

const INGEST_CAPACITY: usize = 256;
const INGEST_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_POLL: Duration = Duration::from_millis(100);
const BROKER_OPERATION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MqttConnectionState {
    Disabled,
    Connecting,
    Connected,
    Degraded,
    OutboxFull,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MqttStatus {
    pub enabled: bool,
    pub state: MqttConnectionState,
    pub detail: String,
    pub connected_at_ms: Option<i64>,
    pub last_received_at_ms: Option<i64>,
    pub last_delivered_at_ms: Option<i64>,
    pub pending_items: u64,
    pub pending_bytes: u64,
    pub oldest_unacknowledged_timestamp_ms: Option<i64>,
    pub retry_count: u64,
    pub duplicate_count: u64,
    pub outbox_limit_bytes: u64,
}

impl MqttStatus {
    fn new(config: &MqttForwarderConfig, stats: OutboxStats) -> Self {
        Self {
            enabled: config.enabled,
            state: if config.enabled {
                MqttConnectionState::Connecting
            } else {
                MqttConnectionState::Disabled
            },
            detail: if config.enabled {
                "Waiting for the MQTT 5 broker.".to_owned()
            } else {
                "MQTT 5 event forwarding is disabled.".to_owned()
            },
            connected_at_ms: None,
            last_received_at_ms: None,
            last_delivered_at_ms: None,
            pending_items: stats.pending_items,
            pending_bytes: stats.pending_bytes,
            oldest_unacknowledged_timestamp_ms: stats.oldest_event_timestamp_ms,
            retry_count: 0,
            duplicate_count: 0,
            outbox_limit_bytes: outbox_limit_bytes(config),
        }
    }
}

enum Command {
    Enqueue {
        publication: Publication,
        reply: SyncSender<Result<EnqueueResult, String>>,
    },
}

#[derive(Clone)]
pub struct Handle {
    sender: SyncSender<Command>,
    config: Arc<RwLock<MqttForwarderConfig>>,
    generation: Arc<AtomicU64>,
    cameras: Arc<RwLock<Vec<DiscoveryCamera>>>,
    camera_revision: Arc<AtomicU64>,
    status: Arc<RwLock<MqttStatus>>,
}

impl Handle {
    /// Builds and enqueues one normalized event when MQTT forwarding is enabled.
    ///
    /// # Errors
    /// Returns an error if event serialization fails or the ingest queue rejects the item.
    pub fn publish_normalized(
        &self,
        build: impl FnOnce(&MqttForwarderConfig) -> NormalizedEvent,
    ) -> anyhow::Result<()> {
        let config = self.config();
        if !config.enabled {
            return Ok(());
        }
        let event = build(&config);
        self.enqueue(Publication::event(&config, &event)?)
            .map(|_| ())
    }

    pub fn update_config(&self, config: MqttForwarderConfig) -> anyhow::Result<()> {
        config.validate()?;
        let mut current = self
            .config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *current = config.clone();
        self.generation.store(config.revision, Ordering::Release);
        let mut status = self
            .status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.enabled = config.enabled;
        status.state = if config.enabled {
            MqttConnectionState::Connecting
        } else {
            MqttConnectionState::Disabled
        };
        status.detail = if config.enabled {
            "Applying MQTT 5 configuration.".to_owned()
        } else {
            "MQTT 5 event forwarding is disabled.".to_owned()
        };
        status.connected_at_ms = None;
        status.outbox_limit_bytes = outbox_limit_bytes(&config);
        Ok(())
    }

    pub fn test_config(&self, config: &MqttForwarderConfig) -> Result<(), BrokerFailure> {
        probe(config, BROKER_OPERATION_TIMEOUT)
    }

    pub fn config(&self) -> MqttForwarderConfig {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn status(&self) -> MqttStatus {
        self.status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn revision(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn sync_cameras(&self, mut cameras: Vec<DiscoveryCamera>) {
        cameras.sort_by(|left, right| left.source_id.cmp(&right.source_id));
        cameras.dedup_by(|left, right| left.source_id == right.source_id);
        if cameras.len() > MAX_DISCOVERY_CAMERAS {
            tracing::warn!(
                count = cameras.len(),
                limit = MAX_DISCOVERY_CAMERAS,
                "truncating Home Assistant MQTT discovery camera list to configured bound"
            );
            cameras.truncate(MAX_DISCOVERY_CAMERAS);
        }
        let mut current = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current == cameras {
            return;
        }
        *current = cameras;
        drop(current);
        self.camera_revision.fetch_add(1, Ordering::Release);
    }

    fn enqueue(&self, publication: Publication) -> anyhow::Result<EnqueueResult> {
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .try_send(Command::Enqueue { publication, reply })
            .map_err(|error| {
                anyhow::anyhow!("MQTT forwarder ingest queue is unavailable: {error}")
            })?;
        result
            .recv_timeout(INGEST_REPLY_TIMEOUT)
            .map_err(|_| anyhow::anyhow!("MQTT forwarder did not queue the event in time"))?
            .map_err(anyhow::Error::msg)
    }
}

pub struct Runtime {
    handle: Handle,
    writer: Option<JoinHandle<()>>,
    publisher: Option<JoinHandle<()>>,
}

impl Runtime {
    pub fn open<S: ShutdownSignal>(
        config: MqttForwarderConfig,
        shutdown: S,
    ) -> anyhow::Result<Self> {
        config.validate()?;
        let outbox = Outbox::new();
        let stats = outbox.stats()?;

        let configuration_revision = config.revision;
        let config = Arc::new(RwLock::new(config));
        let generation = Arc::new(AtomicU64::new(configuration_revision));
        let cameras = Arc::new(RwLock::new(Vec::new()));
        let camera_revision = Arc::new(AtomicU64::new(0));
        let status = Arc::new(RwLock::new(MqttStatus::new(
            &config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            stats,
        )));
        let (sender, receiver) = mpsc::sync_channel(INGEST_CAPACITY);
        let handle = Handle {
            sender,
            config: config.clone(),
            generation: generation.clone(),
            cameras: cameras.clone(),
            camera_revision: camera_revision.clone(),
            status: status.clone(),
        };
        let writer_outbox = outbox.clone();
        let writer_config = config.clone();
        let writer_status = status.clone();
        let writer_shutdown = shutdown.clone();
        let writer = std::thread::Builder::new()
            .name("mqtt-outbox".to_owned())
            .spawn(move || {
                writer_loop(
                    receiver,
                    writer_outbox,
                    &writer_config,
                    &writer_status,
                    &writer_shutdown,
                );
            })?;

        let publisher_outbox = outbox;
        let publisher_config = config;
        let publisher_status = status;
        let publisher = std::thread::Builder::new()
            .name("mqtt-publisher".to_owned())
            .spawn(move || {
                publisher_loop(
                    publisher_outbox,
                    &publisher_config,
                    &generation,
                    &cameras,
                    &camera_revision,
                    &publisher_status,
                    &shutdown,
                );
            })?;

        Ok(Self {
            handle,
            writer: Some(writer),
            publisher: Some(publisher),
        })
    }

    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    pub fn join(mut self) {
        if let Some(writer) = self.writer.take()
            && writer.join().is_err()
        {
            tracing::error!("MQTT outbox worker panicked");
        }
        if let Some(publisher) = self.publisher.take()
            && publisher.join().is_err()
        {
            tracing::error!("MQTT publisher worker panicked");
        }
    }
}

fn writer_loop<S: ShutdownSignal>(
    receiver: Receiver<Command>,
    outbox: Outbox,
    config: &RwLock<MqttForwarderConfig>,
    status: &RwLock<MqttStatus>,
    shutdown: &S,
) {
    while !shutdown.is_cancelled() {
        let command = match receiver.recv_timeout(IDLE_POLL) {
            Ok(command) => command,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match command {
            Command::Enqueue { publication, reply } => {
                let limit = outbox_limit_bytes(
                    &config
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                let result = outbox
                    .enqueue(&publication, limit, unix_time_ms())
                    .map_err(|error| error.to_string());
                match &result {
                    Ok(EnqueueResult::Inserted) => {
                        if let Ok(stats) = outbox.stats() {
                            let mut health = status
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            health.last_received_at_ms = Some(unix_time_ms());
                            apply_stats(&mut health, stats);
                        }
                    }
                    Ok(EnqueueResult::Duplicate) => {
                        status
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .duplicate_count += 1;
                    }
                    Err(error) => {
                        let state = if error.contains("capacity exceeded") {
                            MqttConnectionState::OutboxFull
                        } else {
                            MqttConnectionState::Degraded
                        };
                        set_failure(status, state, error);
                    }
                }
                let _ = reply.send(result);
            }
        }
    }
}

struct PublisherState {
    applied_generation: u64,
    applied_camera_revision: u64,
    discovery_synced_for_session: bool,
    published_discovery: BTreeMap<String, Vec<u8>>,
    session: Option<BrokerSession>,
    retry_delay: Duration,
}

fn publisher_loop<S: ShutdownSignal>(
    outbox: Outbox,
    config: &RwLock<MqttForwarderConfig>,
    generation: &AtomicU64,
    cameras: &RwLock<Vec<DiscoveryCamera>>,
    camera_revision: &AtomicU64,
    status: &RwLock<MqttStatus>,
    shutdown: &S,
) {
    let mut state = PublisherState {
        applied_generation: 0,
        applied_camera_revision: 0,
        discovery_synced_for_session: false,
        published_discovery: BTreeMap::new(),
        session: None,
        retry_delay: Duration::ZERO,
    };
    while !shutdown.is_cancelled() {
        let current = config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        apply_generation_change(&mut state, &current, generation.load(Ordering::Acquire));
        if !current.enabled {
            set_disabled(status, &current, outbox.stats().ok());
            shutdown.wait_timeout(IDLE_POLL);
            continue;
        }
        if !state.retry_delay.is_zero() && shutdown.wait_timeout(state.retry_delay) {
            break;
        }
        if !ensure_connected_and_synced(
            &mut state,
            &current,
            &outbox,
            cameras,
            camera_revision,
            status,
        ) {
            continue;
        }
        deliver_next_or_poll(&mut state, &current, &outbox, status, shutdown);
    }
    if let Some(mut connected) = state.session {
        let offline = status_publication(
            &config
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            "disconnected",
        );
        let _ = connected.publish(&offline, Duration::from_secs(1));
        let _ = connected.disconnect(Duration::from_secs(1));
    }
}

fn apply_generation_change(
    state: &mut PublisherState,
    current: &MqttForwarderConfig,
    current_generation: u64,
) {
    if current_generation == state.applied_generation {
        return;
    }
    if let Some(mut previous) = state.session.take() {
        if !current.home_assistant.enabled && !state.published_discovery.is_empty() {
            clear_all_discovery(&mut previous, current, &mut state.published_discovery);
        }
        let _ = previous.disconnect(Duration::from_secs(1));
    }
    state.discovery_synced_for_session = false;
    state.applied_generation = current_generation;
    state.retry_delay = Duration::ZERO;
}

fn ensure_connected_and_synced(
    state: &mut PublisherState,
    current: &MqttForwarderConfig,
    outbox: &Outbox,
    cameras: &RwLock<Vec<DiscoveryCamera>>,
    camera_revision: &AtomicU64,
    status: &RwLock<MqttStatus>,
) -> bool {
    if state.session.is_none() {
        match connect_and_announce(
            current,
            cameras,
            camera_revision,
            &mut state.published_discovery,
        ) {
            Ok((connected, camera_rev)) => {
                set_connected(status, outbox.stats().ok());
                state.applied_camera_revision = camera_rev;
                state.discovery_synced_for_session = true;
                state.retry_delay = Duration::ZERO;
                state.session = Some(connected);
            }
            Err(error) => {
                note_retry(status, &error.detail, outbox.stats().ok());
                state.discovery_synced_for_session = false;
                state.retry_delay = next_retry_delay(state.retry_delay, current);
                return false;
            }
        }
    }
    let camera_rev = camera_revision.load(Ordering::Acquire);
    if (!state.discovery_synced_for_session || camera_rev != state.applied_camera_revision)
        && let Some(connected) = state.session.as_mut()
    {
        let snapshot = cameras_snapshot(cameras);
        let force = !state.discovery_synced_for_session;
        match sync_discovery_session(
            connected,
            current,
            &snapshot,
            &mut state.published_discovery,
            force,
        ) {
            Ok(()) => {
                state.applied_camera_revision = camera_rev;
                state.discovery_synced_for_session = true;
            }
            Err(error) => {
                note_retry(status, &error.detail, outbox.stats().ok());
                state.session = None;
                state.discovery_synced_for_session = false;
                state.retry_delay = next_retry_delay(state.retry_delay, current);
                return false;
            }
        }
    }
    true
}

fn deliver_next_or_poll<S: ShutdownSignal>(
    state: &mut PublisherState,
    current: &MqttForwarderConfig,
    outbox: &Outbox,
    status: &RwLock<MqttStatus>,
    shutdown: &S,
) {
    let item = match outbox.next() {
        Ok(item) => item,
        Err(error) => {
            tracing::warn!(%error, "unable to read MQTT outbox");
            set_failure(
                status,
                MqttConnectionState::Degraded,
                "MQTT outbox could not be read.",
            );
            shutdown.wait_timeout(IDLE_POLL);
            return;
        }
    };
    let Some(item) = item else {
        if let Some(connected) = state.session.as_mut()
            && let Err(error) = connected.poll(IDLE_POLL)
        {
            note_retry(status, &error.detail, outbox.stats().ok());
            state.session = None;
            state.discovery_synced_for_session = false;
            state.retry_delay = next_retry_delay(state.retry_delay, current);
        }
        return;
    };
    let delivery = state
        .session
        .as_mut()
        .expect("MQTT session must exist before delivery")
        .publish(&item.publication, BROKER_OPERATION_TIMEOUT);
    match delivery {
        Ok(()) => {
            let delivered_at_ms = unix_time_ms();
            if let Err(error) = outbox.mark_delivered(item.sequence, delivered_at_ms) {
                tracing::warn!(%error, "unable to acknowledge MQTT outbox delivery");
                set_failure(
                    status,
                    MqttConnectionState::Degraded,
                    "MQTT delivery was acknowledged but its queue state could not be updated.",
                );
            } else {
                let mut health = status
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                health.state = MqttConnectionState::Connected;
                health.detail = "MQTT 5 broker is connected.".to_owned();
                health.last_delivered_at_ms = Some(delivered_at_ms);
                if let Ok(stats) = outbox.stats() {
                    apply_stats(&mut health, stats);
                }
            }
            state.retry_delay = Duration::ZERO;
        }
        Err(error) => {
            if let Err(mark_error) = outbox.mark_attempt(item.sequence, &error.detail) {
                tracing::warn!(%mark_error, "unable to record MQTT delivery attempt");
            }
            note_retry(status, &error.detail, outbox.stats().ok());
            state.session = None;
            state.discovery_synced_for_session = false;
            state.retry_delay = next_retry_delay(state.retry_delay, current);
        }
    }
}

fn connect_and_announce(
    config: &MqttForwarderConfig,
    cameras: &RwLock<Vec<DiscoveryCamera>>,
    camera_revision: &AtomicU64,
    published_discovery: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(BrokerSession, u64), BrokerFailure> {
    let mut connected = BrokerSession::new(config)?;
    connected.connect(BROKER_OPERATION_TIMEOUT)?;
    let online = status_publication(config, "connected");
    connected.publish(&online, BROKER_OPERATION_TIMEOUT)?;
    let camera_rev = camera_revision.load(Ordering::Acquire);
    let snapshot = cameras_snapshot(cameras);
    sync_discovery_session(&mut connected, config, &snapshot, published_discovery, true)?;
    Ok((connected, camera_rev))
}

fn cameras_snapshot(cameras: &RwLock<Vec<DiscoveryCamera>>) -> Vec<DiscoveryCamera> {
    cameras
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn clear_all_discovery(
    session: &mut BrokerSession,
    config: &MqttForwarderConfig,
    published_discovery: &mut BTreeMap<String, Vec<u8>>,
) {
    let topics: Vec<String> = published_discovery.keys().cloned().collect();
    for topic in topics {
        let clear = clear_discovery_publication(config, topic.clone());
        if session.publish(&clear, Duration::from_secs(2)).is_err() {
            break;
        }
        published_discovery.remove(&topic);
    }
}

fn sync_discovery_session(
    session: &mut BrokerSession,
    config: &MqttForwarderConfig,
    cameras: &[DiscoveryCamera],
    published_discovery: &mut BTreeMap<String, Vec<u8>>,
    force_republish: bool,
) -> Result<(), BrokerFailure> {
    let desired: BTreeMap<String, Publication> = discovery_publications(config, cameras)
        .into_iter()
        .map(|publication| (publication.topic.clone(), publication))
        .collect();
    let stale_topics: Vec<String> = published_discovery
        .keys()
        .filter(|topic| !desired.contains_key(*topic))
        .cloned()
        .collect();
    for topic in stale_topics {
        let clear = clear_discovery_publication(config, topic.clone());
        session.publish(&clear, BROKER_OPERATION_TIMEOUT)?;
        published_discovery.remove(&topic);
    }
    for (topic, publication) in desired {
        if force_republish || published_discovery.get(&topic) != Some(&publication.payload) {
            session.publish(&publication, BROKER_OPERATION_TIMEOUT)?;
            published_discovery.insert(topic, publication.payload);
        }
    }
    Ok(())
}

fn status_publication(config: &MqttForwarderConfig, state: &str) -> Publication {
    Publication {
        dedup_key: format!("status:{}:{state}", config.forwarder_id),
        topic: status_topic(config),
        payload: serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "forwarder_id": config.forwarder_id,
            "state": state,
            "timestamp_ms": unix_time_ms(),
        }))
        .unwrap_or_default(),
        qos: config.qos,
        retain: config.retain_health,
        event_timestamp_ms: unix_time_ms(),
        content_type: "application/json".to_owned(),
        payload_format_indicator: Some(1),
        correlation_data: config.forwarder_id.as_bytes().to_vec(),
    }
}

fn set_disabled(
    status: &RwLock<MqttStatus>,
    config: &MqttForwarderConfig,
    stats: Option<OutboxStats>,
) {
    let mut health = status
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    health.enabled = false;
    health.state = MqttConnectionState::Disabled;
    health.detail = "MQTT 5 event forwarding is disabled.".to_owned();
    health.connected_at_ms = None;
    health.outbox_limit_bytes = outbox_limit_bytes(config);
    if let Some(stats) = stats {
        apply_stats(&mut health, stats);
    }
}

fn set_connected(status: &RwLock<MqttStatus>, stats: Option<OutboxStats>) {
    let mut health = status
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    health.enabled = true;
    health.state = MqttConnectionState::Connected;
    health.detail = "MQTT 5 broker is connected.".to_owned();
    health.connected_at_ms = Some(unix_time_ms());
    if let Some(stats) = stats {
        apply_stats(&mut health, stats);
    }
}

fn note_retry(status: &RwLock<MqttStatus>, detail: &str, stats: Option<OutboxStats>) {
    let mut health = status
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    health.enabled = true;
    health.state = MqttConnectionState::Degraded;
    health.detail = detail.to_owned();
    health.connected_at_ms = None;
    health.retry_count = health.retry_count.saturating_add(1);
    if let Some(stats) = stats {
        apply_stats(&mut health, stats);
    }
}

fn set_failure(status: &RwLock<MqttStatus>, state: MqttConnectionState, detail: &str) {
    let mut health = status
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    health.state = state;
    health.detail = detail.to_owned();
    health.connected_at_ms = None;
}

const fn apply_stats(status: &mut MqttStatus, stats: OutboxStats) {
    status.pending_items = stats.pending_items;
    status.pending_bytes = stats.pending_bytes;
    status.oldest_unacknowledged_timestamp_ms = stats.oldest_event_timestamp_ms;
}

fn next_retry_delay(current: Duration, config: &MqttForwarderConfig) -> Duration {
    let minimum = Duration::from_millis(config.retry_min_ms);
    let maximum = Duration::from_millis(config.retry_max_ms);
    if current.is_zero() {
        minimum
    } else {
        current.saturating_mul(2).min(maximum)
    }
}

const fn outbox_limit_bytes(config: &MqttForwarderConfig) -> u64 {
    config.outbox_max_mb.saturating_mul(1_024 * 1_024)
}

fn unix_time_ms() -> i64 {
    let milliseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(milliseconds).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EventTransition, SCHEMA_VERSION};
    use std::{
        io::{self, Read, Write},
        net::{TcpListener, TcpStream},
        sync::{Condvar, Mutex},
        time::Instant,
    };

    #[derive(Clone, Default)]
    struct TestShutdown(Arc<(Mutex<bool>, Condvar)>);

    impl TestShutdown {
        fn new() -> Self {
            Self::default()
        }

        fn cancel(&self) {
            let mut cancelled = self.0.0.lock().unwrap();
            *cancelled = true;
            self.0.1.notify_all();
        }
    }

    impl ShutdownSignal for TestShutdown {
        fn is_cancelled(&self) -> bool {
            *self.0.0.lock().unwrap()
        }

        fn wait_timeout(&self, timeout: Duration) -> bool {
            let mut cancelled = self.0.0.lock().unwrap();
            if *cancelled || timeout.is_zero() {
                return *cancelled;
            }
            (cancelled, _) = self.0.1.wait_timeout(cancelled, timeout).unwrap();
            *cancelled
        }
    }

    #[test]
    fn retry_delay_is_bounded() {
        let config = MqttForwarderConfig {
            retry_min_ms: 10,
            retry_max_ms: 40,
            ..MqttForwarderConfig::default()
        };
        assert_eq!(
            next_retry_delay(Duration::ZERO, &config),
            Duration::from_millis(10)
        );
        assert_eq!(
            next_retry_delay(Duration::from_millis(10), &config),
            Duration::from_millis(20)
        );
        assert_eq!(
            next_retry_delay(Duration::from_millis(40), &config),
            Duration::from_millis(40)
        );
    }

    #[test]
    fn status_payload_never_contains_credentials() {
        let config = MqttForwarderConfig {
            username: Some("operator".to_owned()),
            password: Some("super-secret".to_owned()),
            ..MqttForwarderConfig::default()
        };
        let publication = status_publication(&config, "connected");
        let payload = String::from_utf8(publication.payload).unwrap();
        assert!(!payload.contains("operator"));
        assert!(!payload.contains("super-secret"));
    }

    #[test]
    fn broker_outage_pending_event_is_discarded_after_restart() {
        let unavailable = TcpListener::bind("127.0.0.1:0").unwrap();
        let unavailable_address = unavailable.local_addr().unwrap();
        let (attempted, attempt) = mpsc::channel();
        let unavailable_broker = std::thread::spawn(move || {
            let (mut stream, _) = unavailable.accept().unwrap();
            let (_, connect) = read_frame(&mut stream).unwrap().unwrap();
            assert_eq!(connect[6], 5);
            attempted.send(()).unwrap();
        });
        let mut config = MqttForwarderConfig {
            enabled: true,
            broker_url: format!("mqtt://{unavailable_address}"),
            outbox_max_mb: 1,
            retry_min_ms: 10,
            retry_max_ms: 40,
            ..MqttForwarderConfig::default()
        };
        let shutdown = TestShutdown::new();
        let runtime = Runtime::open(config.clone(), shutdown.clone()).unwrap();
        let handle = runtime.handle();
        handle
            .publish_normalized(|cfg| motion_event(cfg, "motion-42"))
            .unwrap();
        attempt.recv_timeout(BROKER_OPERATION_TIMEOUT).unwrap();
        unavailable_broker.join().unwrap();
        assert_eq!(handle.status().pending_items, 1);
        shutdown.cancel();
        runtime.join();
        assert!(handle.status().retry_count > 0);

        config.enabled = false;
        let recovery_shutdown = TestShutdown::new();
        let recovered = Runtime::open(config, recovery_shutdown.clone()).unwrap();
        let recovered_handle = recovered.handle();
        assert_eq!(recovered_handle.status().pending_items, 0);
        assert_eq!(recovered_handle.status().pending_bytes, 0);

        recovery_shutdown.cancel();
        recovered.join();
    }

    #[test]
    #[ignore = "performance evidence"]
    fn mqtt_enqueue_latency_benchmark() {
        const RUNS: u64 = 128;
        const P95_BUDGET_NS: u64 = 50_000_000;

        let shutdown = TestShutdown::new();
        let runtime = Runtime::open(MqttForwarderConfig::default(), shutdown.clone()).unwrap();
        let handle = runtime.handle();
        let mut baseline = hdrhistogram::Histogram::<u64>::new(3).unwrap();
        for index in 0..RUNS {
            let id = format!("disabled-{index}");
            let started = Instant::now();
            handle
                .publish_normalized(|cfg| motion_event(cfg, &id))
                .unwrap();
            baseline
                .record(u64::try_from(started.elapsed().as_nanos()).unwrap())
                .unwrap();
        }

        handle
            .update_config(MqttForwarderConfig {
                revision: 2,
                enabled: true,
                broker_url: "mqtt://127.0.0.1:9".to_owned(),
                ..MqttForwarderConfig::default()
            })
            .unwrap();
        let mut enabled = hdrhistogram::Histogram::<u64>::new(3).unwrap();
        for index in 0..RUNS {
            let id = format!("enabled-{index}");
            let started = Instant::now();
            handle
                .publish_normalized(|cfg| motion_event(cfg, &id))
                .unwrap();
            enabled
                .record(u64::try_from(started.elapsed().as_nanos()).unwrap())
                .unwrap();
        }
        let baseline_p50 = baseline.value_at_quantile(0.5);
        let baseline_p95 = baseline.value_at_quantile(0.95);
        let enabled_p50 = enabled.value_at_quantile(0.5);
        let enabled_p95 = enabled.value_at_quantile(0.95);
        println!(
            "mqtt_enqueue_latency_ns runs={RUNS} baseline_p50={baseline_p50} baseline_p95={baseline_p95} enabled_p50={enabled_p50} enabled_p95={enabled_p95} delta_p95={} budget_p95={P95_BUDGET_NS}",
            enabled_p95.saturating_sub(baseline_p95)
        );
        assert!(
            enabled_p95 <= P95_BUDGET_NS,
            "enabled MQTT enqueue P95 {enabled_p95} ns exceeds {P95_BUDGET_NS} ns"
        );

        shutdown.cancel();
        runtime.join();
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedPublish {
        topic: String,
        retain: bool,
        payload: Vec<u8>,
    }

    fn parse_mqtt_publish(flags: u8, body: &[u8]) -> RecordedPublish {
        let qos = (flags >> 1) & 0x03;
        let retain = (flags & 0x01) != 0;
        let topic_len = usize::from(u16::from_be_bytes([body[0], body[1]]));
        let topic = std::str::from_utf8(&body[2..2 + topic_len])
            .unwrap()
            .to_owned();
        let mut cursor = 2 + topic_len;
        if qos > 0 {
            cursor += 2;
        }
        let (props_len, consumed) = decode_vbi(&body[cursor..]);
        cursor += consumed + props_len;
        RecordedPublish {
            topic,
            retain,
            payload: body[cursor..].to_vec(),
        }
    }

    fn decode_vbi(bytes: &[u8]) -> (usize, usize) {
        let mut multiplier = 1_usize;
        let mut value = 0_usize;
        for (index, byte) in bytes.iter().copied().enumerate() {
            value += usize::from(byte & 0x7f) * multiplier;
            if byte & 0x80 == 0 {
                return (value, index + 1);
            }
            multiplier *= 128;
        }
        panic!("unterminated MQTT variable byte integer");
    }

    fn serve_mock_mqtt_session(stream: &mut TcpStream, tx: &mpsc::Sender<RecordedPublish>) {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        while let Ok(Some((first_byte, body))) = read_frame(stream) {
            match first_byte >> 4 {
                1 => {
                    stream.write_all(&[0x20, 0x03, 0x00, 0x00, 0x00]).unwrap();
                }
                3 => {
                    let qos = (first_byte >> 1) & 0x03;
                    let recorded = parse_mqtt_publish(first_byte, &body);
                    if qos == 1 {
                        let topic_len = usize::from(u16::from_be_bytes([body[0], body[1]]));
                        let id_offset = 2 + topic_len;
                        stream
                            .write_all(&[0x40, 0x02, body[id_offset], body[id_offset + 1]])
                            .unwrap();
                    }
                    let _ = tx.send(recorded);
                }
                12 => {
                    stream.write_all(&[0xd0, 0x00]).unwrap();
                }
                14 => break,
                _ => {}
            }
        }
    }

    fn recv_discovery(
        rx: &mpsc::Receiver<RecordedPublish>,
        expected: usize,
    ) -> Vec<RecordedPublish> {
        let mut received = Vec::with_capacity(expected);
        while received.len() < expected {
            let item = rx.recv_timeout(BROKER_OPERATION_TIMEOUT).unwrap();
            if item.topic.starts_with("homeassistant/") {
                received.push(item);
            }
        }
        received
    }

    #[test]
    fn discovery_publishes_clears_removed_disables_and_republishes_on_reconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let (drop_first_tx, drop_first_rx) = mpsc::channel();
        let broker = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            let tx_first = tx.clone();
            let reader = std::thread::spawn(move || {
                serve_mock_mqtt_session(&mut first, &tx_first);
            });
            drop_first_rx
                .recv_timeout(BROKER_OPERATION_TIMEOUT)
                .unwrap();
            let (mut second, _) = listener.accept().unwrap();
            serve_mock_mqtt_session(&mut second, &tx);
            let _ = reader.join();
        });

        let mut config = MqttForwarderConfig {
            enabled: true,
            broker_url: format!("mqtt://{address}"),
            retry_min_ms: 10,
            retry_max_ms: 40,
            home_assistant: super::super::config::HomeAssistantDiscoveryConfig {
                enabled: true,
                discovery_prefix: "homeassistant".to_owned(),
                event_expiry_secs: 30,
            },
            ..MqttForwarderConfig::default()
        };
        let shutdown = TestShutdown::new();
        let runtime = Runtime::open(config.clone(), shutdown.clone()).unwrap();
        let handle = runtime.handle();
        let camera = DiscoveryCamera {
            source_id: "front".to_owned(),
            display_name: "Front Door".to_owned(),
            manufacturer: Some("Reolink".to_owned()),
            model: Some("RLC-810A".to_owned()),
        };
        handle.sync_cameras(vec![camera.clone()]);

        let initial = recv_discovery(&rx, 9);
        assert!(
            initial
                .iter()
                .all(|item| item.retain && !item.payload.is_empty())
        );

        handle.sync_cameras(Vec::new());
        let cleared_cam = recv_discovery(&rx, 8);
        assert!(
            cleared_cam
                .iter()
                .all(|item| item.retain && item.payload.is_empty())
        );

        handle.sync_cameras(vec![camera]);
        let readded = recv_discovery(&rx, 8);
        assert!(
            readded
                .iter()
                .all(|item| item.retain && !item.payload.is_empty())
        );

        // Force a new broker session by bumping revision so reconnect republishes discovery.
        drop_first_tx.send(()).unwrap();
        config.revision = 2;
        handle.update_config(config.clone()).unwrap();
        let republished = recv_discovery(&rx, 9);
        assert!(
            republished
                .iter()
                .all(|item| item.retain && !item.payload.is_empty())
        );

        config.revision = 3;
        config.home_assistant.enabled = false;
        handle.update_config(config).unwrap();
        let cleared_all = recv_discovery(&rx, 9);
        assert!(
            cleared_all
                .iter()
                .all(|item| item.retain && item.payload.is_empty())
        );

        shutdown.cancel();
        runtime.join();
        broker.join().unwrap();
    }

    fn motion_event(config: &MqttForwarderConfig, id: &str) -> NormalizedEvent {
        NormalizedEvent {
            schema_version: SCHEMA_VERSION,
            instance_id: config.instance_id.clone(),
            event_id: id.to_owned(),
            revision: 1,
            transition: EventTransition::Created,
            source_id: "front-door".to_owned(),
            media_kind: Some("sub".to_owned()),
            origin: "camera".to_owned(),
            event_type: "motion".to_owned(),
            timestamp_ms: 1_786_800_000_000,
            start_timestamp_ms: 1_786_800_000_000,
            end_timestamp_ms: None,
            confidence: Some(0.91),
            zone: Some("porch".to_owned()),
            text: None,
            bounding_box: None,
            payload: serde_json::Value::Null,
            attachments: Vec::new(),
        }
    }

    fn read_frame(stream: &mut TcpStream) -> io::Result<Option<(u8, Vec<u8>)>> {
        let mut header = [0_u8; 1];
        match stream.read_exact(&mut header) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(error),
        }
        let mut multiplier = 1_usize;
        let mut remaining = 0_usize;
        loop {
            let mut encoded = [0_u8; 1];
            stream.read_exact(&mut encoded)?;
            remaining += usize::from(encoded[0] & 0x7f) * multiplier;
            if encoded[0] & 0x80 == 0 {
                break;
            }
            multiplier *= 128;
        }
        let mut body = vec![0_u8; remaining];
        stream.read_exact(&mut body)?;
        Ok(Some((header[0], body)))
    }
}
