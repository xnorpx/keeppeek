export interface ProfileSummary {
	name: string;
	stream: 'main' | 'sub';
	encoding: string | null;
	resolution: string | null;
	framerate: number | null;
	bitrate_kbps?: number | null;
	quality_rank?: number | null;
	recorded_content_type?: string | null;
	gop?: number | null;
	h264_profile?: string | null;
	audio?: AudioProfileSummary | null;
}

export interface AudioProfileSummary {
	encoding: string;
	sample_rate: number | null;
	bitrate_kbps: number | null;
}

export interface CameraPorts {
	http: number | null;
	https: number | null;
	rtsp: number | null;
	onvif: number | null;
}

export interface DoorbellCapabilities {
	auto_reply: boolean;
	doorbell_volumes: boolean;
	button_sound: boolean;
	doorbell_led: boolean;
	chime_settings: boolean;
	hardwired_chime: boolean;
}

export type TalkbackStatus = 'pending' | 'supported' | 'unsupported';

export type TalkbackMethod =
	'hikvision_isapi' | 'dahua_cgi' | 'tapo_8800' | 'tapo_hub_8800' | 'reolink_baichuan';

export type TalkbackDuplexMode = 'unknown' | 'half_duplex' | 'full_duplex';

export interface TalkbackCapability {
	status: TalkbackStatus;
	method?: TalkbackMethod | null;
	duplex: TalkbackDuplexMode;
	codec?: string | null;
	label: string;
	reason: string;
}

export interface CameraCapabilities {
	ptz: boolean;
	audio: boolean;
	events: boolean;
	recording: boolean;
	analytics: boolean;
	imaging: boolean;
	two_way_audio: boolean;
	talkback_duplex?: TalkbackDuplexMode;
	talkback?: TalkbackCapability;
	doorbell?: DoorbellCapabilities;
}

export interface CameraAudioAssetSummary {
	asset_id: string;
	display_name: string;
}

export interface DetectionControl {
	detection_type: string;
	supported: boolean;
	controllable: boolean;
	enabled: boolean | null;
	error: string | null;
}

export interface MotionDetection {
	supported: boolean;
	controllable: boolean;
	enabled: boolean | null;
	error: string | null;
	detections?: DetectionControl[];
}

export interface CameraListItem {
	id: string;
	ip: string;
	name: string | null;
	manufacturer: string | null;
	model: string | null;
	firmware_version: string | null;
	serial_number?: string | null;
	hardware_id?: string | null;
	hostname?: string | null;
	mac_address?: string | null;
	is_reolink: boolean;
	backend?: string;
	transport?: string;
	web_url?: string;
	ports?: CameraPorts;
	capabilities?: CameraCapabilities;
	event_types?: string[];
	quick_replies?: ReadonlyArray<CameraAudioAssetSummary>;
	chimes?: ReadonlyArray<CameraAudioAssetSummary>;
	group_ids?: string[];
	profiles: ProfileSummary[];
}

export interface CameraDetailsResponse {
	camera: CameraListItem;
	health: CameraHealth | null;
	motion_detection: MotionDetection;
}

export interface RecordingSegment {
	stream: 'main' | 'sub';
	date: string;
	hour: string;
	filename: string;
	url: string;
	start_time_ms: number;
	end_time_ms: number;
	duration_ms: number;
}

export interface RecordingsResponse {
	camera_id: string;
	date: string | null;
	dates: string[];
	segments: RecordingSegment[];
}

export type RecordingCoverageState =
	'healthy' | 'degraded' | 'paused_by_policy' | 'not_configured' | 'unknown';

export type RecordingWriterState =
	'progressing' | 'stalled' | 'failed' | 'pending' | 'policy_disabled' | 'unknown';

export type RecordingGapCause =
	| 'source_silence'
	| 'transport_outage'
	| 'stale_frames'
	| 'decode_failure'
	| 'writer_failure'
	| 'disk_pressure'
	| 'retention_deletion'
	| 'migration'
	| 'catalog_mismatch'
	| 'unknown';

export interface RecordingCoverageQuery {
	startMs?: number;
	endMs?: number;
	minimumGapMs?: number;
	minimumCameraGapMs?: number;
	pageSize?: number;
	search?: string;
	state?: RecordingCoverageState;
	stream?: 'main' | 'sub';
	group?: string;
	pageToken?: string;
}

export interface RecordingCoverageRange {
	start_ms: number;
	end_ms: number;
}

export interface RecordingCoverageBucket extends RecordingCoverageRange {
	coverage_ms: number;
}

export interface RecordingGap {
	start_ms: number;
	end_ms: number | null;
	observed_end_ms: number;
	duration_ms: number;
	cause: RecordingGapCause;
	explanation: string;
	evidence_source: string;
	operational_event_id: string | null;
	before_href: string | null;
	after_href: string | null;
	health_href: string;
	logs_href: string;
}

export interface StreamRecordingCoverage {
	stream_id: string;
	recording_stream_id: string;
	recording_requested: boolean;
	writer_state: RecordingWriterState;
	last_frame_at_ms: number | null;
	last_write_at_ms: number | null;
	last_finalize_at_ms: number | null;
	last_catalog_commit_at_ms: number | null;
	oldest_retained_at_ms: number | null;
	newest_retained_at_ms: number | null;
	effective_retention_ms: number | null;
	recording_bytes: number;
	estimated_bytes_per_day: number;
	selected_coverage_ms: number;
	coverage_percent: number;
	gap_count: number;
	largest_gap_ms: number;
	playable_fragments: number;
	ranges: RecordingCoverageRange[];
	range_count: number;
	bucket_ms: number;
	buckets: RecordingCoverageBucket[];
	detail_truncated: boolean;
	gaps: RecordingGap[];
}

export interface CameraRecordingCoverage {
	camera_id: string;
	camera_name: string;
	groups: string[];
	state: RecordingCoverageState;
	recording_requested: boolean;
	policy: string;
	streams: StreamRecordingCoverage[];
	health_href: string;
}

export interface RecordingFinding {
	severity: string;
	camera_id: string;
	camera_name: string;
	stream_id: string | null;
	kind: string;
	message: string;
	started_at_ms: number | null;
	health_href: string;
	playback_href: string | null;
	logs_href: string;
}

export interface RecordingCoverageResponse {
	generated_at_ms: number;
	catalog_available: boolean;
	catalog_revision: number;
	catalog_updated_at_ms: number | null;
	window: {
		start_ms: number;
		end_ms: number;
		minimum_gap_ms: number;
	};
	totals: {
		cameras: number;
		healthy: number;
		degraded: number;
		paused_by_policy: number;
		not_configured: number;
		unknown: number;
		recording_bytes: number;
		estimated_bytes_per_day: number;
	};
	storage: {
		pressure: string;
		recording_state: string;
		available_bytes: number | null;
		effective_limit_bytes: number | null;
		recording_bytes: number;
		estimated_bytes_per_day: number;
		projected_retention_days: number | null;
		projection_assumption: string;
	};
	groups: string[];
	cameras: CameraRecordingCoverage[];
	findings: RecordingFinding[];
	next_page_token: string | null;
}

export type EventIconKey =
	| 'event'
	| 'person'
	| 'vehicle'
	| 'animal'
	| 'package'
	| 'motion'
	| 'doorbell'
	| 'sound'
	| 'story'
	| 'alert';

export type EventImageAvailability = 'none' | 'available' | 'unavailable';

export interface RecordingEvent {
	id: string;
	workflow?: import('./event-workflow').EventWorkflowState;
	source_id?: string;
	revision?: number;
	source: 'camera' | 'keeppeek';
	kind: string;
	start_time_ms: number;
	end_time_ms: number | null;
	confidence: number | null;
	bbox: [number, number, number, number] | null;
	bbox_attachment_id?: string | null;
	zone: string | null;
	text?: string | null;
	operational?: OperationalEventEvidence | null;
	thumbnail_url: string | null;
	thumbnail_blob?: Blob;
	attachments?: readonly RecordingEventAttachment[];
	canonical_attachment_id?: string | null;
	icon_key?: EventIconKey;
	rejected_icon_key?: string | null;
	image_availability?: EventImageAvailability;
	object?: RecordingEventObject | null;
	related_objects?: readonly RecordingEventObject[];
	scene?: RecordingEventScene | null;
	visual_questions?: readonly RecordingEventQuestionAnswer[];
	carrier?: string | null;
	carrying_package?: boolean;
}

export type RecordingEventPersonIdentityStatus = 'not_evaluated' | 'unknown' | 'known';

export interface RecordingEventObject {
	class_name: string;
	label: string | null;
	confidence: number | null;
	bbox: [number, number, number, number] | null;
	person?: {
		identity_status: RecordingEventPersonIdentityStatus;
		person_id: string | null;
		name: string | null;
		match_confidence: number | null;
		face_bbox: [number, number, number, number] | null;
	} | null;
	vehicle?: {
		license_plate: string | null;
		color: string | null;
		make: string | null;
		model: string | null;
	} | null;
	animal?: {
		species: string | null;
		name: string | null;
	} | null;
	package?: {
		carrier: string | null;
		state: string | null;
	} | null;
}

export interface RecordingEventScene {
	summary: string;
	detail: string | null;
	tags: string[];
	model_id: string | null;
	generated_at_ms: number | null;
}

export interface RecordingEventQuestionAnswer {
	id: string;
	question: string;
	answer: string;
	confidence: number | null;
	matched: boolean;
}

export type OperationalEventKind =
	'camera_offline' | 'stream_stale' | 'decode_unavailable' | 'recording_interrupted';

export interface OperationalEventEvidence {
	kind: OperationalEventKind;
	severity: 'warning' | 'critical';
	cause: string;
	explanation: string;
	affected_streams: string[];
	recording_interrupted: boolean;
	evidence_source: string;
	stream_id: string | null;
	duration_ms: number | null;
	recovered: boolean;
}

export interface RecordingEventAttachment {
	id: string;
	type: string;
	content_type: string;
	byte_length: number | null;
	ordinal: number;
	timestamp_ms: number | null;
	text?: string | null;
}

export interface RecordingEventsResponse {
	camera_id: string;
	date: string;
	events: RecordingEvent[];
}

export interface SanitizedStorage {
	archive?: import('./proto/webrtc_pb').ArchiveSettings;
	named_volumes?: import('./proto/webrtc_pb').StorageVolumeConfiguration;
	medium_term_path: string;
	long_term_path: string;
	recording_catalog_path: string;
	event_thumbnail_path: string;
	event_thumbnail_max_mb: number;
	short_term_secs: number;
	medium_term_secs: number;
	flush_interval_secs: number;
	write_buffer_bytes: number;
	pre_recording_stream_max_bytes?: number;
	pre_recording_global_max_bytes?: number;
	long_term_max_gb: number;
	minimum_free_gb?: number;
	maximum_used_percent?: number | null;
	warning_free_gb?: number;
	critical_free_gb?: number;
	cleanup_hysteresis_gb?: number;
}

export interface RecordingCapacityEstimate {
	estimated_bitrate_bps: number;
	bytes_per_day: number;
	known_streams: number;
	unknown_streams: number;
	estimated_retention_days: number | null;
}

export interface SanitizedConfig {
	host: string;
	port: number;
	configuration_revision?: string;
	storage: SanitizedStorage;
	camera_count: number;
	recording_estimate: RecordingCapacityEstimate;
}

export interface SettingsConfigUpdate {
	host: string;
	port: number;
	expected_configuration_revision?: string;
	storage: SanitizedStorage;
	move_existing_recordings: boolean;
}

export interface SettingsConfigUpdateResponse {
	config: SanitizedConfig;
	restart_required: boolean;
}

export type CameraBackend = 'auto' | 'retina' | 'reo-proto';

export type CameraTransport = 'tcp' | 'udp';

export type CameraRecordingMode = 'off' | 'sub' | 'main' | 'both' | 'event-boost' | 'event-only';

export type EventRecordingStream = 'main' | 'sub';

export type RecordedAudioSettings = AudioOffsetSettings;

export type AudioOffsetSettings = {
	default_offset_ms?: number;
	main_offset_ms?: number;
	sub_offset_ms?: number;
};

export interface CameraSettings {
	id: string;
	ip: string;
	configuration_revision?: string;
	display_name: string | null;
	manufacturer_override: string | null;
	username_configured: boolean;
	password_configured: boolean;
	onvif_port: number | null;
	http_port: number | null;
	main_rtsp_url: string | null;
	sub_rtsp_url: string | null;
	uid_configured: boolean;
	backend: CameraBackend;
	transport: CameraTransport;
	record_generic_motion_events: boolean;
	recording_mode: CameraRecordingMode;
	event_recording_duration_secs: number;
	event_pre_recording_duration_secs?: number;
	event_recording_stream?: EventRecordingStream;
	recorded_audio?: AudioOffsetSettings;
	live_audio?: AudioOffsetSettings;
	health: CameraHealth['state'] | null;
	model: string | null;
}

export interface DiscoveredCameraSettings {
	ip: string;
	brand: string;
	name: string | null;
	model: string | null;
	onvif_port: number | null;
	sources: string[];
	configured: boolean;
	health: CameraHealth['state'] | null;
	catalog?: CameraCatalogCamera | null;
}

export interface CameraCatalogInfo {
	version: string;
	tag: string;
	generated_at: string;
	camera_count: number;
	website_url: string;
}

export interface CameraCatalogCamera {
	id: string;
	brand: string;
	model: string;
	aliases: string[];
	camera_type: string;
	resolution_label: string | null;
	megapixels: number | null;
	sensor: string | null;
	field_of_view: string | null;
	night_vision: string | null;
	ip_rating: string | null;
	ik_rating: string | null;
	two_way_audio: boolean | null;
	release_year: number | null;
	community_notes_count: number;
	protocols: string[];
	codecs: string[];
	streams: CameraCatalogStream[];
	sources: string[];
	stream_hints: CameraCatalogStreamHints | null;
}

export interface CameraCatalogStream {
	name: string;
	resolution: string | null;
	fps: number | null;
	codec: string | null;
}

export interface CameraCatalogStreamHints {
	main_rtsp_url: string | null;
	sub_rtsp_url: string | null;
}

export interface CameraStreamProbeResult {
	main_rtsp_url: string | null;
	sub_rtsp_url: string | null;
	onvif_port: number | null;
	manufacturer: string | null;
	model: string | null;
	firmware_version: string | null;
	serial_number: string | null;
	hardware_id: string | null;
	profiles: ProfileSummary[];
	streams: CameraStreamVerification[];
	onvif_error: string | null;
}

export interface CameraStreamVerification {
	stream: 'main' | 'sub';
	verified: boolean;
	codec: string | null;
	resolution: string | null;
	declared_fps: number | null;
	frames_received: number;
	keyframe_received: boolean;
	elapsed_ms: number;
	error: string | null;
}

export type CameraLoginProbeMethod = 'reolink' | 'onvif' | 'rtsp' | 'unknown';

export type CameraLoginProbeFailureKind =
	| 'auth_failed'
	| 'lockout_or_rate_limited'
	| 'timeout'
	| 'tls_error'
	| 'unreachable'
	| 'credentials_missing'
	| 'unknown';

export interface CameraLoginProbeResult {
	source_id: string;
	ok: boolean;
	method: CameraLoginProbeMethod;
	failure_kind: CameraLoginProbeFailureKind | null;
	summary: string;
	elapsed_ms: number;
}

export interface CameraOnboardingDefaults {
	username_configured: boolean;
	password_configured: boolean;
	networks: CameraDiscoveryNetwork[];
}

export interface CameraDiscoveryNetwork {
	cidr: string;
	interface_name: string;
	preferred: boolean;
}

export interface CameraSettingsUpdate {
	expected_configuration_revision?: string;
	display_name?: string | null;
	manufacturer?: string | null;
	username?: string;
	password?: string;
	onvif_port?: number | null;
	http_port?: number | null;
	main_rtsp_url?: string | null;
	sub_rtsp_url?: string | null;
	uid?: string | null;
	backend?: CameraBackend;
	transport?: CameraTransport;
	record_generic_motion_events?: boolean;
	recording_mode?: CameraRecordingMode;
	event_recording_duration_secs?: number;
	event_pre_recording_duration_secs?: number;
	event_recording_stream?: EventRecordingStream;
	recorded_audio?: AudioOffsetSettings;
	live_audio?: AudioOffsetSettings;
}

export interface CameraSettingsUpdateResponse {
	camera: CameraSettings;
	restart_required: boolean;
	configuration_revision?: string;
}

export type ConfigurationValueSource = 'built-in' | 'default' | 'template' | 'override';

export type ConfigurationImpact =
	'immediate' | 'reconnect-camera' | 'restart-component' | 'restart-server';

export type ConfigurationIssue = {
	camera_id: string | null;
	field: string;
	severity: 'info' | 'warning' | 'error';
	code: string;
	message: string;
	required_capability: string | null;
};

export type ConfigurationPatchValue<T> = { operation: 'set'; value: T } | { operation: 'clear' };

export type CameraConfigurationPatch = {
	display_name?: ConfigurationPatchValue<string>;
	manufacturer?: ConfigurationPatchValue<string>;
	username_secret_reference?: ConfigurationPatchValue<string>;
	password_secret_reference?: ConfigurationPatchValue<string>;
	onvif_port?: ConfigurationPatchValue<number>;
	http_port?: ConfigurationPatchValue<number>;
	main_rtsp_url?: ConfigurationPatchValue<string>;
	sub_rtsp_url?: ConfigurationPatchValue<string>;
	uid_secret_reference?: ConfigurationPatchValue<string>;
	backend?: ConfigurationPatchValue<CameraBackend>;
	transport?: ConfigurationPatchValue<CameraTransport>;
	record_generic_motion_events?: ConfigurationPatchValue<boolean>;
	recording_mode?: ConfigurationPatchValue<CameraRecordingMode>;
	event_recording_duration_secs?: ConfigurationPatchValue<number>;
	event_pre_recording_duration_secs?: ConfigurationPatchValue<number>;
	event_recording_stream?: ConfigurationPatchValue<EventRecordingStream>;
};

export type CameraDefaultPatch = Pick<
	CameraConfigurationPatch,
	| 'username_secret_reference'
	| 'password_secret_reference'
	| 'backend'
	| 'transport'
	| 'record_generic_motion_events'
	| 'recording_mode'
	| 'event_recording_duration_secs'
	| 'event_pre_recording_duration_secs'
	| 'event_recording_stream'
>;

export type PrivacyWindow = {
	weekdays: number[];
	start: string;
	end: string;
};

export type PrivacyOverride = {
	actor: string;
	reason: string;
	accepted_at_ms: number;
	expires_at_ms: number;
};

export type PrivacySchedule = {
	enabled: boolean;
	timezone: string;
	windows: PrivacyWindow[];
	temporary_override: PrivacyOverride | null;
	keep_camera_connected: boolean;
};

export type PrivacySchedulePatch = ConfigurationPatchValue<PrivacySchedule>;

export type PrivacyConfigurationPatch = {
	schedule: PrivacySchedulePatch;
};

export type PrivacyStatus = {
	configured: boolean;
	active: boolean;
	enabled: boolean;
	timezone: string;
	next_transition_at_ms: number | null;
	configured_source: 'none' | 'default' | 'camera';
	effective_source: 'none' | 'default' | 'camera' | 'override';
	override_expires_at_ms: number | null;
	override_actor: string | null;
	override_reason: string | null;
	blocked_capabilities: string[];
	error: string | null;
	revision: number;
};

export type ConfigurationTargetSelector =
	| { mode: 'camera-ids'; camera_ids: string[] }
	| {
			mode: 'filtered-cameras';
			search: string;
			backend?: CameraBackend;
			recording_mode?: CameraRecordingMode;
	  }
	| { mode: 'group'; group_id: string }
	| { mode: 'all-cameras' };

export type ConfigurationChange =
	| { mode: 'patch'; patch: CameraConfigurationPatch }
	| { mode: 'template'; template_id: string }
	| { mode: 'defaults'; patch: CameraDefaultPatch }
	| { mode: 'privacy'; patch: PrivacyConfigurationPatch }
	| { mode: 'privacy-defaults'; patch: PrivacyConfigurationPatch };

export type ConfigurationPlanRequest = {
	expected_configuration_revision: string;
	targets?: ConfigurationTargetSelector;
	change: ConfigurationChange;
};

export type ConfigurationTemplateValues = {
	username_secret_reference?: string;
	password_secret_reference?: string;
	onvif_port?: number;
	http_port?: number;
	backend?: CameraBackend;
	transport?: CameraTransport;
	record_generic_motion_events?: boolean;
	recording_mode?: CameraRecordingMode;
	event_recording_duration_secs?: number;
	event_pre_recording_duration_secs?: number;
	event_recording_stream?: EventRecordingStream;
};

export type ConfigurationTemplate = {
	template_id: string;
	version: number;
	name: string;
	description: string;
	values: ConfigurationTemplateValues;
	created_at_ms: number;
	updated_at_ms: number;
};

export type EffectiveSecretValue = {
	default_configured: boolean;
	override_configured: boolean;
	effective_configured: boolean;
	source: ConfigurationValueSource;
	runtime_applied: boolean;
	warning: string | null;
};

export type EffectiveConfigurationValue<T> = {
	configured_default: T | null;
	camera_override: T | null;
	effective: T;
	source: ConfigurationValueSource;
	runtime_applied: boolean;
	warning: string | null;
};

export type CameraEffectiveConfiguration = {
	camera: CameraSettings;
	group_ids: string[];
	username: EffectiveSecretValue;
	password: EffectiveSecretValue;
	backend: EffectiveConfigurationValue<CameraBackend>;
	transport: EffectiveConfigurationValue<CameraTransport>;
	record_generic_motion_events: EffectiveConfigurationValue<boolean>;
	recording_mode: EffectiveConfigurationValue<CameraRecordingMode>;
	event_recording_duration_secs: EffectiveConfigurationValue<number>;
	event_pre_recording_duration_secs?: EffectiveConfigurationValue<number>;
	event_recording_stream?: EffectiveConfigurationValue<EventRecordingStream>;
	privacy: PrivacySchedule | null;
	privacy_status: PrivacyStatus;
};

export type CameraDefaultValues = {
	username_configured: boolean;
	password_configured: boolean;
	configured_backend: CameraBackend | null;
	effective_backend: CameraBackend;
	configured_transport: CameraTransport | null;
	effective_transport: CameraTransport;
	configured_record_generic_motion_events: boolean | null;
	effective_record_generic_motion_events: boolean;
	configured_recording_mode: CameraRecordingMode | null;
	effective_recording_mode: CameraRecordingMode;
	configured_event_recording_duration_secs: number | null;
	effective_event_recording_duration_secs: number;
	configured_event_pre_recording_duration_secs?: number | null;
	effective_event_pre_recording_duration_secs?: number;
	configured_event_recording_stream?: EventRecordingStream | null;
	effective_event_recording_stream?: EventRecordingStream;
	privacy: PrivacySchedule | null;
};

export type ConfigurationLimits = {
	maximum_templates: number;
	maximum_template_name_bytes: number;
	maximum_template_description_bytes: number;
	maximum_plan_targets: number;
	maximum_import_bytes: number;
};

export type ConfigurationDomain = {
	domain_id: string;
	label: string;
	owner_path: string;
	capability_id: string;
	readable: boolean;
	mutable: boolean;
	unavailable_reason: string | null;
};

export type ConfigurationSnapshot = {
	contract_version: number;
	configuration_revision: string;
	defaults: CameraDefaultValues;
	cameras: CameraEffectiveConfiguration[];
	templates: ConfigurationTemplate[];
	limits: ConfigurationLimits;
	domains: ConfigurationDomain[];
	privacy_default: PrivacySchedule | null;
};

export type ConfigurationPlanTarget = {
	camera_id: string;
	display_name: string;
	group_ids: string[];
	skipped: boolean;
	skip_reason: string | null;
};

export type ConfigurationFieldChange = {
	camera_id: string | null;
	field: string;
	old_configured_value: string;
	old_effective_value: string;
	new_configured_value: string;
	new_effective_value: string;
	source: ConfigurationValueSource;
	secret: boolean;
};

export type ConfigurationPlan = {
	plan_id: string;
	configuration_revision: string;
	expires_at_ms: number;
	authoritative_target_count: number;
	targets: ConfigurationPlanTarget[];
	changes: ConfigurationFieldChange[];
	issues: ConfigurationIssue[];
	impact: ConfigurationImpact;
	valid: boolean;
	apply_semantics: string;
};

export type ConfigurationActivation = {
	camera_id: string;
	status: 'applied' | 'reconnect-required' | 'restart-required' | 'failed';
	detail: string | null;
};

export type ConfigurationApplyResult = {
	plan_id: string;
	configuration_committed: boolean;
	snapshot: ConfigurationSnapshot;
	activations: ConfigurationActivation[];
	impact: ConfigurationImpact;
};

export type ConfigurationTemplateImportPreview = {
	preview_id: string;
	configuration_revision: string;
	expires_at_ms: number;
	templates: ConfigurationTemplate[];
	issues: ConfigurationIssue[];
	valid: boolean;
};

export interface Health {
	status: string;
}

export type LiveQuality = 'auto' | 'high' | 'low';

export interface ServerHealthResponse {
	status: 'healthy' | 'degraded';
	health_contract_version: number;
	generated_at_ms: number;
	uptime_seconds: number;
	version: string;
	totals: HealthTotals;
	system: SystemHealth;
	storage: StorageHealth;
	webrtc: WebRtcHealth;
	cameras: CameraHealth[];
	issues: HealthIssue[];
	operational_events?: RecordingEvent[];
}

export interface HealthTotals {
	configured_cameras: number;
	connected_cameras: number;
	fresh_cameras: number;
	decodable_cameras: number;
	recording_requested_cameras: number;
	recording_cameras: number;
	unknown_cameras: number;
	configured_video_streams: number;
	connected_video_streams: number;
	fresh_video_streams: number;
	decodable_video_streams: number;
	recording_requested_video_streams: number;
	recording_video_streams: number;
	ingress_fps: number;
	ingress_bitrate_bps: number;
	frames: number;
	keyframes: number;
	drops: number;
	errors: number;
	reconnects: number;
}

export type CameraHealthState =
	| 'starting'
	| 'healthy'
	| 'degraded'
	| 'stale'
	| 'reconnecting'
	| 'offline'
	| 'stopped'
	| 'unknown';

export type CameraHealthReason =
	| 'healthy'
	| 'starting'
	| 'not_expected'
	| 'battery_sleeping'
	| 'evidence_unavailable'
	| 'transport_disconnected'
	| 'transport_reconnecting'
	| 'transport_partially_connected'
	| 'no_stream_report'
	| 'stream_report_stale'
	| 'frames_not_arriving'
	| 'frames_below_expected'
	| 'keyframes_missing'
	| 'ingress_reconnects'
	| 'ingress_drops'
	| 'ingress_errors'
	| 'recording_not_progressing'
	| 'unknown';

export interface CameraHealthDimensions {
	configured: boolean;
	expected: boolean;
	configured_video_streams: number;
	connected_video_streams: number | null;
	reporting_video_streams: number;
	fresh_video_streams: number;
	decodable_video_streams: number;
	configured_video_stream_ids: string[];
	connected_video_stream_ids: string[] | null;
	reporting_video_stream_ids: string[];
	fresh_video_stream_ids: string[];
	decodable_video_stream_ids: string[];
	transport_connected: boolean | null;
	latest_report_at_ms: number | null;
	report_age_ms: number | null;
	frames_fresh: boolean | null;
	decodable: boolean | null;
	recent_reconnects: number;
	recent_drops: number;
	recent_errors: number;
	recording_requested: boolean;
	recording_video_streams: number;
	recording_streams_progressing: number;
	recording_video_stream_ids: string[];
	recording_progressing_stream_ids: string[];
	recording_progressing: boolean | null;
	recording_progress_age_ms: number | null;
	session_duration_ms: number | null;
	recorded_main_duration_ms: number;
	recorded_sub_duration_ms: number;
	recorded_total_duration_ms: number;
	battery_configured: boolean;
	battery_registered: boolean | null;
	battery_last_seen_age_ms: number | null;
	battery_wake_pending_age_ms: number | null;
	battery_sleeping: boolean | null;
}

export interface CameraHealth {
	id: string;
	ip: string;
	name: string;
	manufacturer: string | null;
	model: string | null;
	firmware_version: string | null;
	backend?: string;
	transport?: string;
	state: CameraHealthState;
	reason?: CameraHealthReason;
	reason_codes?: CameraHealthReason[];
	detail?: string;
	dimensions?: CameraHealthDimensions | null;
	lifecycle: string | null;
	last_error: string | null;
	configured_profiles: ProfileSummary[];
	streams: StreamHealth[];
	privacy?: PrivacyStatus;
	pre_recording?: {
		enabled: boolean;
		active: boolean;
		selected_stream: EventRecordingStream;
		requested_ms: number;
		available_ms: number;
		retained_bytes: number;
		reason: string;
	};
}

export interface StreamHealthDimensions {
	expected: boolean;
	transport_connected: boolean | null;
	report_fresh: boolean;
	report_freshness_threshold_ms: number;
	frames_fresh: boolean;
	frame_freshness_threshold_ms: number;
	decodable: boolean;
	keyframe_freshness_threshold_ms: number;
	recent_reconnects: number;
	recent_drops: number;
	recent_errors: number;
	recording_requested: boolean;
	recording_progressing: boolean | null;
	recording_progress_age_ms: number | null;
	session_duration_ms: number;
	recorded_duration_ms: number;
}

export interface StreamHealth {
	type: string;
	codec?: string;
	resolution?: string;
	fps?: number;
	expected_fps?: number;
	kf_fps?: number;
	kbps?: number;
	max_frame_kb?: number;
	gap_min_ms?: number;
	gap_avg_ms?: number;
	gap_max_ms?: number;
	jitter_samples?: number;
	jitter_p50_ms?: number;
	jitter_p99_ms?: number;
	frames?: number;
	bytes?: number;
	keyframes?: number;
	reconnects?: number;
	drops?: number;
	errors?: number;
	updated_at_ms: number;
	report_age_ms: number;
	frame_updated_at_ms?: number | null;
	frame_age_ms?: number | null;
	keyframe_updated_at_ms?: number | null;
	keyframe_age_ms?: number | null;
	recent_reconnects?: number;
	recent_drops?: number;
	recent_errors?: number;
	state?: CameraHealthState;
	reason?: CameraHealthReason;
	reason_codes?: CameraHealthReason[];
	detail?: string;
	dimensions?: StreamHealthDimensions | null;
}

export interface HealthIssue {
	severity: 'critical' | 'warning' | 'info';
	scope: string;
	message: string;
	camera_id?: string | null;
	operational_event_id?: string | null;
	timeline_start_ms?: number | null;
	timeline_end_ms?: number | null;
}

export type SupervisorUpdateChannel = 'release' | 'main' | 'local';
export type SupervisorUpdateMode = 'notify' | 'auto' | 'manual';
export type SupervisorUpdateState =
	'idle' | 'checking' | 'downloading' | 'staged' | 'applying' | 'error';

export interface SupervisorUpdateStatus {
	supervised: boolean;
	active_channel: SupervisorUpdateChannel | null;
	configured_channel: 'release' | 'main' | null;
	update_mode: SupervisorUpdateMode;
	update_check_supported: boolean;
	update_check_unavailable_reason: string | null;
	running_slot: string | null;
	running_version: string | null;
	pending_slot: string | null;
	pending_version: string | null;
	last_checked_unix_ms: number | null;
	allow_local: boolean;
	status_detail: string | null;
	build_commit_sha?: string | null;
	build_seq?: number | null;
	build_channel?: string | null;
	supervisor_version?: string | null;
	runner_protocol_version?: number;
	up_to_date?: boolean | null;
	update_available?: boolean | null;
	remote_tag?: string | null;
	remote_version?: string | null;
	remote_build_seq?: number | null;
	remote_commit_sha?: string | null;
	requires_fresh_install?: boolean;
	breaking_runner_reason?: string | null;
	installer_url?: string | null;
	update_state?: SupervisorUpdateState;
	last_update_error?: string | null;
}

export interface UpdateCheckResult {
	channel: 'release' | 'main';
	current_version: string;
	not_modified: boolean;
	compatible_tag: string | null;
	compatible_version: string | null;
	signed_manifest_available: boolean;
	standalone_binary_available: boolean;
	newer_major_version: string | null;
	requires_fresh_install: boolean;
	checked_at_unix_ms: number;
	update_available: boolean;
	supervisor: SupervisorUpdateStatus | null;
	compatible_build_seq?: number | null;
	compatible_commit_sha?: string | null;
	up_to_date?: boolean;
	breaking_runner_reason?: string | null;
	installer_url?: string | null;
	current_commit_sha?: string | null;
	current_build_seq?: number | null;
}

export type SupervisorUpdateCheckResult = UpdateCheckResult;

export interface SetUpdateSettingsResult {
	supervisor: SupervisorUpdateStatus;
}

export interface ApplyUpdateResult {
	channel: SupervisorUpdateChannel | null;
	queued: boolean;
	detail: string;
	supervisor: SupervisorUpdateStatus;
}

export interface SystemHealth {
	host_name: string | null;
	os_name: string | null;
	os_version: string | null;
	kernel_version: string | null;
	architecture: string;
	system_uptime_seconds: number;
	boot_time_seconds: number;
	logical_cores: number;
	physical_cores: number | null;
	cpu_brand: string | null;
	system_cpu_percent: number;
	process: ProcessHealth;
	memory: MemoryHealth;
	load: LoadHealth;
	cpus: CpuHealth[];
	network_egress_bps: number;
	networks: NetworkHealth[];
	disks: DiskHealth[];
	temperatures: TemperatureHealth[];
	timezone_name?: string | null;
	timezone_offset_seconds?: number | null;
	config_file_path?: string | null;
	supervisor?: SupervisorUpdateStatus | null;
}

export interface ProcessHealth {
	pid: number;
	name: string | null;
	executable: string | null;
	working_directory: string | null;
	cpu_percent: number | null;
	cpu_capacity_percent: number | null;
	cpu_core_equivalents: number | null;
	resident_memory_bytes: number | null;
	memory_capacity_percent: number | null;
	virtual_memory_bytes: number | null;
	started_at_seconds: number | null;
	uptime_seconds: number | null;
	tasks: number | null;
	read_bytes_per_second: number | null;
	write_bytes_per_second: number | null;
	total_read_bytes: number | null;
	total_written_bytes: number | null;
}

export interface MemoryHealth {
	total_bytes: number;
	used_bytes: number;
	available_bytes: number;
	total_swap_bytes: number;
	used_swap_bytes: number;
}

export interface LoadHealth {
	one_minute: number;
	five_minutes: number;
	fifteen_minutes: number;
}

export interface CpuHealth {
	name: string;
	usage_percent: number;
	frequency_mhz: number;
}

export interface NetworkHealth {
	name: string;
	received_bytes_per_second: number;
	transmitted_bytes_per_second: number;
	received_packets_per_second: number;
	transmitted_packets_per_second: number;
	receive_errors: number;
	transmit_errors: number;
	total_received_bytes: number;
	total_transmitted_bytes: number;
}

export interface DiskHealth {
	name: string;
	kind: string;
	file_system: string;
	mount_point: string;
	total_bytes: number;
	available_bytes: number;
	used_bytes: number;
	removable: boolean;
	stores_recordings: boolean;
}

export interface TemperatureHealth {
	label: string;
	current_celsius: number | null;
	max_celsius: number | null;
	critical_celsius: number | null;
}

export interface StorageHealth {
	medium_term_path: string;
	long_term_path: string;
	paths_are_same: boolean;
	short_term_seconds: number;
	medium_term_seconds: number;
	flush_interval_seconds: number;
	write_buffer_bytes: number;
	pre_recording_stream_max_bytes?: number;
	pre_recording_global_max_bytes?: number;
	long_term_max_bytes: number;
	minimum_free_bytes?: number;
	maximum_used_percent?: number | null;
	warning_free_bytes?: number;
	critical_free_bytes?: number;
	cleanup_hysteresis_bytes?: number;
	catalog_bytes: number | null;
	catalog: CatalogHealth | null;
	safety?: StorageSafetyHealth | null;
	demand: RecordingDemandHealth;
}

export interface StorageSafetyHealth {
	pressure: 'normal' | 'warning' | 'critical';
	recording_state: 'active' | 'degraded' | 'paused';
	total_bytes: number | null;
	available_bytes: number | null;
	keeppeek_bytes: number | null;
	effective_limit_bytes: number | null;
	cleanup_target_bytes: number | null;
	warning_free_bytes: number;
	critical_free_bytes: number;
	recovery_free_bytes: number;
	last_evaluation_at_ms: number | null;
	last_evaluation_trigger: 'startup' | 'segment_finalized' | 'periodic' | null;
	cleanup_running: boolean;
	last_cleanup_started_at_ms: number | null;
	last_cleanup_ended_at_ms: number | null;
	last_cleanup_files_removed: number;
	last_cleanup_bytes_removed: number;
	last_cleanup_reason: 'archive_cap' | 'filesystem_headroom' | 'combined' | 'reconciliation' | null;
	last_failure_at_ms: number | null;
	last_failure: string | null;
	last_recovered_at_ms: number | null;
	blocked_by_retention?: boolean;
	retention_held_files?: number;
}

export interface CatalogHealth {
	recording_files: number;
	finalized_files: number;
	active_files: number;
	protected_files?: number;
	recording_bytes?: number;
	fragments: number;
	fragment_bytes: number;
	events: number;
	open_events: number;
	event_thumbnails: number;
	oldest_recording_at_ms?: number | null;
	newest_recording_at_ms?: number | null;
}

export interface RecordingDemandHealth {
	active_streams: number;
	total_viewers: number;
	leased_streams: number;
	streams: RecordingDemandStreamHealth[];
}

export interface RecordingDemandStreamHealth {
	stream_id: string;
	viewers: number;
	lease_remaining_ms: number | null;
}

export interface WebRtcHealth {
	active_sessions: number;
	adaptive_sessions: number;
	browser_sessions: number;
	browser_tracks: number;
	fixed_sessions: number;
	active_main: number;
	active_sub: number;
	requested_auto: number;
	requested_high: number;
	requested_low: number;
	estimated_bitrate_min_bps: number | null;
	estimated_bitrate_avg_bps: number | null;
	estimated_bitrate_max_bps: number | null;
	source_bitrate_bps: number;
	published_frames: number;
	published_bytes: number;
	delivered_frames: number;
	written_frames: number;
	queue_capacity: number;
	queued_frames: number;
	queue_depth_max: number;
	queue_high_water: number;
	queue_drops: number;
	queue_discarded_frames: number;
	queue_recovery_drops: number;
	session_queues: WebRtcSessionQueueHealth[];
	sources: WebRtcSourceHealth[];
}

export interface WebRtcSessionQueueHealth {
	session_id: number;
	session_id_key?: string;
	track_id: string | null;
	camera_ip: string;
	stream: 'main' | 'sub';
	depth: number;
	high_water: number;
	written_frames: number;
	full_drops: number;
	discarded_frames: number;
	recovery_drops: number;
}

export interface LiveAudioTimingHealth {
	configured_offset_ms: number;
	applied_offset_ms: number;
	preview: boolean;
	held_audio_bytes: number;
	held_video_bytes: number;
	held_video_frames: number;
	capacity_drops: number;
	expired_drops: number;
}

export interface WebRtcSourceHealth {
	camera_ip: string;
	stream: 'main' | 'sub';
	subscribers: number;
	bitrate_bps: number | null;
	has_keyframe: boolean;
	keyframe_age_ms: number | null;
	live_audio?: LiveAudioTimingHealth | null;
}

export type LogLevel = 'trace' | 'debug' | 'info' | 'warn' | 'error';

export interface ServerLogEntry {
	sequence: number;
	timestamp_ms: number;
	level: LogLevel;
	target: string;
	message: string;
	fields: Record<string, unknown>;
	file?: string;
	line?: number;
}

export interface BrowserLogEntry extends ServerLogEntry {
	source: 'console' | 'window-error' | 'unhandled-rejection';
	stack?: string;
}

export interface LogBufferStats {
	entry_count: number;
	byte_count: number;
	evicted_entries: number;
	max_entries: number;
	max_bytes: number;
	active_streams: number;
	max_streams: number;
}

export interface LogSnapshot {
	entries: ServerLogEntry[];
	oldest_sequence: number | null;
	newest_sequence: number | null;
	truncated: boolean;
	stats: LogBufferStats;
	generation?: string;
}

export interface ReportingStatus {
	configured: boolean;
	origin?: string;
	retention_days?: number;
}

export type ReportingAuditEventName = 'start' | 'cancel' | 'local_download' | 'complete' | 'failed';

export interface ReportingAuditPayload {
	event: ReportingAuditEventName;
	mode?: 'logs_only' | 'screen';
	report_id?: string;
}

export interface LoggingSettings {
	active_filter: string;
	default_filter: string;
	filter_error: string | null;
	version: string;
	buffer: LogBufferStats;
}

export interface CreateRequest {
	offer: SdpOffer;
}

export interface CreateResponse {
	session_id: string;
	answer: SdpAnswer;
}

export interface DeleteRequest {
	session_id: string;
}

export interface SdpOffer {
	type: string;
	sdp: string;
}

export interface SdpAnswer {
	type: string;
	sdp: string;
}

export interface Status {
	code: number;
	message: string;
}

export type RestoreState =
	| 'RESTORE_STATE_UNSPECIFIED'
	| 'RESTORE_STATE_STAGING'
	| 'RESTORE_STATE_AWAITING_RESTART'
	| 'RESTORE_STATE_VERIFYING'
	| 'RESTORE_STATE_COMPLETE'
	| 'RESTORE_STATE_ROLLING_BACK'
	| 'RESTORE_STATE_ROLLED_BACK'
	| 'RESTORE_STATE_FAILED';

export interface RestoreRecord {
	restoreId?: string;
	planId?: string;
	backupId?: string;
	state: RestoreState;
	createdAtUnixMs?: string | number;
	updatedAtUnixMs?: string | number;
	rollbackExpiresAtUnixMs?: string | number;
	targetRevision?: string;
	restartRequired?: boolean;
}
