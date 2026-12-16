import { observedPartCount } from '../../src/lib/runtime-profiles';
import { createHash } from 'node:crypto';
import { isIP } from 'node:net';
import type { BrowserSession } from '../../src/lib/external-authentication.svelte';
import {
	protoLiveAudioSettings,
	protoRecordedAudioSettings,
	recordedAudioSettings
} from '../../src/lib/recorded-audio';
import {
	ExternalAuthenticationConfigurationSchema,
	ExternalAuthenticationResultSchema,
	ExternalIdentityListSchema,
	BrowserSessionListSchema,
	ExportArtifactKind,
	StoredMediaMessageSchema,
	TimelapseEstimateSchema,
	TimelapseGapReason,
	TimelapseGapSchema,
	TimelapseJobSummarySchema,
	TimelapsePlanItemSchema,
	TimelapsePlanResultSchema,
	TimelapseSampleDeliverySchema,
	TimelapseSampleEndSchema,
	TimelapseSampleSchema,
	CoverageWindowSchema,
	RecordingCoverageResultSchema,
	RecordingCoverageStorageSchema,
	RecordingCoverageTotalsSchema,
	ReportingAuditResultSchema,
	ReportingGrantResultSchema,
	ReportingResultSchema,
	ReportingStatusResultSchema,
	type GetRecordingCoverage,
	type PlanTimelapse,
	type RecordingCoverageResult,
	type ReportingCommand,
	type ReportingResult,
	type UsageReportingCommand,
	type UsageReportingResult,
	type McpAccessCommand,
	type McpAccessResult
} from '../../src/lib/proto/webrtc_pb';
import {
	create,
	fromBinary,
	toBinary,
	type JsonObject,
	type MessageInitShape
} from '@bufbuild/protobuf';
import { AnySchema, durationFromMs, timestampFromDate } from '@bufbuild/protobuf/wkt';
import type { Page } from '@playwright/test';
import {
	AccessAuditEventSchema,
	AccessAuditResultSchema,
	AccessCredentialResultSchema,
	AccessCredentialSchema,
	CameraDiscoveryResultSchema,
	CameraCatalogCameraSchema,
	CameraCatalogInfoSchema,
	CameraCatalogSearchResultSchema,
	CameraCatalogStreamHintsSchema,
	CameraCatalogStreamSchema,
	CameraLoginProbeFailureKind,
	CameraLoginProbeMethod,
	CameraLoginProbeResultSchema,
	CameraStreamProbeResultSchema,
	CameraStreamVerificationSchema,
	CameraBackend as ProtoCameraBackend,
	CameraRecordingMode as ProtoCameraRecordingMode,
	EventRecordingStream as ProtoEventRecordingStream,
	CameraConfigurationResultSchema,
	CameraDeviceCapabilitiesSchema,
	CameraInfoSchema,
	CameraDiscoveryNetworkSchema,
	CameraOnboardingDefaultsSchema,
	CameraManufacturerResultSchema,
	CameraSettingsSchema,
	CameraHealthSnapshotSchema,
	PreRecordingDiagnosticsSchema,
	PreRecordingReason,
	CameraHealthDimensionsSnapshotSchema,
	AccessKeyResultSchema,
	AccessRole as ProtoAccessRole,
	AccessSessionResultSchema,
	AccessSessionSchema,
	ApplyUpdateResultSchema,
	CatalogHealthSnapshotSchema,
	CheckForUpdatesResultSchema,
	StorageVolumeResultSchema,
	CameraTransport as ProtoCameraTransport,
	CameraDefaultValuesSchema,
	CameraEffectiveConfigurationSchema,
	CameraTemplateValuesSchema,
	ControlEnvelopeSchema,
	ConfigurationActivationSchema,
	ConfigurationActivationStatus,
	ConfigurationApplyResultSchema,
	ConfigurationDomainSchema,
	ConfigurationErrorCode,
	ConfigurationErrorSchema,
	ConfigurationFieldChangeSchema,
	ConfigurationImpact as ProtoConfigurationImpact,
	ConfigurationIssueSchema,
	ConfigurationIssueSeverity,
	ConfigurationLimitsSchema,
	ConfigurationPlanSchema,
	ConfigurationPlanTargetSchema,
	ConfigurationResultSchema,
	ConfigurationSnapshotSchema,
	ConfigurationTemplateDocumentResultSchema,
	ConfigurationTemplateImportPreviewSchema,
	ConfigurationTemplateSchema,
	ConfigurationValueSource as ProtoConfigurationValueSource,
	CodecDescriptorSchema,
	DataChannelKind,
	DeliveryTransport,
	DiscoveredCameraSchema,
	DiskHealthSnapshotSchema,
	EventAttachmentDescriptorSchema,
	EventAttachmentChunkSchema,
	EventBoundingBoxSchema,
	EventExportSeedSchema,
	EventSearchDeliverySchema,
	EventSearchHitSchema,
	EventSearchKeyframeSchema,
	EventSearchMediaChunkSchema,
	EventSearchMediaDeliverySchema,
	EventSearchMediaEndSchema,
	EventSearchMessageSchema,
	EventSearchQueryEndSchema,
	EventSearchResultSchema,
	EventImageFilter,
	EventImageAvailability,
	EventMessageSchema,
	EventOrigin,
	EventSchema,
	EventSubscriptionDeliverySchema,
	ErrorCode,
	ErrorSchema,
	EffectiveBoolValueSchema,
	EffectiveCameraBackendValueSchema,
	EffectiveCameraRecordingModeValueSchema,
	EffectiveCameraTransportValueSchema,
	EffectiveSecretValueSchema,
	EffectiveUint32ValueSchema,
	ExportDownloadResultSchema,
	ExportFileChunkSchema,
	ExportJobListSchema,
	ExportJobSchema,
	ExportJobStatus,
	ExportMessageSchema,
	ExportMissingRangeSchema,
	HealthAudioProfileSummarySchema,
	HealthIssueSnapshotSchema,
	HealthProfileSummarySchema,
	HealthTotalsSnapshotSchema,
	LiveAudioTimingSchema,
	LogBufferStatsSchema,
	LogEntrySchema,
	LogSnapshotResultSchema,
	LogStreamEventSchema,
	LoadHealthSnapshotSchema,
	LoggingSettingsResultSchema,
	MetricsSnapshotResultSchema,
	SubscribeLogsResultSchema,
	MediaKind,
	MotionDetectionResultSchema,
	MessageSchema,
	MediaDataFormatSchema,
	MemoryHealthSnapshotSchema,
	NetworkHealthSnapshotSchema,
	OkSchema,
	NotificationSchema,
	NotificationClearResultSchema,
	NotificationDeliveryAttemptSchema,
	NotificationHistoryEventSchema,
	NotificationHistoryGroupSchema,
	NotificationHistorySchema,
	NotificationInboxSchema,
	NotificationItemSchema,
	NotificationMutationResultSchema,
	NotificationRuleListSchema,
	NotificationRuleRecordSchema,
	NotificationRuleResultSchema,
	NotificationTestResultSchema,
	CloudNotificationFailureCode as ProtoCloudNotificationFailureCode,
	CloudNotificationResultSchema,
	CloudNotificationSettingsSchema,
	CloudNotificationState as ProtoCloudNotificationState,
	CloudNotificationStatusSchema,
	CloudNotificationTestResultSchema,
	PtzCapabilitySchema,
	PtzPresetSchema,
	PtzResultSchema,
	ProcessHealthSnapshotSchema,
	RestartResultSchema,
	RecordingCapacityEstimateSchema,
	RecordingDemandHealthSnapshotSchema,
	RecordingDemandStreamHealthSnapshotSchema,
	ResponseSchema,
	RetentionBookmarkDeleteResultSchema,
	RetentionBookmarkListSchema,
	RetentionBookmarkResultSchema,
	RetentionBookmarkSchema,
	RtpDeliverySchema,
	RuntimeConfigurationResultSchema,
	RuntimeStorageConfigurationSchema,
	SanitizedRuntimeConfigurationSchema,
	SavedEventSearchResultSchema,
	ServerCapabilitiesSchema,
	ServerHealthSnapshotSchema,
	SetUpdateSettingsResultSchema,
	SourceSessionSchema,
	MediaStreamCapabilitySchema,
	MediaVariantCapabilitySchema,
	MqttConfigurationViewSchema,
	MqttIntegrationResultSchema,
	MqttRuntimeStatusSchema,
	MqttSettingsSnapshotSchema,
	MqttTestResultSchema,
	NotificationRuleConflictErrorSchema,
	PeekLayoutAudienceSchema,
	PeekLayoutRegistrySchema,
	PeekLayoutResultSchema,
	PeekLayoutSchema,
	PeekLayoutScope as ProtoPeekLayoutScope,
	PeekLayoutTileSchema,
	PeekWallDisplaySchema,
	PeekWallMediaFit,
	PeekWallStreamingMode,
	PeekWallTileShape,
	StoredMediaDeliverySchema,
	StoredMediaQueryDeliverySchema,
	StoredMediaQueryEndSchema,
	StoredMediaMode,
	StoredMediaQueryMessageSchema,
	StoredMediaQueryPageSchema,
	StoredMediaRangeSchema,
	StoredMediaStateSchema,
	StoredMediaStatus,
	StoredMediaObjectRepresentation,
	StoredMediaSourceCapabilitySchema,
	StoredMediaStreamCapabilitySchema,
	SubscriptionResultSchema,
	StorageHealthSnapshotSchema,
	StorageSafetyHealthSnapshotSchema,
	StorageWriteProbeResultSchema,
	StateEntrySchema,
	StateWatchSnapshotSchema,
	StateStoreErrorCode,
	StateStoreErrorSchema,
	StateStoreResultSchema,
	StreamHealthSnapshotSchema,
	StreamHealthDimensionsSnapshotSchema,
	SupervisorStatusSnapshotSchema,
	SupervisorUpdateChannel as ProtoSupervisorUpdateChannel,
	SupervisorUpdateMode as ProtoSupervisorUpdateMode,
	SupervisorUpdateState as ProtoSupervisorUpdateState,
	SystemHealthSnapshotSchema,
	TemperatureHealthSnapshotSchema,
	CpuHealthSnapshotSchema,
	VideoDataFormatSchema,
	VideoQuality,
	WebRtcHealthSnapshotSchema,
	WebRtcSessionQueueHealthSnapshotSchema,
	WebRtcSourceHealthSnapshotSchema,
	type Ok,
	type ExportJob,
	type RetentionBookmark as ProtoRetentionBookmark,
	type ConfigurationResult as ProtoConfigurationResult,
	type PeekLayoutRegistry as ProtoPeekLayoutRegistry,
	type StoredMediaState,
	type SubscribeMedia,
	type SubscriptionResult
} from '../../src/lib/proto/webrtc_pb';
import type {
	ApplyUpdateResult,
	CameraSettings,
	CameraSettingsUpdate,
	CameraSettingsUpdateResponse,
	CameraCatalogCamera,
	CameraCatalogInfo,
	CameraStreamProbeResult,
	CameraListItem,
	CameraLoginProbeResult,
	CameraOnboardingDefaults,
	ConfigurationApplyResult,
	ConfigurationPlan,
	ConfigurationSnapshot,
	ConfigurationTemplate,
	ConfigurationTemplateImportPreview,
	DiscoveredCameraSettings,
	MotionDetection,
	RecordingEvent,
	SanitizedConfig,
	ServerHealthResponse,
	SettingsConfigUpdate,
	SettingsConfigUpdateResponse,
	SupervisorUpdateChannel,
	SupervisorUpdateMode,
	SupervisorUpdateState,
	SupervisorUpdateStatus,
	UpdateCheckResult
} from '../../src/lib/types';
import type {
	NotificationHistoryGroup,
	NotificationInbox,
	NotificationItem,
	NotificationRuleDefinition,
	NotificationRuleRecord
} from '../../src/lib/notifications';
import type {
	CloudNotificationFailureCode,
	CloudNotificationSettings,
	CloudNotificationState,
	CloudNotificationStatus,
	CloudNotificationTestResult
} from '../../src/lib/control-client-cloud-notifications';
import type {
	MqttIntegration,
	MqttSettingsUpdate,
	MqttTestResult
} from '../../src/lib/integrations';

type DeepPartial<T> = T extends readonly (infer Item)[]
	? DeepPartial<Item>[]
	: T extends object
		? { [Key in keyof T]?: DeepPartial<T[Key]> }
		: T;

export type HealthFixture = DeepPartial<ServerHealthResponse>;

const defaultCameraCatalog: CameraCatalogInfo = {
	version: '2.1.0',
	tag: 'v2.1.0',
	generated_at: '2026-08-22T06:13:00Z',
	camera_count: 3433,
	website_url: 'https://www.cctv-database.com/'
};

export type StoredRangeFixture = {
	sourceId: string;
	streamId: 'main' | 'sub';
	startMs: number;
	endMs: number;
};

export type RetentionBookmarkFixture = {
	id: string;
	sourceId: string;
	streamId?: string;
	startMs: number;
	endMs: number;
	eventId?: string;
	label?: string;
	note?: string;
	createdBy?: string;
	createdAtMs?: number;
	protectedFiles?: number;
};

export type StoredEventFixture = {
	sourceId: string;
	event: RecordingEvent;
	thumbnail?: Uint8Array;
	thumbnailDescriptorOnly?: boolean;
};

export type MotionControlRequest = {
	sourceId: string;
	enabled: boolean;
};

export type ManufacturerControlRequest = {
	sourceId: string;
	manufacturer: string | null;
};

export type PtzControlRequest = {
	sourceId: string;
	action: 'continuous' | 'stop' | 'listPresets' | 'gotoPreset';
	pan?: number;
	tilt?: number;
	zoom?: number;
	presetId?: number;
};

export type ExportJobFixture = {
	jobId?: string;
	sourceId?: string;
	streamId?: 'main' | 'sub';
	requestedStartMs?: number;
	requestedEndMs?: number;
	alignedStartMs?: number;
	status: 'running' | 'partial' | 'ready' | 'failed' | 'cancelled' | 'expired';
	progress?: number;
	bytesWritten?: number;
	estimatedBytes?: number;
	fileName?: string;
	sha256?: string;
	expiresAtMs?: number;
	missingRanges?: Array<{ startMs: number; endMs: number }>;
	error?: string;
	retryable?: boolean;
	burnInTimestamp?: boolean;
	eventId?: string;
};

export type ExportControlRequest = {
	action: 'create' | 'list' | 'get' | 'cancel' | 'retry' | 'download';
	sourceId?: string;
	streamId?: string;
	startMs?: number;
	endMs?: number;
	eventId?: string;
	jobId?: string;
	allowPartial?: boolean;
	burnInTimestamp?: boolean;
};

export type StoredTimelineControlRequest = {
	sourceIds: string[];
	startMs: number;
	endMs: number;
	includeAttachments: boolean;
	includeAvailability: boolean;
	availabilityBucketMs: number | null;
};

export type EventSearchControlRequest = {
	queryId: string;
	eventIds: string[];
	sourceIds: string[];
	startMs: number;
	endMs: number;
	eventTypes: string[];
	origins: EventOrigin[];
	zones: string[];
	minimumConfidence: number | null;
	image: EventImageFilter;
	text: string | null;
	pageSize: number;
	pageToken: string;
	includePreviewKeyframes: boolean;
};

type FixtureCamera = CameraListItem & {
	groupIds?: string[];
	sounds?: Pick<MessageInitShape<typeof CameraDeviceCapabilitiesSchema>, 'quickReplies' | 'chimes'>;
};

export type ControlRequests = {
	doorbellSounds: { action: 'playQuickReply' | 'playChime'; sourceId: string; assetId: string }[];
	talkbackCommands: number;
	motion: MotionControlRequest[];
	ptz: PtzControlRequest[];
	manufacturer: ManufacturerControlRequest[];
	loggingFilters: string[];
	restarts: number;
	updateChecks: Array<'release' | 'main' | 'default'>;
	updateSettings: Array<{ channel: 'release' | 'main' | null; mode: SupervisorUpdateMode }>;
	applyUpdates: Array<'release' | 'main' | 'default'>;
	healthAfterApplyPolls: number;
	accessKeyReveals: number;
	accessKeyRotations: number;
	accessCredentialCreates: number;
	accessCredentialRotations: number;
	accessCredentialRevocations: number;
	accessSessionRevocations: number;
	createAuthorizations: Array<string | null>;
	discoveryNetworks: string[][];
	discoveryCancelIds: string[];
	discoveryPolls: number;
	catalogSearches: Array<{ query: string; limit: number | undefined; ip: string | undefined }>;
	cameraUpdates: Array<{ ip: string; update: CameraSettingsUpdate }>;
	removedCameraIps: string[];
	removedCameras: Array<{ ip: string; expectedConfigurationRevision: string }>;
	runtimeUpdates: SettingsConfigUpdate[];
	storageProbePaths: string[];
	storedOpens: Array<{
		storedMediaId: string;
		sourceId: string;
		streamId: string;
		timestampMs: number;
	}>;
	storedCloses: string[];
	storedSeeks: Array<{ storedMediaId: string; timestampMs: number }>;
	storedRefills: Array<{ storedMediaId: string; playbackTimeMs: number }>;
	storedTimelineQueries: StoredTimelineControlRequest[];
	eventSearchQueries: EventSearchControlRequest[];
	cancelledEventSearchQueries: string[];
	eventMediaFetches: string[];
	cancelledEventMedia: string[];
	maxConcurrentEventMedia: number;
	exportJobs: ExportControlRequest[];
	streamProbes: Array<{ ip: string; onvifPort: number | null }>;
	loginProbes: string[];
	notificationActions: string[];
	cloudNotificationActions: string[];
	mqttUpdates: MqttSettingsUpdate[];
	mqttTests: MqttSettingsUpdate[];
	mediaSubscriptions: Array<{
		subscriptionId: string;
		variantId: string;
		videoQuality: VideoQuality;
		previewOffsetMs?: number;
	}>;
	mediaUnsubscriptions: string[][];
	peekLayoutReads: number;
	peekLayoutUpdates: JsonObject[];
	runtimeProfileWatchKeys: string[];
	runtimeProfileWrites: Array<{
		key: string;
		expectedRevision: bigint | undefined;
		value: JsonObject;
	}>;
	configurationActions: string[];
	configurationPlans: Array<{ target: string; change: string }>;
	publishCapabilities(
		capabilityIds: readonly string[],
		cameras?: readonly CameraListItem[]
	): Promise<void>;
};

export type MockControlPeerOptions = {
	accessKey?: string;
	rotatedAccessKey?: string;
	initialAccessKeyPending?: boolean;
	accessRole?: 'administrator' | 'user';
	accessLocal?: boolean;
	requiredAccessKey?: string;
	reportedManufacturer?: string;
	discoveredCameras?: readonly DiscoveredCameraSettings[];
	discoveryPartialCameras?: readonly DiscoveredCameraSettings[];
	cameraCatalog?: CameraCatalogInfo;
	cameraCatalogSearchResults?: readonly CameraCatalogCamera[];
	streamProbeResult?: Partial<CameraStreamProbeResult>;
	streamProbeGate?: Promise<void>;
	loginProbeResult?: Partial<CameraLoginProbeResult>;
	loginProbeError?: string;
	loginProbeGate?: Promise<void>;
	onboardingDefaults?: CameraOnboardingDefaults;
	discoveryGate?: Promise<void>;
	cameraUpdateResult?: CameraSettingsUpdateResponse;
	cameraUpdateError?: string;
	cameraUpdateConflictRevision?: string;
	cameraRemoveConflictRevision?: string;
	cameraRemoveError?: string;
	cameraRemoveErrors?: readonly string[];
	cameraSettings?: readonly CameraSettings[];
	cameraSettingsSequence?: readonly (readonly CameraSettings[])[];
	cameraConfigurationRevision?: string;
	runtimeConfiguration?: SanitizedConfig;
	runtimeProfileDegradedCameras?: number;
	metadataPendingVolumeId?: string;
	health?: HealthFixture;
	healthSequence?: readonly HealthFixture[];
	healthAfterApply?: readonly HealthFixture[];
	healthError?: string;
	mediaAdmissionError?: (subscription: SubscribeMedia) => string | null | Promise<string | null>;
	motionDetection?: MotionDetection;
	ptzPresets?: readonly { id: number; name: string }[];
	runtimeUpdateResult?: SettingsConfigUpdateResponse;
	runtimeUpdateError?: string;
	runtimeUpdateGate?: Promise<void>;
	updateCheckResult?: DeepPartial<UpdateCheckResult>;
	applyUpdateResult?: DeepPartial<ApplyUpdateResult>;
	updateSettingsError?: string;
	applyUpdateError?: string;
	mqttIntegration?: MqttIntegration;
	mqttIntegrationSequence?: readonly MqttIntegration[];
	mqttUpdateResult?: MqttIntegration;
	mqttUpdateError?: string;
	mqttTestResult?: MqttTestResult;
	peekLayoutRegistry?: JsonObject;
	peekLayoutRevision?: bigint;
	peekLayoutGetGates?: readonly Promise<void>[];
	peekLayoutSaveError?: string;
	peekLayoutConflictOnSave?: boolean;
	peekLayoutSaveGate?: Promise<void>;
	storageWriteProbe?: { writable: boolean; detail: string };
	cameras?: readonly FixtureCamera[];
	healthGate?: Promise<void>;
	storedRanges?: readonly StoredRangeFixture[];
	storedBucketedRanges?: readonly StoredRangeFixture[];
	storedEvents?: readonly StoredEventFixture[];
	storedTimelineGates?: readonly Promise<void>[];
	beforeStoredTimelineQuery?: (sourceIds: readonly string[]) => Promise<void> | void;
	eventSearchGates?: readonly Promise<void>[];
	eventSearchPageError?: string;
	eventMediaGates?: readonly Promise<void>[];
	storedOpenGates?: readonly Promise<void>[];
	storedSeekError?: string;
	storedCommitPlaybackError?: string;
	capabilityIds?: readonly string[];
	retentionBookmarks?: readonly RetentionBookmarkFixture[];
	exportJobs?: readonly ExportJobFixture[];
	exportCreateResults?: readonly ExportJobFixture[];
	exportGetResults?: readonly ExportJobFixture[];
	exportRetryResult?: ExportJobFixture;
	exportFile?: Uint8Array;
	notificationRules?: readonly NotificationRuleRecord[];
	notificationInbox?: NotificationInbox;
	notificationHistory?: readonly NotificationHistoryGroup[];
	notificationConflictOnSave?: boolean;
	cloudNotificationSettings?: CloudNotificationSettings;
	cloudNotificationStatusSequence?: readonly CloudNotificationStatus[];
	cloudNotificationTestResults?: readonly CloudNotificationTestResult[];
	cloudNotificationConflictOnSave?: boolean;
	configurationSnapshots?: readonly ConfigurationSnapshot[];
	configurationPlanResult?: ConfigurationPlan;
	configurationApplyResult?: ConfigurationApplyResult;
	configurationTemplateResult?: ConfigurationTemplate;
	configurationTemplateResults?: readonly ConfigurationTemplate[];
	configurationImportPreview?: ConfigurationTemplateImportPreview;
	configurationExportDocument?: string;
	configurationApplyConflictRevision?: string;
	configurationApplyGate?: Promise<void>;
	onUsageReportingCommand?: (
		command: UsageReportingCommand
	) => UsageReportingResult | Promise<UsageReportingResult>;
	onMcpAccessCommand?: (command: McpAccessCommand) => McpAccessResult | Promise<McpAccessResult>;
	metricsSnapshot?: string | (() => string | Promise<string>);
	metricsSnapshotError?: string | (() => string | null | undefined);
	logSnapshot?: () => {
		entries: Array<{
			sequence: bigint;
			timestampMs: bigint;
			level: string;
			target: string;
			message: string;
			fields?: JsonObject;
		}>;
		oldestSequence?: bigint;
		newestSequence?: bigint;
		truncated?: boolean;
		generation?: string;
		activeStreams?: bigint;
	};
	logStreamEvents?: readonly {
		sequence: bigint;
		timestampMs: bigint;
		level: string;
		target: string;
		message: string;
		fields?: JsonObject;
	}[];
	recordingCoverage?: (
		query: GetRecordingCoverage
	) => RecordingCoverageResult | Promise<RecordingCoverageResult>;
	onReportingCommand?: (
		command: ReportingCommand
	) => ReportingResult | { error: string } | Promise<ReportingResult | { error: string }>;
	timelapsePlan?: (request: PlanTimelapse) => {
		samples: Array<{
			index: number;
			requestedMs: number;
			actualMs: number;
			recordingId?: string;
			codec?: string;
			width?: number;
			height?: number;
		}>;
		gaps?: Array<{
			startMs: number;
			endMs: number;
			reason:
				'missing' | 'retained' | 'privacy' | 'unsupported_codec' | 'corrupt' | 'open_recording';
		}>;
		requiresConfirmation?: boolean;
		encoderAvailable?: boolean;
		siteTimezone?: string;
		nextPageToken?: string;
	};
	timelapseManifestFile?: Uint8Array;
};

function encodedOk(requestId: bigint, result?: Ok['result']): number[] {
	const response = create(ControlEnvelopeSchema, {
		message: {
			case: 'response',
			value: create(ResponseSchema, {
				requestId,
				result: { case: 'ok', value: create(OkSchema, { result }) }
			})
		}
	});
	return Array.from(toBinary(ControlEnvelopeSchema, response));
}

function encodedError(
	requestId: bigint,
	message: string,
	code: ErrorCode = ErrorCode.INVALID_REQUEST
): number[] {
	const response = create(ControlEnvelopeSchema, {
		message: {
			case: 'response',
			value: create(ResponseSchema, {
				requestId,
				result: {
					case: 'error',
					value: create(ErrorSchema, { code, message })
				}
			})
		}
	});
	return Array.from(toBinary(ControlEnvelopeSchema, response));
}

function encodedConfigurationError(
	requestId: bigint,
	message: string,
	currentRevision: string
): number[] {
	const detail = create(ConfigurationErrorSchema, {
		code: ConfigurationErrorCode.CONFLICT,
		currentConfigurationRevision: currentRevision
	});
	const response = create(ControlEnvelopeSchema, {
		message: {
			case: 'response',
			value: create(ResponseSchema, {
				requestId,
				result: {
					case: 'error',
					value: create(ErrorSchema, {
						code: ErrorCode.REJECTED,
						message,
						details: [
							create(AnySchema, {
								typeUrl: 'type.googleapis.com/keeppeek.webrtc.v1.ConfigurationError',
								value: toBinary(ConfigurationErrorSchema, detail)
							})
						]
					})
				}
			})
		}
	});
	return Array.from(toBinary(ControlEnvelopeSchema, response));
}

function encodedConfigurationResult(
	requestId: bigint,
	result: ProtoConfigurationResult['result']
): number[] {
	return encodedOk(requestId, {
		case: 'configurationResult',
		value: create(ConfigurationResultSchema, { result })
	});
}

function encodedMqttState(requestId: bigint, integration: MqttIntegration): number[] {
	return encodedOk(requestId, {
		case: 'mqttIntegrationResult',
		value: create(MqttIntegrationResultSchema, {
			result: {
				case: 'settings',
				value: create(MqttSettingsSnapshotSchema, {
					revision: BigInt(integration.configuration_revision),
					configuration: create(MqttConfigurationViewSchema, {
						enabled: integration.configuration.enabled,
						brokerUrl: integration.configuration.broker_url,
						clientId: integration.configuration.client_id,
						instanceId: integration.configuration.instance_id,
						forwarderId: integration.configuration.forwarder_id,
						topicPrefix: integration.configuration.topic_prefix,
						...(integration.configuration.username === null
							? {}
							: { username: integration.configuration.username }),
						passwordConfigured: integration.configuration.password_configured,
						...(integration.configuration.tls_ca_path === null
							? {}
							: { tlsCaPath: integration.configuration.tls_ca_path }),
						qos: integration.configuration.qos,
						retainEvents: integration.configuration.retain_events,
						retainHealth: integration.configuration.retain_health,
						outboxMaxMb: BigInt(integration.configuration.outbox_max_mb),
						retryMinMs: BigInt(integration.configuration.retry_min_ms),
						retryMaxMs: BigInt(integration.configuration.retry_max_ms)
					}),
					status: create(MqttRuntimeStatusSchema, {
						state: integration.status.state,
						enabled: integration.status.enabled,
						detail: integration.status.detail,
						...(integration.status.connected_at_ms === null
							? {}
							: { connectedAtMs: BigInt(integration.status.connected_at_ms) }),
						...(integration.status.last_received_at_ms === null
							? {}
							: { lastReceivedAtMs: BigInt(integration.status.last_received_at_ms) }),
						...(integration.status.last_delivered_at_ms === null
							? {}
							: { lastDeliveredAtMs: BigInt(integration.status.last_delivered_at_ms) }),
						pendingItems: BigInt(integration.status.pending_items),
						pendingBytes: BigInt(integration.status.pending_bytes),
						...(integration.status.oldest_unacknowledged_timestamp_ms === null
							? {}
							: {
									oldestUnacknowledgedTimestampMs: BigInt(
										integration.status.oldest_unacknowledged_timestamp_ms
									)
								}),
						retryCount: BigInt(integration.status.retry_count),
						duplicateCount: BigInt(integration.status.duplicate_count),
						outboxLimitBytes: BigInt(integration.status.outbox_limit_bytes)
					})
				})
			}
		})
	});
}

function peekLayoutRegistryToProto(value: JsonObject): ProtoPeekLayoutRegistry {
	const layouts = Array.isArray(value.layouts) ? (value.layouts as JsonObject[]) : [];
	return create(PeekLayoutRegistrySchema, {
		schemaVersion: Number(value.schema_version ?? 1),
		activeLayoutId: String(value.active_layout_id ?? 'default'),
		layouts: layouts.map((layout) => {
			const audience = (layout.audience as JsonObject | undefined) ?? {
				everyone: layout.scope === 'shared',
				credential_ids: []
			};
			const display = layout.display as JsonObject | undefined;
			const tiles = Array.isArray(layout.tiles) ? (layout.tiles as JsonObject[]) : [];
			return create(PeekLayoutSchema, {
				id: String(layout.id ?? ''),
				name: String(layout.name ?? ''),
				scope:
					layout.scope === 'shared' ? ProtoPeekLayoutScope.SHARED : ProtoPeekLayoutScope.PRIVATE,
				ownerId: String(layout.owner_id ?? 'server'),
				audience: create(PeekLayoutAudienceSchema, {
					everyone: Boolean(audience.everyone),
					credentialIds: Array.isArray(audience.credential_ids)
						? audience.credential_ids.map(String)
						: []
				}),
				activityFocus: Boolean(layout.activity_focus),
				...(display
					? {
							display: create(PeekWallDisplaySchema, {
								version: Number(display.version ?? 1),
								tileShape:
									display.tile_shape === '4:3'
										? PeekWallTileShape.STANDARD
										: display.tile_shape === 'native'
											? PeekWallTileShape.NATIVE
											: PeekWallTileShape.WIDESCREEN,
								mediaFit:
									display.media_fit === 'cover' ? PeekWallMediaFit.COVER : PeekWallMediaFit.CONTAIN,
								streamingMode:
									display.streaming_mode === 'continuous'
										? PeekWallStreamingMode.CONTINUOUS
										: PeekWallStreamingMode.SMART,
								streamLimit: Number(display.stream_limit ?? 12),
								keepAwake: Boolean(display.keep_awake),
								gapPx: Number(display.gap_px ?? 10),
								cornerRadiusPx: Number(display.corner_radius_px ?? 10)
							})
						}
					: {}),
				tiles: tiles.map((tile) =>
					create(PeekLayoutTileSchema, {
						cameraId: String(tile.camera_id ?? ''),
						column: Number(tile.column ?? 1),
						row: Number(tile.row ?? 1),
						columnSpan: Number(tile.column_span ?? 1),
						rowSpan: Number(tile.row_span ?? 1),
						pinned: Boolean(tile.pinned)
					})
				)
			});
		})
	});
}

function peekLayoutRegistryFromProto(registry: ProtoPeekLayoutRegistry): JsonObject {
	return {
		schema_version: registry.schemaVersion,
		active_layout_id: registry.activeLayoutId,
		layouts: registry.layouts.map((layout) => ({
			id: layout.id,
			name: layout.name,
			scope: layout.scope === ProtoPeekLayoutScope.SHARED ? 'shared' : 'private',
			owner_id: layout.ownerId,
			audience: {
				everyone: layout.audience?.everyone ?? false,
				credential_ids: [...(layout.audience?.credentialIds ?? [])]
			},
			activity_focus: layout.activityFocus,
			...(layout.display
				? {
						display: {
							version: layout.display.version,
							tile_shape:
								layout.display.tileShape === PeekWallTileShape.STANDARD
									? '4:3'
									: layout.display.tileShape === PeekWallTileShape.NATIVE
										? 'native'
										: '16:9',
							media_fit: layout.display.mediaFit === PeekWallMediaFit.COVER ? 'cover' : 'contain',
							streaming_mode:
								layout.display.streamingMode === PeekWallStreamingMode.CONTINUOUS
									? 'continuous'
									: 'smart',
							stream_limit: layout.display.streamLimit,
							keep_awake: layout.display.keepAwake,
							gap_px: layout.display.gapPx,
							corner_radius_px: layout.display.cornerRadiusPx
						}
					}
				: {}),
			tiles: layout.tiles.map((tile) => ({
				camera_id: tile.cameraId,
				column: tile.column,
				row: tile.row,
				column_span: tile.columnSpan,
				row_span: tile.rowSpan,
				pinned: tile.pinned
			}))
		}))
	};
}

function encodedPeekLayoutState(
	requestId: bigint,
	value: JsonObject,
	revision: bigint,
	ownerId: string
): number[] {
	return encodedOk(requestId, {
		case: 'peekLayoutResult',
		value: create(PeekLayoutResultSchema, {
			revision,
			registry: peekLayoutRegistryToProto(value),
			ownerId
		})
	});
}

export function mockRuntimeProfileCameraId(source: string): string {
	const hex = createHash('sha256').update(source).digest('hex');
	return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-4${hex.slice(13, 16)}-8${hex.slice(17, 20)}-${hex.slice(20, 32)}`;
}

function runtimeProfileSchema(key: string): string {
	const part = /^observed\/(0|[1-9][0-9]*)$/.exec(key);
	if (part && Number(part[1]) < observedPartCount) return 'keeppeek.runtime-profiles.observed.v1';
	const schema = {
		registry: 'keeppeek.runtime-profiles.registry.v2',
		active: 'keeppeek.runtime-profiles.active.v1',
		status: 'keeppeek.runtime-profiles.status.v1',
		cameras: 'keeppeek.runtime-profiles.cameras.v1'
	}[key];
	if (!schema) throw new Error(`unsupported runtime profile key: ${key}`);
	return schema;
}

function activateMockRuntimeProfile(
	values: Record<string, JsonObject>,
	revisions: Record<string, bigint>,
	profileId: string
): void {
	const revision =
		(revisions.active! > revisions.registry! ? revisions.active! : revisions.registry!) + 1n;
	const profiles = values.registry!.profiles as Record<string, JsonObject>;
	const definitionRevision = profileId ? profiles[profileId]!.revision : null;
	const activeProfileId = profileId || null;
	values.active = {
		...values.active,
		profile_id: profileId,
		revision: revision.toString(),
		definition_revision: definitionRevision
	};
	revisions.active = revision;
	values.registry = { ...values.registry, active_profile_id: activeProfileId };
	revisions.registry = revision;
	values.status = {
		...values.status,
		revision: revision.toString(),
		active_profile_id: activeProfileId
	};
	revisions.status = revision;
	for (let index = 0; index < observedPartCount; index++) {
		const key = `observed/${index}`;
		values[key] = {
			...values[key],
			...values.status,
			definition_revision: definitionRevision,
			generation: revision.toString(16).padStart(64, '0')
		};
		revisions[key] = revision;
	}
}

function encodedRuntimeProfileEntry(
	requestId: bigint,
	key: string,
	value: JsonObject,
	revision: bigint
): number[] {
	const schema = runtimeProfileSchema(key);
	return encodedOk(requestId, {
		case: 'stateStoreResult',
		value: create(StateStoreResultSchema, {
			result: {
				case: 'entry',
				value: create(StateEntrySchema, {
					namespace: 'service/runtime-profiles/',
					key,
					schema,
					value,
					revision,
					ownerId: 'server'
				})
			}
		})
	});
}

function encodedRuntimeProfileWatch(
	requestId: bigint,
	watchId: string,
	keyPrefix: string,
	value: JsonObject | undefined,
	revision: bigint
): number[] {
	return encodedOk(requestId, {
		case: 'stateStoreResult',
		value: create(StateStoreResultSchema, {
			result: {
				case: 'watch',
				value: create(StateWatchSnapshotSchema, {
					watchId,
					namespace: 'service/runtime-profiles/',
					keyPrefix,
					snapshotRevision: revision,
					entries: value
						? [
								create(StateEntrySchema, {
									namespace: 'service/runtime-profiles/',
									key: keyPrefix,
									schema: runtimeProfileSchema(keyPrefix),
									value,
									revision,
									ownerId: 'server'
								})
							]
						: []
				})
			}
		})
	});
}

function encodedPeekLayoutConflict(requestId: bigint, currentRevision: bigint): number[] {
	const detail = create(StateStoreErrorSchema, {
		namespace: 'keeppeek.peek-layouts',
		key: 'registry',
		code: StateStoreErrorCode.CONFLICT,
		currentRevision
	});
	const response = create(ControlEnvelopeSchema, {
		message: {
			case: 'response',
			value: create(ResponseSchema, {
				requestId,
				result: {
					case: 'error',
					value: create(ErrorSchema, {
						code: ErrorCode.REJECTED,
						message: 'Peek layout registry revision conflict',
						details: [
							create(AnySchema, {
								typeUrl: 'type.googleapis.com/keeppeek.webrtc.v1.StateStoreError',
								value: toBinary(StateStoreErrorSchema, detail)
							})
						]
					})
				}
			})
		}
	});
	return Array.from(toBinary(ControlEnvelopeSchema, response));
}

function encodedMqttTest(
	requestId: bigint,
	_integration: MqttIntegration | undefined,
	result: MqttTestResult
): number[] {
	return encodedOk(requestId, {
		case: 'mqttIntegrationResult',
		value: create(MqttIntegrationResultSchema, {
			result: {
				case: 'testResult',
				value: create(MqttTestResultSchema, {
					ok: result.ok,
					...(result.kind === null ? {} : { kind: result.kind }),
					detail: result.detail
				})
			}
		})
	});
}

function encodedNotificationConflict(
	requestId: bigint,
	activeRevision: bigint,
	draftRevision: bigint
): number[] {
	const response = create(ControlEnvelopeSchema, {
		message: {
			case: 'response',
			value: create(ResponseSchema, {
				requestId,
				result: {
					case: 'error',
					value: create(ErrorSchema, {
						code: ErrorCode.REJECTED,
						message: 'notification rule revision conflict',
						details: [
							create(AnySchema, {
								typeUrl: 'type.googleapis.com/keeppeek.webrtc.v1.NotificationRuleConflictError',
								value: toBinary(
									NotificationRuleConflictErrorSchema,
									create(NotificationRuleConflictErrorSchema, {
										activeRevision,
										draftRevision
									})
								)
							})
						]
					})
				}
			})
		}
	});
	return Array.from(toBinary(ControlEnvelopeSchema, response));
}

function protoNotificationRule(record: NotificationRuleRecord) {
	return create(NotificationRuleRecordSchema, {
		ruleId: record.id,
		ownerId: record.ownerId,
		activeDefinitionJson: record.active ? JSON.stringify(record.active) : undefined,
		activeRevision: record.activeRevision,
		draftDefinitionJson: JSON.stringify(record.draft),
		draftRevision: record.draftRevision,
		createdAtMs: BigInt(record.createdAtMs),
		updatedAtMs: BigInt(record.updatedAtMs),
		lastMatchAtMs: record.lastMatchAtMs === null ? undefined : BigInt(record.lastMatchAtMs),
		lastDeliveryAtMs: record.lastDeliveryAtMs === null ? undefined : BigInt(record.lastDeliveryAtMs)
	});
}

function protoNotificationItem(item: NotificationItem) {
	return create(NotificationItemSchema, {
		logicalId: item.logicalId,
		ruleId: item.ruleId,
		sourceId: item.sourceId,
		lifecycle: item.lifecycle,
		stage: item.stage,
		revision: item.revision,
		title: item.title,
		body: item.body,
		deepLink: item.deepLink,
		attachmentAvailable: item.attachmentAvailable,
		severity: item.severity,
		createdAtMs: BigInt(item.createdAtMs),
		updatedAtMs: BigInt(item.updatedAtMs),
		seenAtMs: item.seenAtMs === null ? undefined : BigInt(item.seenAtMs),
		acknowledgedAtMs: item.acknowledgedAtMs === null ? undefined : BigInt(item.acknowledgedAtMs)
	});
}

function protoNotificationHistory(group: NotificationHistoryGroup) {
	return create(NotificationHistoryGroupSchema, {
		notification: protoNotificationItem(group.notification),
		events: group.events.map((event) =>
			create(NotificationHistoryEventSchema, {
				sequence: event.sequence,
				revision: event.revision,
				stage: event.stage,
				outcome: event.outcome,
				reason: event.reason ?? undefined,
				occurredAtMs: BigInt(event.occurredAtMs),
				nextEligibleAtMs:
					event.nextEligibleAtMs === null ? undefined : BigInt(event.nextEligibleAtMs)
			})
		),
		attempts: group.attempts.map((attempt) =>
			create(NotificationDeliveryAttemptSchema, {
				sequence: attempt.sequence,
				channel: attempt.channel,
				stage: attempt.stage,
				attempt: attempt.attempt,
				outcome: attempt.outcome,
				targetHash: attempt.targetHash,
				providerStatus: attempt.providerStatus ?? undefined,
				providerRequestId: attempt.providerRequestId ?? undefined,
				providerAcknowledgedAtMs:
					attempt.providerAcknowledgedAtMs === null
						? undefined
						: BigInt(attempt.providerAcknowledgedAtMs),
				providerExpiredAtMs:
					attempt.providerExpiredAtMs === null ? undefined : BigInt(attempt.providerExpiredAtMs),
				providerAcknowledgedByHash: attempt.providerAcknowledgedByHash ?? undefined,
				providerAcknowledgementState: attempt.providerAcknowledgementState ?? undefined,
				reason: attempt.reason ?? undefined,
				attemptedAtMs: BigInt(attempt.attemptedAtMs),
				retryAtMs: attempt.retryAtMs === null ? undefined : BigInt(attempt.retryAtMs)
			})
		)
	});
}

function encodedData(message: ReturnType<typeof create<typeof MessageSchema>>): number[] {
	return Array.from(toBinary(MessageSchema, message));
}

function fixtureSubscriptionResult(
	subscribe: SubscribeMedia,
	options: Pick<MockControlPeerOptions, 'cameras' | 'capabilityIds'>,
	subscriptions: ControlRequests['mediaSubscriptions']
): SubscriptionResult {
	const profiles =
		options.cameras?.find((camera) => `camera:${camera.id}` === subscribe.sourceSessionId)
			?.profiles ?? [];
	const hasSub = profiles.some((profile) => profile.stream === 'sub');
	const selectedVariantId =
		subscribe.variantId ||
		(subscribe.videoQuality === VideoQuality.HIGH ? 'main' : hasSub ? 'sub' : 'main');
	subscriptions.push({
		subscriptionId: subscribe.subscriptionId,
		variantId: subscribe.variantId,
		videoQuality: subscribe.videoQuality,
		...(subscribe.liveAudioPreviewOffsetMs === undefined
			? {}
			: { previewOffsetMs: subscribe.liveAudioPreviewOffsetMs })
	});
	return create(SubscriptionResultSchema, {
		subscriptionId: subscribe.subscriptionId,
		delivery: {
			case: 'rtp',
			value: create(RtpDeliverySchema, { mid: subscribe.kind === MediaKind.AUDIO ? '1' : '0' })
		},
		liveAudio: options.capabilityIds?.includes('keeppeek.live-audio-timing.v1')
			? {
					preview: subscribe.liveAudioPreviewOffsetMs !== undefined,
					appliedOffsetMs: subscribe.liveAudioPreviewOffsetMs ?? 0
				}
			: undefined,
		liveQuality:
			subscribe.liveAudioPreviewOffsetMs !== undefined
				? { activeVariantId: selectedVariantId }
				: undefined,
		selectedVariantId
	});
}

export async function mockControlPeer(
	page: Page,
	options: MockControlPeerOptions = {}
): Promise<ControlRequests> {
	let metadataPending = options.metadataPendingVolumeId;
	let metadataRevision = 1;
	const reportedManufacturer = options.reportedManufacturer ?? 'ONVIF';
	let currentCameras = options.cameras ?? [];
	const requests: ControlRequests = {
		doorbellSounds: [],
		talkbackCommands: 0,
		motion: [],
		ptz: [],
		manufacturer: [],
		loggingFilters: [],
		restarts: 0,
		updateChecks: [],
		updateSettings: [],
		applyUpdates: [],
		healthAfterApplyPolls: 0,
		accessKeyReveals: 0,
		accessKeyRotations: 0,
		accessCredentialCreates: 0,
		accessCredentialRotations: 0,
		accessCredentialRevocations: 0,
		accessSessionRevocations: 0,
		createAuthorizations: [],
		discoveryNetworks: [],
		discoveryCancelIds: [],
		discoveryPolls: 0,
		catalogSearches: [],
		streamProbes: [],
		loginProbes: [],
		cameraUpdates: [],
		removedCameraIps: [],
		removedCameras: [],
		runtimeUpdates: [],
		storageProbePaths: [],
		storedOpens: [],
		storedCloses: [],
		storedSeeks: [],
		storedRefills: [],
		storedTimelineQueries: [],
		eventSearchQueries: [],
		cancelledEventSearchQueries: [],
		eventMediaFetches: [],
		cancelledEventMedia: [],
		maxConcurrentEventMedia: 0,
		exportJobs: [],
		notificationActions: [],
		cloudNotificationActions: [],
		mqttUpdates: [],
		mqttTests: [],
		mediaSubscriptions: [],
		mediaUnsubscriptions: [],
		peekLayoutReads: 0,
		peekLayoutUpdates: [],
		runtimeProfileWatchKeys: [],
		runtimeProfileWrites: [],
		configurationActions: [],
		configurationPlans: [],
		publishCapabilities: async (capabilityIds, cameras = currentCameras) => {
			currentCameras = cameras;
			const payload = encodedCapabilities(
				cameras,
				options.storedRanges ?? [],
				capabilityIds,
				accessRole,
				options.accessLocal !== false
			);
			await page.evaluate((message) => {
				(
					window as unknown as { pushKeepPeekCapabilities(message: number[]): void }
				).pushKeepPeekCapabilities(message);
			}, payload);
		}
	};
	let activeFilter = 'info,keeppeek=debug';
	let cameraConfigurationRevision =
		options.cameraConfigurationRevision ?? 'camera-configuration-revision-1';
	const cameraSettingsSequence = (options.cameraSettingsSequence ?? []).map((settings) => [
		...settings
	]);
	let cloudNotificationSettings: CloudNotificationSettings = options.cloudNotificationSettings
		? { ...options.cloudNotificationSettings }
		: { revision: 0n, enabled: false, imagePreviewsEnabled: false };
	const cloudNotificationStatuses = (options.cloudNotificationStatusSequence ?? []).map(
		(entry) => ({
			...entry
		})
	);
	let cloudNotificationLastStatus: CloudNotificationStatus = cloudNotificationStatuses[0] ?? {
		state: 'disabled',
		paired: false,
		pending: false,
		acceptedLastHour: 0,
		acceptedLastDay: 0,
		suppressedLastHour: 0,
		suppressedLastDay: 0,
		nextEligibleAtMs: null,
		lastAcceptedAtMs: null,
		lastFailure: 'none'
	};
	const cloudNotificationTests = (options.cloudNotificationTestResults ?? []).map((entry) => ({
		...entry
	}));
	let cloudConflictPending = Boolean(options.cloudNotificationConflictOnSave);
	let currentCameraSettings = [...(options.cameraSettings ?? [])];
	let pendingCameraRemoveConflictRevision = options.cameraRemoveConflictRevision;
	const pendingCameraRemoveErrors = [
		...(options.cameraRemoveErrors ??
			(options.cameraRemoveError ? [options.cameraRemoveError] : []))
	];
	let activeDiscoveryId = '';
	let discoveryComplete = false;
	let discoveryCancelled = false;
	const pendingDataMessages: number[][] = [];
	const pendingControlNotifications: number[][] = [];
	const storedCursors = new Map<string, StoredMediaState>();
	const storedTimelineGates = [...(options.storedTimelineGates ?? [])];
	const eventSearchGates = [...(options.eventSearchGates ?? [])];
	const eventMediaGates = [...(options.eventMediaGates ?? [])];
	let activeEventMedia = 0;
	const storedOpenGates = [...(options.storedOpenGates ?? [])];
	const healthSequence = [...(options.healthSequence ?? [])];
	let healthSequenceIndex = 0;
	const healthAfterApply = [...(options.healthAfterApply ?? [])];
	let applyTriggered = false;
	let healthAfterApplyIndex = 0;
	let supervisorOverride: DeepPartial<SupervisorUpdateStatus> | null = options.health?.system
		?.supervisor
		? { ...options.health.system.supervisor }
		: null;
	const exportFile = options.exportFile ?? Uint8Array.from([0, 0, 0, 8, 102, 116, 121, 112]);
	const exportFileHash = createHash('sha256').update(exportFile).digest('hex');
	const exportJobs = new Map<string, ExportJob>();
	for (const fixture of options.exportJobs ?? []) {
		const exportJob = fixtureExportJob(fixture, exportFileHash);
		exportJobs.set(exportJob.jobId, exportJob);
	}
	const retentionBookmarks = new Map<string, ProtoRetentionBookmark>();
	for (const fixture of options.retentionBookmarks ?? []) {
		retentionBookmarks.set(
			fixture.id,
			create(RetentionBookmarkSchema, {
				id: fixture.id,
				sourceId: fixture.sourceId,
				streamId: fixture.streamId,
				startMs: BigInt(fixture.startMs),
				endMs: BigInt(fixture.endMs),
				eventId: fixture.eventId,
				label: fixture.label ?? '',
				note: fixture.note ?? '',
				createdBy: fixture.createdBy ?? 'e2e-operator',
				createdAtMs: BigInt(fixture.createdAtMs ?? fixture.startMs),
				protectedFiles: BigInt(fixture.protectedFiles ?? 1)
			})
		);
	}
	let nextRetentionBookmarkSequence = retentionBookmarks.size + 1;
	const exportCreateResults = [...(options.exportCreateResults ?? [])];
	const exportGetResults = [...(options.exportGetResults ?? [])];
	let notificationRules: NotificationRuleRecord[] = structuredClone([
		...(options.notificationRules ?? [])
	]);
	let notificationInbox: NotificationInbox = structuredClone(
		options.notificationInbox ?? { items: [], unreadCount: 0n }
	);
	let mqttIntegration = options.mqttIntegration
		? structuredClone(options.mqttIntegration)
		: undefined;
	let peekLayoutRegistry = options.peekLayoutRegistry
		? structuredClone(options.peekLayoutRegistry)
		: undefined;
	let peekLayoutRevision = options.peekLayoutRevision ?? 1n;
	const runtimeProfileValues: Record<string, JsonObject> = {
		registry: { revision: '1', active_profile_id: null, profiles: {} },
		active: {
			revision: '1',
			profile_id: '',
			definition_revision: null,
			observed_parts: observedPartCount,
			degraded_cameras: options.runtimeProfileDegradedCameras ?? 0
		},
		status: { revision: '1', active_profile_id: null, cameras: {} },
		cameras: { cameras: {} }
	};
	const runtimeProfileRevisions: Record<string, bigint> = {
		registry: 1n,
		active: 1n,
		status: 1n,
		cameras: 1n
	};
	for (let index = 0; index < observedPartCount; index++) {
		const key = `observed/${index}`;
		runtimeProfileValues[key] = {
			...runtimeProfileValues.status,
			generation: 'a'.repeat(64),
			part_index: index,
			definition_revision: null,
			part_count: observedPartCount
		};
		runtimeProfileRevisions[key] = 1n;
	}
	const configurationSnapshots = [...(options.configurationSnapshots ?? [])];
	const configurationTemplateResults = [...(options.configurationTemplateResults ?? [])];
	let currentConfigurationSnapshot: ConfigurationSnapshot | undefined;
	const peekLayoutGetGates = [...(options.peekLayoutGetGates ?? [])];
	const mqttIntegrationSequence = (options.mqttIntegrationSequence ?? []).map((integration) =>
		structuredClone(integration)
	);
	const notificationHistory = structuredClone(options.notificationHistory ?? []);
	const accessRole =
		options.accessRole === 'user' ? ProtoAccessRole.USER : ProtoAccessRole.ADMINISTRATOR;
	let accessCredentials = [
		create(AccessCredentialSchema, {
			credentialId: '550e8400-e29b-41d4-a716-446655440001',
			name: 'Initial Administrator',
			description: 'First-run remote Administrator credential',
			role: ProtoAccessRole.ADMINISTRATOR,
			createdAtMs: 1_777_000_000_000n,
			revision: 1n,
			initialAccessKeyPending: options.initialAccessKeyPending ?? true
		})
	];
	let accessSessions = [
		create(AccessSessionSchema, {
			sessionId: 'playwright-control',
			principalId:
				options.accessLocal === false
					? '550e8400-e29b-41d4-a716-446655440001'
					: 'local-administrator',
			displayName: options.accessLocal === false ? 'Remote browser' : 'Local Administrator',
			role: accessRole,
			local: options.accessLocal !== false,
			clientClassification: options.accessLocal === false ? 'direct_remote' : 'direct_local',
			createdAtMs: 1_777_000_000_000n,
			lastActivityAtMs: 1_777_000_010_000n,
			absoluteExpiresAtMs: 1_777_086_400_000n
		})
	];
	const accessAudit = [
		create(AccessAuditEventSchema, {
			eventId: '550e8400-e29b-41d4-a716-446655440099',
			timestampMs: 1_777_000_010_000n,
			principalId: 'local-administrator',
			role: ProtoAccessRole.ADMINISTRATOR,
			action: 'session_create',
			targetId: 'playwright-control',
			result: 'success',
			clientClassification: 'direct_local'
		})
	];
	await page.exposeFunction('takeKeepPeekData', () => pendingDataMessages.splice(0));
	await page.exposeFunction('takeKeepPeekNotifications', () =>
		pendingControlNotifications.splice(0)
	);
	await page.exposeFunction('getKeepPeekCapabilities', () =>
		encodedCapabilities(
			currentCameras,
			options.storedRanges ?? [],
			options.capabilityIds ?? [],
			accessRole,
			options.accessLocal !== false
		)
	);
	await page.exposeFunction('handleKeepPeekControl', async (payload: number[]) => {
		const envelope = fromBinary(ControlEnvelopeSchema, Uint8Array.from(payload));
		if (envelope.message.case !== 'request') throw new Error('expected control request');
		const request = envelope.message.value;
		const authenticationResult = mockAuthenticationCommand(request);
		if (authenticationResult) return authenticationResult;
		if (request.command.case === 'configurationCommand') {
			const action = request.command.value.action;
			if (!action.case) return encodedError(request.requestId, 'configuration action is required');
			requests.configurationActions.push(action.case);
			if (action.case === 'get') {
				currentConfigurationSnapshot =
					configurationSnapshots.shift() ?? currentConfigurationSnapshot;
				if (!currentConfigurationSnapshot) {
					return encodedError(request.requestId, 'configuration snapshot is not configured');
				}
				return encodedConfigurationResult(request.requestId, {
					case: 'snapshot',
					value: protoConfigurationSnapshot(currentConfigurationSnapshot)
				});
			}
			if (action.case === 'plan') {
				requests.configurationPlans.push({
					target: action.value.targets?.selection.case ?? 'missing',
					change: action.value.change?.change.case ?? 'missing'
				});
				if (!options.configurationPlanResult) {
					return encodedError(request.requestId, 'configuration plan result is not configured');
				}
				return encodedConfigurationResult(request.requestId, {
					case: 'plan',
					value: protoConfigurationPlan(options.configurationPlanResult)
				});
			}
			if (action.case === 'apply') {
				await options.configurationApplyGate;
				if (options.configurationApplyConflictRevision) {
					return encodedConfigurationError(
						request.requestId,
						'configuration changed after this editor was opened',
						options.configurationApplyConflictRevision
					);
				}
				if (!options.configurationApplyResult) {
					return encodedError(request.requestId, 'configuration apply result is not configured');
				}
				currentConfigurationSnapshot = options.configurationApplyResult.snapshot;
				return encodedConfigurationResult(request.requestId, {
					case: 'applied',
					value: protoConfigurationApplyResult(options.configurationApplyResult)
				});
			}
			if (action.case === 'saveTemplate' || action.case === 'duplicateTemplate') {
				const templateResult =
					configurationTemplateResults.shift() ?? options.configurationTemplateResult;
				if (!templateResult) {
					return encodedError(request.requestId, 'configuration template result is not configured');
				}
				return encodedConfigurationResult(request.requestId, {
					case: 'template',
					value: protoConfigurationTemplate(templateResult)
				});
			}
			if (action.case === 'deleteTemplate' || action.case === 'applyImport') {
				currentConfigurationSnapshot =
					configurationSnapshots.shift() ?? currentConfigurationSnapshot;
				if (!currentConfigurationSnapshot) {
					return encodedError(request.requestId, 'configuration snapshot is not configured');
				}
				return encodedConfigurationResult(request.requestId, {
					case: 'snapshot',
					value: protoConfigurationSnapshot(currentConfigurationSnapshot)
				});
			}
			if (action.case === 'exportTemplates') {
				return encodedConfigurationResult(request.requestId, {
					case: 'exportedTemplates',
					value: create(ConfigurationTemplateDocumentResultSchema, {
						documentJson:
							options.configurationExportDocument ?? '{"document_version":1,"templates":[]}'
					})
				});
			}
			if (action.case === 'previewImport') {
				if (!options.configurationImportPreview) {
					return encodedError(request.requestId, 'configuration import preview is not configured');
				}
				return encodedConfigurationResult(request.requestId, {
					case: 'importPreview',
					value: protoConfigurationImportPreview(options.configurationImportPreview)
				});
			}
		}
		if (request.command.case === 'usageReportingCommand') {
			if (!options.onUsageReportingCommand) {
				return encodedError(request.requestId, 'usage reporting handler is not configured');
			}
			try {
				const value = await options.onUsageReportingCommand(request.command.value);
				return encodedOk(request.requestId, {
					case: 'usageReportingResult',
					value
				});
			} catch (cause) {
				return encodedError(
					request.requestId,
					cause instanceof Error ? cause.message : 'usage reporting command failed'
				);
			}
		}
		if (request.command.case === 'mcpAccessCommand') {
			if (!options.onMcpAccessCommand) {
				return encodedError(request.requestId, 'MCP access handler is not configured');
			}
			try {
				const value = await options.onMcpAccessCommand(request.command.value);
				return encodedOk(request.requestId, {
					case: 'mcpAccessResult',
					value
				});
			} catch (cause) {
				return encodedError(
					request.requestId,
					cause instanceof Error ? cause.message : 'MCP access command failed'
				);
			}
		}
		if (request.command.case === 'subscribeMedia') {
			const subscription = request.command.value;
			const result = fixtureSubscriptionResult(
				subscription,
				{ cameras: currentCameras, capabilityIds: options.capabilityIds },
				requests.mediaSubscriptions
			);
			const error = await options.mediaAdmissionError?.(subscription);
			return error
				? encodedError(request.requestId, error)
				: encodedOk(request.requestId, { case: 'subscriptionResult', value: result });
		}
		if (request.command.case === 'subscribeEvents') {
			return encodedOk(request.requestId, {
				case: 'subscriptionResult',
				value: create(SubscriptionResultSchema, {
					subscriptionId: request.command.value.subscriptionId,
					delivery: {
						case: 'events',
						value: create(EventSubscriptionDeliverySchema, { attachmentRoutes: [] })
					}
				})
			});
		}
		if (request.command.case === 'unsubscribe') {
			requests.mediaUnsubscriptions.push([...request.command.value.subscriptionIds]);
			return encodedOk(request.requestId, undefined);
		}
		if (request.command.case === 'stateStoreCommand') {
			const action = request.command.value.action;
			if (
				action.case === 'get' &&
				action.value.namespace === 'service/runtime-profiles/' &&
				runtimeProfileValues[action.value.key]
			) {
				if (action.value.key === 'cameras') {
					runtimeProfileValues.cameras = {
						cameras: Object.fromEntries(
							currentCameraSettings.flatMap((camera) => {
								const source = isIP(camera.id) ? camera.id : camera.ip;
								return isIP(source) ? [[mockRuntimeProfileCameraId(source), source]] : [];
							})
						)
					};
				}
				return encodedRuntimeProfileEntry(
					request.requestId,
					action.value.key,
					runtimeProfileValues[action.value.key],
					runtimeProfileRevisions[action.value.key]!
				);
			}
			if (
				action.case === 'put' &&
				action.value.namespace === 'service/runtime-profiles/' &&
				runtimeProfileValues[action.value.key] &&
				action.value.key !== 'cameras' &&
				action.value.value
			) {
				requests.runtimeProfileWrites.push({
					key: action.value.key,
					expectedRevision: action.value.expectedRevision,
					value: structuredClone(action.value.value)
				});
				if (action.value.key === 'active') {
					activateMockRuntimeProfile(
						runtimeProfileValues,
						runtimeProfileRevisions,
						String(action.value.value.profile_id)
					);
				} else {
					runtimeProfileValues[action.value.key] = structuredClone(action.value.value);
					runtimeProfileRevisions[action.value.key] =
						runtimeProfileRevisions[action.value.key]! + 1n;
				}
				return encodedRuntimeProfileEntry(
					request.requestId,
					action.value.key,
					runtimeProfileValues[action.value.key],
					runtimeProfileRevisions[action.value.key]!
				);
			}
			if (action.case === 'watch' && action.value.namespace === 'service/runtime-profiles/') {
				requests.runtimeProfileWatchKeys.push(action.value.keyPrefix);
				return encodedRuntimeProfileWatch(
					request.requestId,
					action.value.watchId,
					action.value.keyPrefix,
					runtimeProfileValues[action.value.keyPrefix],
					runtimeProfileRevisions[action.value.keyPrefix] ?? 0n
				);
			}
			return encodedError(request.requestId, 'unsupported state store request');
		}
		if (request.command.case === 'peekLayoutCommand') {
			const action = request.command.value.action;
			if (action.case === 'get') {
				requests.peekLayoutReads += 1;
				await peekLayoutGetGates.shift();
				if (!peekLayoutRegistry) {
					return encodedError(request.requestId, 'Peek layout state is not configured');
				}
				return encodedPeekLayoutState(
					request.requestId,
					peekLayoutRegistry,
					peekLayoutRevision,
					accessSessions[0]!.principalId
				);
			}
			if (action.case === 'save') {
				await options.peekLayoutSaveGate;
				if (options.peekLayoutSaveError) {
					return encodedError(request.requestId, options.peekLayoutSaveError);
				}
				if (options.peekLayoutConflictOnSave) {
					return encodedPeekLayoutConflict(request.requestId, peekLayoutRevision + 1n);
				}
				if (action.value.expectedRevision !== peekLayoutRevision) {
					return encodedPeekLayoutConflict(request.requestId, peekLayoutRevision);
				}
				if (!action.value.registry) {
					return encodedError(request.requestId, 'Peek layout registry value is required');
				}
				peekLayoutRegistry = peekLayoutRegistryFromProto(action.value.registry);
				requests.peekLayoutUpdates.push(structuredClone(peekLayoutRegistry));
				peekLayoutRevision += 1n;
				return encodedPeekLayoutState(
					request.requestId,
					peekLayoutRegistry,
					peekLayoutRevision,
					accessSessions[0]!.principalId
				);
			}
			return encodedError(request.requestId, 'unsupported peek layout request');
		}
		if (request.command.case === 'retentionBookmarkCommand') {
			const action = request.command.value.action;
			if (action.case === 'create') {
				const value = action.value;
				if (!value.sourceId || value.startMs > value.endMs) {
					return encodedError(request.requestId, 'Retention pin request is invalid.');
				}
				const id = `pin-${nextRetentionBookmarkSequence++}`;
				const bookmark = create(RetentionBookmarkSchema, {
					id,
					sourceId: value.sourceId,
					streamId: value.streamId,
					startMs: value.startMs,
					endMs: value.endMs,
					eventId: value.eventId,
					label: value.label,
					note: value.note,
					createdBy: accessSessions[0]!.principalId,
					createdAtMs: BigInt(Date.now()),
					protectedFiles: 1n
				});
				retentionBookmarks.set(id, bookmark);
				return encodedOk(request.requestId, {
					case: 'retentionBookmarkResult',
					value: create(RetentionBookmarkResultSchema, {
						result: { case: 'bookmark', value: bookmark }
					})
				});
			}
			if (action.case === 'list') {
				const query = action.value;
				const sourceFilter = new Set(query.sourceIds);
				const startFilter = query.startMs;
				const endFilter = query.endMs;
				const matched = [...retentionBookmarks.values()]
					.filter((item) => {
						if (sourceFilter.size > 0 && !sourceFilter.has(item.sourceId)) return false;
						if (endFilter !== undefined && item.startMs > endFilter) return false;
						if (startFilter !== undefined && item.endMs < startFilter) return false;
						return true;
					})
					.sort((left, right) => Number(right.createdAtMs - left.createdAtMs));
				const pageSize = Math.max(1, Math.min(64, query.pageSize || 16));
				const page = matched.slice(0, pageSize);
				return encodedOk(request.requestId, {
					case: 'retentionBookmarkResult',
					value: create(RetentionBookmarkResultSchema, {
						result: {
							case: 'list',
							value: create(RetentionBookmarkListSchema, {
								bookmarks: page,
								total: BigInt(matched.length),
								nextPageToken: '',
								catalogProtectedFiles: BigInt(retentionBookmarks.size)
							})
						}
					})
				});
			}
			if (action.case === 'delete') {
				const deleted = retentionBookmarks.delete(action.value.bookmarkId);
				return encodedOk(request.requestId, {
					case: 'retentionBookmarkResult',
					value: create(RetentionBookmarkResultSchema, {
						result: {
							case: 'deleteResult',
							value: create(RetentionBookmarkDeleteResultSchema, {
								bookmarkId: action.value.bookmarkId,
								deleted,
								catalogProtectedFiles: BigInt(retentionBookmarks.size)
							})
						}
					})
				});
			}
			return encodedError(request.requestId, 'unsupported retention bookmark request');
		}
		if (request.command.case === 'mqttIntegrationCommand') {
			const action = request.command.value.action;
			if (action.case === 'get') {
				mqttIntegration = mqttIntegrationSequence.shift() ?? mqttIntegration;
				if (!mqttIntegration)
					return encodedError(request.requestId, 'MQTT state is not configured');
				return encodedMqttState(request.requestId, mqttIntegration);
			}
			if (action.case === 'update' || action.case === 'test') {
				const input = action.value.settings;
				if (!input) return encodedError(request.requestId, 'MQTT settings payload is required');
				const update: MqttSettingsUpdate = {
					enabled: input.enabled,
					broker_url: input.brokerUrl,
					client_id: input.clientId,
					instance_id: input.instanceId,
					forwarder_id: input.forwarderId,
					topic_prefix: input.topicPrefix,
					username: input.username ?? null,
					...(input.password === undefined ? {} : { password: input.password }),
					clear_password: input.clearPassword,
					tls_ca_path: input.tlsCaPath ?? null,
					qos: input.qos,
					retain_events: input.retainEvents,
					retain_health: input.retainHealth,
					outbox_max_mb: Number(input.outboxMaxMb),
					retry_min_ms: Number(input.retryMinMs),
					retry_max_ms: Number(input.retryMaxMs),
					...(action.case === 'update' && action.value.expectedRevision !== undefined
						? { expected_configuration_revision: action.value.expectedRevision.toString() }
						: {})
				};
				if (action.case === 'update') {
					requests.mqttUpdates.push(update);
					if (options.mqttUpdateError)
						return encodedError(request.requestId, options.mqttUpdateError);
					if (
						mqttIntegration &&
						update.expected_configuration_revision !== undefined &&
						update.expected_configuration_revision !== mqttIntegration.configuration_revision
					) {
						return encodedError(
							request.requestId,
							'MQTT configuration changed after this editor was opened; reload before applying the draft'
						);
					}
					mqttIntegration = options.mqttUpdateResult ?? mqttIntegration;
					if (!mqttIntegration)
						return encodedError(request.requestId, 'MQTT update is not configured');
					return encodedMqttState(request.requestId, mqttIntegration);
				}
				requests.mqttTests.push(update);
				const result = options.mqttTestResult ?? {
					ok: true,
					kind: null,
					detail: 'Connected and published a test status to the MQTT 5 broker.'
				};
				return encodedMqttTest(request.requestId, mqttIntegration, result);
			}
			return encodedError(request.requestId, 'unsupported MQTT request');
		}
		if (request.command.case === 'notificationRuleCommand') {
			const action = request.command.value.action;
			if (!action.case) return encodedError(request.requestId, 'notification action is required');
			requests.notificationActions.push(action.case);
			if (action.case === 'listRules') {
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: {
							case: 'rules',
							value: create(NotificationRuleListSchema, {
								rules: notificationRules.map(protoNotificationRule)
							})
						}
					})
				});
			}
			if (action.case === 'saveDraft') {
				const definition = JSON.parse(action.value.definitionJson) as NotificationRuleDefinition;
				const index = notificationRules.findIndex((record) => record.id === definition.id);
				const existing = notificationRules[index];
				const activeRevision = existing?.activeRevision ?? 0n;
				const draftRevision = existing?.draftRevision ?? 0n;
				if (
					options.notificationConflictOnSave ||
					action.value.expectedDraftRevision !== draftRevision
				) {
					return encodedNotificationConflict(request.requestId, activeRevision, draftRevision);
				}
				const nextDraftRevision = draftRevision + 1n;
				definition.owner_id = 'administrator';
				definition.revision = Number(nextDraftRevision);
				const now = Date.now();
				const record: NotificationRuleRecord = {
					id: definition.id,
					ownerId: 'administrator',
					active: existing?.active ?? null,
					activeRevision,
					draft: definition,
					draftRevision: nextDraftRevision,
					createdAtMs: existing?.createdAtMs ?? now,
					updatedAtMs: now,
					lastMatchAtMs: existing?.lastMatchAtMs ?? null,
					lastDeliveryAtMs: existing?.lastDeliveryAtMs ?? null
				};
				if (index === -1) notificationRules.push(record);
				else notificationRules[index] = record;
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: { case: 'rule', value: protoNotificationRule(record) }
					})
				});
			}
			if (action.case === 'activate') {
				const index = notificationRules.findIndex((record) => record.id === action.value.ruleId);
				const existing = notificationRules[index];
				if (!existing) return encodedError(request.requestId, 'notification rule was not found');
				if (
					action.value.expectedActiveRevision !== existing.activeRevision ||
					action.value.expectedDraftRevision !== existing.draftRevision
				) {
					return encodedNotificationConflict(
						request.requestId,
						existing.activeRevision,
						existing.draftRevision
					);
				}
				const activeRevision = existing.activeRevision + 1n;
				const record: NotificationRuleRecord = {
					...existing,
					active: { ...structuredClone(existing.draft), revision: Number(activeRevision) },
					activeRevision,
					updatedAtMs: Date.now()
				};
				notificationRules[index] = record;
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: { case: 'rule', value: protoNotificationRule(record) }
					})
				});
			}
			if (action.case === 'delete') {
				notificationRules = notificationRules.filter((record) => record.id !== action.value.ruleId);
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: {
							case: 'mutation',
							value: create(NotificationMutationResultSchema, { logicalId: action.value.ruleId })
						}
					})
				});
			}
			if (action.case === 'test') {
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: {
							case: 'test',
							value: create(NotificationTestResultSchema, {
								matchedRules: 1,
								createdNotifications: 1,
								queuedAttempts: 1
							})
						}
					})
				});
			}
			if (action.case === 'getInbox') {
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: {
							case: 'inbox',
							value: create(NotificationInboxSchema, {
								items: notificationInbox.items.map(protoNotificationItem),
								unreadCount: notificationInbox.unreadCount
							})
						}
					})
				});
			}
			if (action.case === 'getHistory') {
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: {
							case: 'history',
							value: create(NotificationHistorySchema, {
								groups: notificationHistory.map(protoNotificationHistory)
							})
						}
					})
				});
			}
			if (action.case === 'markSeen' || action.case === 'acknowledge' || action.case === 'clear') {
				const logicalId = action.value.logicalId;
				if (action.case === 'clear') {
					notificationInbox = {
						...notificationInbox,
						items: notificationInbox.items.filter((item) => item.logicalId !== logicalId)
					};
				} else {
					notificationInbox = {
						...notificationInbox,
						items: notificationInbox.items.map((item) =>
							item.logicalId === logicalId
								? {
										...item,
										seenAtMs: action.case === 'markSeen' ? Date.now() : item.seenAtMs,
										acknowledgedAtMs:
											action.case === 'acknowledge' ? Date.now() : item.acknowledgedAtMs
									}
								: item
						)
					};
				}
				notificationInbox.unreadCount = BigInt(
					notificationInbox.items.filter((item) => item.seenAtMs === null).length
				);
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: {
							case: 'mutation',
							value: create(NotificationMutationResultSchema, { logicalId })
						}
					})
				});
			}
			if (action.case === 'clearScope') {
				const previousCount = notificationInbox.items.length;
				const scope = action.value.scope;
				notificationInbox = {
					items: notificationInbox.items.filter((item) => {
						if (scope.case === 'all') return !scope.value;
						if (scope.case === 'ruleId') return item.ruleId !== scope.value;
						if (scope.case === 'beforeMs') return item.updatedAtMs >= Number(scope.value);
						return true;
					}),
					unreadCount: 0n
				};
				notificationInbox.unreadCount = BigInt(
					notificationInbox.items.filter((item) => item.seenAtMs === null).length
				);
				return encodedOk(request.requestId, {
					case: 'notificationRuleResult',
					value: create(NotificationRuleResultSchema, {
						result: {
							case: 'cleared',
							value: create(NotificationClearResultSchema, {
								clearedCount: BigInt(previousCount - notificationInbox.items.length)
							})
						}
					})
				});
			}
			return encodedError(request.requestId, 'unsupported notification action');
		}
		if (request.command.case === 'cloudNotificationCommand') {
			const action = request.command.value.action;
			if (!action.case) {
				return encodedError(request.requestId, 'cloud notification action is required');
			}
			requests.cloudNotificationActions.push(action.case);
			if (action.case === 'getSettings') {
				return encodedOk(request.requestId, {
					case: 'cloudNotificationResult',
					value: create(CloudNotificationResultSchema, {
						result: {
							case: 'settings',
							value: create(CloudNotificationSettingsSchema, {
								revision: cloudNotificationSettings.revision,
								enabled: cloudNotificationSettings.enabled,
								imagePreviewsEnabled: cloudNotificationSettings.imagePreviewsEnabled
							})
						}
					})
				});
			}
			if (action.case === 'updateSettings') {
				if (
					cloudConflictPending ||
					action.value.expectedRevision !== cloudNotificationSettings.revision
				) {
					cloudConflictPending = false;
					cloudNotificationSettings = {
						...cloudNotificationSettings,
						revision: cloudNotificationSettings.revision + 1n
					};
					return encodedError(request.requestId, 'cloud notification settings revision conflict');
				}
				if (action.value.imagePreviewsEnabled && !action.value.enabled) {
					return encodedError(
						request.requestId,
						'image previews cannot be enabled while cloud signaling is disabled'
					);
				}
				cloudNotificationSettings = {
					revision: cloudNotificationSettings.revision + 1n,
					enabled: action.value.enabled,
					imagePreviewsEnabled: action.value.imagePreviewsEnabled
				};
				return encodedOk(request.requestId, {
					case: 'cloudNotificationResult',
					value: create(CloudNotificationResultSchema, {
						result: {
							case: 'settings',
							value: create(CloudNotificationSettingsSchema, {
								revision: cloudNotificationSettings.revision,
								enabled: cloudNotificationSettings.enabled,
								imagePreviewsEnabled: cloudNotificationSettings.imagePreviewsEnabled
							})
						}
					})
				});
			}
			if (action.case === 'getStatus') {
				const next = cloudNotificationStatuses.shift();
				if (next) cloudNotificationLastStatus = next;
				return encodedOk(request.requestId, {
					case: 'cloudNotificationResult',
					value: create(CloudNotificationResultSchema, {
						result: {
							case: 'status',
							value: create(CloudNotificationStatusSchema, {
								state: protoCloudNotificationState(cloudNotificationLastStatus.state),
								paired: cloudNotificationLastStatus.paired,
								pending: cloudNotificationLastStatus.pending,
								acceptedLastHour: cloudNotificationLastStatus.acceptedLastHour,
								acceptedLastDay: cloudNotificationLastStatus.acceptedLastDay,
								suppressedLastHour: cloudNotificationLastStatus.suppressedLastHour,
								suppressedLastDay: cloudNotificationLastStatus.suppressedLastDay,
								nextEligibleAt:
									cloudNotificationLastStatus.nextEligibleAtMs === null
										? undefined
										: timestampFromDate(new Date(cloudNotificationLastStatus.nextEligibleAtMs)),
								lastAcceptedAt:
									cloudNotificationLastStatus.lastAcceptedAtMs === null
										? undefined
										: timestampFromDate(new Date(cloudNotificationLastStatus.lastAcceptedAtMs)),
								lastFailure: protoCloudNotificationFailure(cloudNotificationLastStatus.lastFailure)
							})
						}
					})
				});
			}
			if (action.case === 'test') {
				const testResult = cloudNotificationTests.shift() ?? {
					accepted: true,
					nextEligibleAtMs: null,
					failure: 'none'
				};
				return encodedOk(request.requestId, {
					case: 'cloudNotificationResult',
					value: create(CloudNotificationResultSchema, {
						result: {
							case: 'test',
							value: create(CloudNotificationTestResultSchema, {
								accepted: testResult.accepted,
								nextEligibleAt:
									testResult.nextEligibleAtMs === null
										? undefined
										: timestampFromDate(new Date(testResult.nextEligibleAtMs)),
								failure: protoCloudNotificationFailure(testResult.failure)
							})
						}
					})
				});
			}
			return encodedError(request.requestId, 'unsupported cloud notification action');
		}
		if (request.command.case === 'eventSearchCommand') {
			const action = request.command.value.action;
			if (action.case === 'query') {
				await eventSearchGates.shift();
				const query = action.value;
				if (query.search.case !== 'metadata') {
					return encodedError(request.requestId, 'mock supports metadata event search only');
				}
				const search = query.search.value;
				const startMs = query.startTime ? timestampFromProto(query.startTime) : 0;
				const endMs = query.endTime ? timestampFromProto(query.endTime) : Number.MAX_SAFE_INTEGER;
				requests.eventSearchQueries.push({
					queryId: query.queryId,
					eventIds: [...search.eventIds],
					sourceIds: [...search.sourceIds],
					startMs,
					endMs,
					eventTypes: [...search.eventTypes],
					origins: [...search.origins],
					zones: [...search.zones],
					minimumConfidence: search.minimumConfidence ?? null,
					image: search.image,
					text: search.text ?? null,
					pageSize: query.pageSize,
					pageToken: query.pageToken,
					includePreviewKeyframes: search.includePreviewKeyframes
				});
				if (query.pageToken && options.eventSearchPageError) {
					return encodedError(request.requestId, options.eventSearchPageError);
				}
				const sourceIds = new Set(search.sourceIds);
				const eventIds = new Set(search.eventIds);
				const eventTypes = new Set(search.eventTypes.map((value) => value.toLocaleLowerCase()));
				const origins = new Set(search.origins);
				const zones = new Set(search.zones.map((value) => value.toLocaleLowerCase()));
				const text = search.text?.trim().toLocaleLowerCase() ?? '';
				const matching = (options.storedEvents ?? [])
					.filter((fixture) => {
						const event = fixture.event;
						const hasImage =
							fixture.thumbnail !== undefined ||
							fixture.thumbnailDescriptorOnly === true ||
							event.thumbnail_url !== null;
						const origin = event.source === 'keeppeek' ? EventOrigin.KEEPPEEK : EventOrigin.CAMERA;
						return (
							(eventIds.size === 0 || eventIds.has(event.id)) &&
							(sourceIds.size === 0 || sourceIds.has(fixture.sourceId)) &&
							event.start_time_ms < endMs &&
							(event.end_time_ms ?? event.start_time_ms + 1) > startMs &&
							(eventTypes.size === 0 || eventTypes.has(event.kind.toLocaleLowerCase())) &&
							(origins.size === 0 || origins.has(origin)) &&
							(zones.size === 0 || zones.has(event.zone?.toLocaleLowerCase() ?? '')) &&
							(search.minimumConfidence === undefined ||
								(event.confidence !== null && event.confidence >= search.minimumConfidence)) &&
							(search.image === EventImageFilter.ANY ||
								(search.image === EventImageFilter.WITH_IMAGE && hasImage) ||
								(search.image === EventImageFilter.WITHOUT_IMAGE && !hasImage)) &&
							(!text ||
								[event.kind, event.text]
									.filter((value): value is string => value !== null && value !== undefined)
									.some((value) => value.toLocaleLowerCase().startsWith(text)))
						);
					})
					.toSorted(
						(left, right) =>
							right.event.start_time_ms - left.event.start_time_ms ||
							left.event.id.localeCompare(right.event.id)
					);
				const offset = query.pageToken.startsWith('page:')
					? Number(query.pageToken.slice('page:'.length))
					: 0;
				const pageSize = query.pageSize || 50;
				const hits = matching.slice(offset, offset + pageSize);
				for (const [index, fixture] of hits.entries()) {
					const event = fixture.event;
					const hasImage =
						fixture.thumbnail !== undefined ||
						fixture.thumbnailDescriptorOnly === true ||
						event.thumbnail_url !== null;
					const keyframes =
						fixture.thumbnail && search.includePreviewKeyframes
							? [
									create(EventSearchKeyframeSchema, {
										sourceId: fixture.sourceId,
										streamId: query.streamId,
										recordingId: event.id,
										fragmentSequence: 1n,
										eventTime: timestampFromDate(new Date(event.start_time_ms)),
										fragmentStartTime: timestampFromDate(new Date(event.start_time_ms)),
										byteLen: BigInt(fixture.thumbnail.byteLength)
									})
								]
							: [];
					const attachmentId = event.canonical_attachment_id ?? 'thumbnail';
					const canonicalAttachment = hasImage
						? create(EventAttachmentDescriptorSchema, {
								attachmentId,
								attachmentType: 'thumbnail',
								contentType: 'image/jpeg',
								byteLen: fixture.thumbnail ? BigInt(fixture.thumbnail.byteLength) : undefined,
								ordinal: 0,
								timestamp: timestampFromDate(new Date(event.start_time_ms))
							})
						: undefined;
					pendingDataMessages.push(
						encodedData(
							create(MessageSchema, {
								message: {
									case: 'eventSearch',
									value: create(EventSearchMessageSchema, {
										message: {
											case: 'result',
											value: create(EventSearchResultSchema, {
												queryId: query.queryId,
												sequence: BigInt(index + 1),
												hit: create(EventSearchHitSchema, {
													eventId: event.id,
													revision: BigInt(event.revision ?? 1),
													sourceId: fixture.sourceId,
													eventType: event.kind,
													origin:
														event.source === 'keeppeek' ? EventOrigin.KEEPPEEK : EventOrigin.CAMERA,
													startTime: timestampFromDate(new Date(event.start_time_ms)),
													endTime:
														event.end_time_ms === null
															? undefined
															: timestampFromDate(new Date(event.end_time_ms)),
													confidence: event.confidence ?? undefined,
													boundingBox: event.bbox
														? create(EventBoundingBoxSchema, {
																x: event.bbox[0],
																y: event.bbox[1],
																width: event.bbox[2],
																height: event.bbox[3]
															})
														: undefined,
													zone: event.zone ?? undefined,
													text: event.text ?? undefined,
													hasImageAttachment: hasImage,
													canonicalAttachment,
													attachments: canonicalAttachment ? [canonicalAttachment] : [],
													iconKey: event.icon_key,
													boundingBoxAttachmentId:
														event.bbox_attachment_id ??
														(hasImage && event.bbox ? attachmentId : undefined),
													imageAvailability: hasImage
														? fixture.thumbnailDescriptorOnly
															? EventImageAvailability.UNAVAILABLE
															: EventImageAvailability.AVAILABLE
														: EventImageAvailability.NONE,
													previewStartTime: timestampFromDate(
														new Date(event.start_time_ms - 5_000)
													),
													previewEndTime: timestampFromDate(
														new Date((event.end_time_ms ?? event.start_time_ms) + 10_000)
													),
													keyframes
												})
											})
										}
									})
								}
							})
						)
					);
				}
				const nextOffset = offset + hits.length;
				pendingDataMessages.push(
					encodedData(
						create(MessageSchema, {
							message: {
								case: 'eventSearch',
								value: create(EventSearchMessageSchema, {
									message: {
										case: 'queryEnd',
										value: create(EventSearchQueryEndSchema, {
											queryId: query.queryId,
											resultCount: BigInt(hits.length),
											nextPageToken: nextOffset < matching.length ? `page:${nextOffset}` : ''
										})
									}
								})
							}
						})
					)
				);
				return encodedOk(request.requestId, {
					case: 'eventSearchDelivery',
					value: create(EventSearchDeliverySchema, {
						queryId: query.queryId,
						channel: DataChannelKind.RELIABLE_DATA
					})
				});
			}
			if (action.case === 'listSavedSearches') {
				return encodedOk(request.requestId, {
					case: 'savedEventSearchResult',
					value: create(SavedEventSearchResultSchema, { ownerId: 'mock', searches: [] })
				});
			}
			if (action.case === 'cancelQuery') {
				requests.cancelledEventSearchQueries.push(action.value.queryId);
				return encodedOk(request.requestId, undefined);
			}
			if (action.case === 'fetchMedia') {
				const transfer = action.value;
				requests.eventMediaFetches.push(transfer.transferId);
				activeEventMedia += 1;
				requests.maxConcurrentEventMedia = Math.max(
					requests.maxConcurrentEventMedia,
					activeEventMedia
				);
				await eventMediaGates.shift();
				activeEventMedia -= 1;
				for (const object of transfer.objects) {
					const fixture = (options.storedEvents ?? []).find(
						(candidate) =>
							candidate.event.id ===
							(object.representation === StoredMediaObjectRepresentation.EVENT_ATTACHMENT
								? object.eventId
								: object.recordingId)
					);
					if (!fixture?.thumbnail) continue;
					pendingDataMessages.push(
						encodedData(
							create(MessageSchema, {
								message: {
									case: 'eventSearch',
									value: create(EventSearchMessageSchema, {
										message: {
											case: 'mediaChunk',
											value: create(EventSearchMediaChunkSchema, {
												transferId: transfer.transferId,
												objectId: object.objectId,
												representation: object.representation,
												contentType:
													object.representation === StoredMediaObjectRepresentation.EVENT_ATTACHMENT
														? 'image/jpeg'
														: 'video/avc',
												byteLen: BigInt(fixture.thumbnail.byteLength),
												chunkCount: 1,
												payload: fixture.thumbnail,
												codec:
													object.representation === StoredMediaObjectRepresentation.EVENT_ATTACHMENT
														? ''
														: 'avc1.42C01F',
												width: 1,
												height: 1,
												decoderConfig:
													object.representation === StoredMediaObjectRepresentation.EVENT_ATTACHMENT
														? new Uint8Array()
														: Uint8Array.from([1]),
												nalLengthSize:
													object.representation === StoredMediaObjectRepresentation.EVENT_ATTACHMENT
														? 0
														: 4,
												eventId: object.eventId,
												eventRevision: object.eventRevision,
												attachmentId: object.attachmentId
											})
										}
									})
								}
							})
						)
					);
				}
				pendingDataMessages.push(
					encodedData(
						create(MessageSchema, {
							message: {
								case: 'eventSearch',
								value: create(EventSearchMessageSchema, {
									message: {
										case: 'mediaEnd',
										value: create(EventSearchMediaEndSchema, {
											transferId: transfer.transferId,
											objectCount: transfer.objects.length
										})
									}
								})
							}
						})
					)
				);
				return encodedOk(request.requestId, {
					case: 'eventSearchMediaDelivery',
					value: create(EventSearchMediaDeliverySchema, {
						transferId: transfer.transferId,
						channel: DataChannelKind.RELIABLE_DATA,
						objectCount: transfer.objects.length
					})
				});
			}
			if (action.case === 'cancelMedia') {
				requests.cancelledEventMedia.push(action.value.transferId);
				return encodedOk(request.requestId, undefined);
			}
			throw new Error(`unexpected event search action ${action.case}`);
		}
		if (request.command.case === 'storedMediaCommand') {
			const action = request.command.value.action;
			if (action.case === 'planTimelapse') {
				const req = action.value;
				const startMs = req.startTime ? timestampFromProto(req.startTime) : 0;
				const endMs = req.endTime ? timestampFromProto(req.endTime) : startMs + 3_600_000;
				const planned = options.timelapsePlan?.(req) ?? {
					samples: [
						{ index: 0, requestedMs: startMs, actualMs: startMs + 1000 },
						{ index: 1, requestedMs: startMs + 600_000, actualMs: startMs + 601_000 }
					],
					gaps: []
				};
				const gapReasonCode = (
					reason:
						'missing' | 'retained' | 'privacy' | 'unsupported_codec' | 'corrupt' | 'open_recording'
				) => {
					switch (reason) {
						case 'retained':
							return TimelapseGapReason.RETAINED;
						case 'privacy':
							return TimelapseGapReason.PRIVACY;
						case 'unsupported_codec':
							return TimelapseGapReason.UNSUPPORTED_CODEC;
						case 'corrupt':
							return TimelapseGapReason.CORRUPT;
						case 'open_recording':
							return TimelapseGapReason.OPEN_RECORDING;
						default:
							return TimelapseGapReason.MISSING;
					}
				};
				const items = [
					...planned.samples.map((sample) =>
						create(TimelapsePlanItemSchema, {
							entry: {
								case: 'sample',
								value: create(TimelapseSampleSchema, {
									index: sample.index,
									requestedTime: timestampFromDate(new Date(sample.requestedMs)),
									actualTime: timestampFromDate(new Date(sample.actualMs)),
									recordingId: sample.recordingId ?? 'rec-1',
									fragmentSequence: 1n,
									sampleOrdinal: sample.index + 1,
									codec: sample.codec ?? 'h264',
									width: sample.width ?? 640,
									height: sample.height ?? 360,
									encodedBytes: 4096,
									sampleToken: new Uint8Array([1, 2, 3, sample.index & 0xff])
								})
							}
						})
					),
					...(planned.gaps ?? []).map((gap) =>
						create(TimelapsePlanItemSchema, {
							entry: {
								case: 'gap',
								value: create(TimelapseGapSchema, {
									startTime: timestampFromDate(new Date(gap.startMs)),
									endTime: timestampFromDate(new Date(gap.endMs)),
									reason: gapReasonCode(gap.reason)
								})
							}
						})
					)
				];
				const fps = req.outputPreview?.outputFps || 10;
				const gapDurationMs = (planned.gaps ?? []).reduce(
					(acc, gap) => acc + Math.max(0, gap.endMs - gap.startMs),
					0
				);
				return encodedOk(request.requestId, {
					case: 'timelapsePlan',
					value: create(TimelapsePlanResultSchema, {
						sourceId: req.sourceId,
						streamId: req.streamId,
						requestedStartTime: timestampFromDate(new Date(startMs)),
						requestedEndTime: timestampFromDate(new Date(endMs)),
						sourceFingerprint: 'fp-mock-timelapse-1',
						catalogRevision: 1n,
						estimate: create(TimelapseEstimateSchema, {
							sampleCount: planned.samples.length,
							gapCount: planned.gaps?.length ?? 0,
							gapDurationMs: BigInt(gapDurationMs),
							outputDurationMs: BigInt(Math.round((planned.samples.length * 1000) / fps)),
							estimatedSourceBytes: BigInt(planned.samples.length * 32_768),
							estimatedOutputBytes: BigInt(planned.samples.length * 16_384 + 65_536),
							requiresConfirmation: planned.requiresConfirmation ?? false,
							encoderAvailable: planned.encoderAvailable ?? true,
							siteTimezone: planned.siteTimezone ?? 'UTC'
						}),
						items,
						totalSamples: planned.samples.length,
						nextPageToken: planned.nextPageToken ?? ''
					})
				});
			}
			if (action.case === 'fetchTimelapseSamples') {
				pendingDataMessages.push(
					encodedData(
						create(MessageSchema, {
							message: {
								case: 'storedMedia',
								value: create(StoredMediaMessageSchema, {
									message: {
										case: 'timelapseSampleEnd',
										value: create(TimelapseSampleEndSchema, {
											transferId: action.value.transferId,
											deliveredCount: 0,
											cancelled: false
										})
									}
								})
							}
						})
					)
				);
				return encodedOk(request.requestId, {
					case: 'timelapseSampleDelivery',
					value: create(TimelapseSampleDeliverySchema, {
						transferId: action.value.transferId,
						channel: DataChannelKind.RELIABLE_DATA,
						acceptedCount: 0,
						rejected: []
					})
				});
			}
			if (action.case === 'cancelTimelapseSamples') {
				return encodedOk(request.requestId);
			}
			if (action.case === 'queryTimeline') {
				const query = action.value;
				await options.beforeStoredTimelineQuery?.(query.sourceIds);
				await storedTimelineGates.shift();
				const startMs = query.startTime ? timestampFromProto(query.startTime) : 0;
				const endMs = query.endTime ? timestampFromProto(query.endTime) : Number.MAX_SAFE_INTEGER;
				requests.storedTimelineQueries.push({
					sourceIds: [...query.sourceIds],
					startMs,
					endMs,
					includeAttachments: query.events?.includeAttachments ?? false,
					includeAvailability: !query.omitAvailability,
					availabilityBucketMs: query.availabilityBucket
						? Number(query.availabilityBucket.seconds) * 1_000 +
							query.availabilityBucket.nanos / 1_000_000
						: null
				});
				const sourceIds = new Set(query.sourceIds);
				const rangeFixtures = query.availabilityBucket
					? (options.storedBucketedRanges ?? options.storedRanges)
					: options.storedRanges;
				const ranges = (rangeFixtures ?? []).filter(
					(range) =>
						(sourceIds.size === 0 || sourceIds.has(range.sourceId)) &&
						range.startMs < endMs &&
						range.endMs > startMs
				);
				const events = query.events
					? (options.storedEvents ?? []).filter(
							(fixture) =>
								(sourceIds.size === 0 || sourceIds.has(fixture.sourceId)) &&
								fixture.event.start_time_ms < endMs &&
								(fixture.event.end_time_ms ?? fixture.event.start_time_ms) >= startMs &&
								(query.events?.eventTypes.length === 0 ||
									query.events?.eventTypes.includes(fixture.event.kind))
						)
					: [];
				let pageCount = 0n;
				if (ranges.length > 0 || events.length > 0) {
					pageCount = 1n;
					pendingDataMessages.push(
						encodedData(
							create(MessageSchema, {
								message: {
									case: 'storedMediaQuery',
									value: create(StoredMediaQueryMessageSchema, {
										message: {
											case: 'page',
											value: create(StoredMediaQueryPageSchema, {
												queryId: query.queryId,
												sequence: 1n,
												availability: ranges.map((range) =>
													create(StoredMediaRangeSchema, {
														sourceId: range.sourceId,
														streamId: range.streamId,
														startTime: timestampFromDate(new Date(range.startMs)),
														endTime: timestampFromDate(new Date(range.endMs))
													})
												),
												events: events.map((fixture) => protoEvent(fixture))
											})
										}
									})
								}
							})
						)
					);
				}
				let attachmentCount = 0n;
				if (query.events?.includeAttachments) {
					for (const fixture of events) {
						if (!fixture.thumbnail) continue;
						attachmentCount += 1n;
						pendingDataMessages.push(
							encodedData(
								create(MessageSchema, {
									message: {
										case: 'event',
										value: create(EventMessageSchema, {
											message: {
												case: 'attachment',
												value: create(EventAttachmentChunkSchema, {
													context: { case: 'queryId', value: query.queryId },
													eventId: fixture.event.id,
													revision: 1n,
													attachmentId: 'thumbnail',
													attachmentType: 'thumbnail',
													contentType: 'image/jpeg',
													ordinal: 0,
													timestamp: timestampFromDate(new Date(fixture.event.start_time_ms)),
													sequence: attachmentCount,
													chunkIndex: 0,
													chunkCount: 1,
													payload: fixture.thumbnail
												})
											}
										})
									}
								})
							)
						);
					}
				}
				pendingDataMessages.push(
					encodedData(
						create(MessageSchema, {
							message: {
								case: 'storedMediaQuery',
								value: create(StoredMediaQueryMessageSchema, {
									message: {
										case: 'end',
										value: create(StoredMediaQueryEndSchema, {
											queryId: query.queryId,
											pageCount,
											attachmentCount
										})
									}
								})
							}
						})
					)
				);
				return encodedOk(request.requestId, {
					case: 'storedMediaQueryDelivery',
					value: create(StoredMediaQueryDeliverySchema, {
						queryId: query.queryId,
						channel: DataChannelKind.RELIABLE_DATA
					})
				});
			}
			if (action.case === 'open') {
				const open = action.value;
				requests.storedOpens.push({
					storedMediaId: open.storedMediaId,
					sourceId: open.sourceId,
					streamId: open.streamId,
					timestampMs: open.timestamp ? timestampFromProto(open.timestamp) : 0
				});
				await storedOpenGates.shift();
				const state = create(StoredMediaStateSchema, {
					storedMediaId: open.storedMediaId,
					status: StoredMediaStatus.ACTIVE,
					generation: 1n,
					requestedTime: open.timestamp,
					fragmentTime: open.timestamp,
					endTime: open.endTime,
					mode: open.mode,
					playing: open.playing,
					playbackRate: open.playbackRate,
					delivery: create(StoredMediaDeliverySchema, {
						mediaChannel: DataChannelKind.RELIABLE_DATA,
						contentType: 'video/mp4; codecs="avc1.42E01E"',
						maxBufferDuration: durationFromMs(120_000)
					})
				});
				storedCursors.set(open.storedMediaId, state);
				return encodedOk(request.requestId, { case: 'storedMediaState', value: state });
			}
			if (action.case === 'setPlayback') {
				if (options.storedCommitPlaybackError && action.value.mode === StoredMediaMode.PLAYBACK) {
					return encodedError(request.requestId, options.storedCommitPlaybackError);
				}
				const current = storedCursors.get(action.value.storedMediaId);
				if (!current) return encodedError(request.requestId, 'stored media cursor not found');
				const state = create(StoredMediaStateSchema, {
					...current,
					playing: action.value.playing ?? current.playing,
					playbackRate: action.value.playbackRate ?? current.playbackRate,
					mode: action.value.mode ?? current.mode
				});
				storedCursors.set(action.value.storedMediaId, state);
				return encodedOk(request.requestId, { case: 'storedMediaState', value: state });
			}
			if (action.case === 'seek') {
				await storedOpenGates.shift();
				const current = storedCursors.get(action.value.storedMediaId);
				if (!current) return encodedError(request.requestId, 'stored media cursor not found');
				requests.storedSeeks.push({
					storedMediaId: action.value.storedMediaId,
					timestampMs: action.value.timestamp ? timestampFromProto(action.value.timestamp) : 0
				});
				if (options.storedSeekError) {
					return encodedError(request.requestId, options.storedSeekError);
				}
				const state = create(StoredMediaStateSchema, {
					...current,
					generation: current.generation + 1n,
					requestedTime: action.value.timestamp,
					fragmentTime: action.value.timestamp
				});
				storedCursors.set(action.value.storedMediaId, state);
				return encodedOk(request.requestId, { case: 'storedMediaState', value: state });
			}
			if (action.case === 'refill') {
				const current = storedCursors.get(action.value.storedMediaId);
				if (!current) return encodedError(request.requestId, 'stored media cursor not found');
				requests.storedRefills.push({
					storedMediaId: action.value.storedMediaId,
					playbackTimeMs: action.value.playbackTime
						? timestampFromProto(action.value.playbackTime)
						: 0
				});
				const state = create(StoredMediaStateSchema, {
					...current,
					status: StoredMediaStatus.ENDED
				});
				storedCursors.set(action.value.storedMediaId, state);
				return encodedOk(request.requestId, { case: 'storedMediaState', value: state });
			}
			if (action.case === 'close') {
				requests.storedCloses.push(action.value.storedMediaId);
				storedCursors.delete(action.value.storedMediaId);
				return encodedOk(request.requestId, undefined);
			}
			if (action.case === 'cancelTimelineQuery') {
				return encodedOk(request.requestId, undefined);
			}
			throw new Error(`unexpected stored media action ${action.case}`);
		}
		if (request.command.case === 'exportCommand') {
			const action = request.command.value.action;
			if (action.case === undefined) throw new Error('export action is empty');
			requests.exportJobs.push({
				action: action.case,
				...('jobId' in action.value ? { jobId: action.value.jobId } : {}),
				...(action.case === 'create'
					? {
							sourceId: action.value.sourceId,
							streamId: action.value.streamId,
							startMs: action.value.startTime
								? timestampFromProto(action.value.startTime)
								: undefined,
							endMs: action.value.endTime ? timestampFromProto(action.value.endTime) : undefined,
							eventId: action.value.eventSeed?.eventId,
							allowPartial: action.value.allowPartial,
							burnInTimestamp: action.value.burnInTimestamp
						}
					: {})
			});
			if (action.case === 'list') {
				return encodedOk(request.requestId, {
					case: 'exportJobs',
					value: create(ExportJobListSchema, { jobs: [...exportJobs.values()] })
				});
			}
			if (action.case === 'create') {
				const command = action.value;
				const manifestBytes =
					options.timelapseManifestFile ??
					new TextEncoder().encode(
						JSON.stringify({
							schema_version: 1,
							silent: true,
							utc_provenance: true,
							output_sha256: exportFileHash
						})
					);
				const manifestHash = createHash('sha256').update(manifestBytes).digest('hex');
				const base = create(ExportJobSchema, {
					jobId: command.jobId,
					sourceId: command.sourceId,
					streamId: command.streamId,
					requestedStartTime: command.startTime,
					requestedEndTime: command.endTime,
					status: command.burnInTimestamp ? ExportJobStatus.FAILED : ExportJobStatus.RUNNING,
					error: command.burnInTimestamp
						? 'Timestamp burn-in requires a configured re-encoding worker'
						: undefined,
					burnInTimestamp: command.burnInTimestamp,
					eventSeed: command.eventSeed,
					timelapse: command.timelapse
						? create(TimelapseJobSummarySchema, {
								options: command.timelapse,
								sampleCount: 2,
								gapCount: 0,
								outputDurationMs: 200n,
								outputWidth: command.timelapse.maxWidth,
								outputHeight: command.timelapse.maxHeight,
								silent: true,
								sourceFingerprint: 'fp-mock-timelapse-1',
								siteTimezone: 'UTC',
								manifestSchemaVersion: 1,
								manifestFileName: `${command.jobId}.manifest.json`,
								manifestSha256: manifestHash,
								manifestBytes: BigInt(manifestBytes.byteLength)
							})
						: undefined
				});
				const fixture = exportCreateResults.shift();
				const exportJob = fixture ? applyExportFixture(base, fixture, exportFileHash) : base;
				exportJobs.set(exportJob.jobId, exportJob);
				return encodedOk(request.requestId, { case: 'exportJob', value: exportJob });
			}
			const current = exportJobs.get(action.value.jobId);
			if (!current) return encodedError(request.requestId, 'export job not found');
			if (action.case === 'get') {
				const fixture = exportGetResults.shift();
				const exportJob = fixture ? applyExportFixture(current, fixture, exportFileHash) : current;
				exportJobs.set(exportJob.jobId, exportJob);
				return encodedOk(request.requestId, { case: 'exportJob', value: exportJob });
			}
			if (action.case === 'cancel') {
				const exportJob = create(ExportJobSchema, {
					...current,
					status: ExportJobStatus.CANCELLED
				});
				exportJobs.set(exportJob.jobId, exportJob);
				return encodedOk(request.requestId, { case: 'exportJob', value: exportJob });
			}
			if (action.case === 'retry') {
				const exportJob = options.exportRetryResult
					? applyExportFixture(current, options.exportRetryResult, exportFileHash)
					: create(ExportJobSchema, {
							...current,
							status: ExportJobStatus.RUNNING,
							progressPerMille: 0,
							bytesWritten: 0n,
							error: undefined
						});
				exportJobs.set(exportJob.jobId, exportJob);
				return encodedOk(request.requestId, { case: 'exportJob', value: exportJob });
			}
			if (current.status !== ExportJobStatus.READY) {
				return encodedError(request.requestId, 'export job is not ready');
			}
			const isManifest = action.value.artifact === ExportArtifactKind.MANIFEST;
			const manifestPayload =
				options.timelapseManifestFile ??
				new TextEncoder().encode(
					JSON.stringify({
						schema_version: 1,
						silent: true,
						utc_provenance: true,
						output_sha256: exportFileHash
					})
				);
			const downloadPayload = isManifest ? manifestPayload : exportFile;
			const downloadSha = isManifest
				? createHash('sha256').update(manifestPayload).digest('hex')
				: exportFileHash;
			const downloadFileName = isManifest
				? (current.timelapse?.manifestFileName ?? `${current.jobId}.manifest.json`)
				: current.fileName;
			const chunkSize = Math.max(1, Math.ceil(downloadPayload.byteLength / 2));
			const chunkCount = Math.ceil(downloadPayload.byteLength / chunkSize);
			for (let chunkIndex = 0; chunkIndex < chunkCount; chunkIndex += 1) {
				pendingDataMessages.push(
					encodedData(
						create(MessageSchema, {
							message: {
								case: 'export',
								value: create(ExportMessageSchema, {
									message: {
										case: 'fileChunk',
										value: create(ExportFileChunkSchema, {
											jobId: current.jobId,
											chunkIndex,
											chunkCount,
											payload: downloadPayload.slice(
												chunkIndex * chunkSize,
												Math.min(downloadPayload.byteLength, (chunkIndex + 1) * chunkSize)
											)
										})
									}
								})
							}
						})
					)
				);
			}
			return encodedOk(request.requestId, {
				case: 'exportDownload',
				value: create(ExportDownloadResultSchema, {
					job: current,
					channel: DataChannelKind.RELIABLE_DATA,
					chunkCount,
					artifact: isManifest ? ExportArtifactKind.MANIFEST : ExportArtifactKind.MEDIA,
					fileName: downloadFileName,
					sha256: downloadSha
				})
			});
		}
		if (request.command.case === 'healthCommand' && request.command.value.action.case === 'get') {
			await options.healthGate;
			if (options.healthError) return encodedError(request.requestId, options.healthError);
			if (applyTriggered && healthAfterApply.length > 0) {
				const next =
					healthAfterApply[Math.min(healthAfterApplyIndex, healthAfterApply.length - 1)]!;
				healthAfterApplyIndex += 1;
				requests.healthAfterApplyPolls += 1;
				return encodedOk(request.requestId, {
					case: 'healthResult',
					value: protoHealthSnapshot(next)
				});
			}
			const baseHealth =
				healthSequence[Math.min(healthSequenceIndex, healthSequence.length - 1)] ??
				options.health ??
				{};
			const health: HealthFixture =
				supervisorOverride && healthSequence.length === 0
					? {
							...baseHealth,
							system: {
								...baseHealth.system,
								supervisor: supervisorOverride
							}
						}
					: baseHealth;
			healthSequenceIndex += 1;
			return encodedOk(request.requestId, {
				case: 'healthResult',
				value: protoHealthSnapshot(health)
			});
		}
		if (
			request.command.case === 'healthCommand' &&
			request.command.value.action.case === 'getMetrics'
		) {
			const err =
				typeof options.metricsSnapshotError === 'function'
					? options.metricsSnapshotError()
					: options.metricsSnapshotError;
			if (err) return encodedError(request.requestId, err);
			const prometheusText =
				typeof options.metricsSnapshot === 'function'
					? await options.metricsSnapshot()
					: (options.metricsSnapshot ?? 'keeppeek_server_info 1\n');
			return encodedOk(request.requestId, {
				case: 'metricsSnapshotResult',
				value: create(MetricsSnapshotResultSchema, {
					prometheusText,
					generatedAtMs: BigInt(Date.now())
				})
			});
		}
		if (request.command.case === 'recordingCoverageCommand') {
			if (request.command.value.action.case !== 'get') {
				return encodedError(request.requestId, 'recordingCoverageCommand action is required');
			}
			const coverage = options.recordingCoverage
				? await options.recordingCoverage(request.command.value.action.value)
				: create(RecordingCoverageResultSchema, {
						generatedAtMs: BigInt(Date.now()),
						catalogAvailable: true,
						catalogRevision: 1n,
						window: create(CoverageWindowSchema, {
							startMs: BigInt(Date.now() - 86_400_000),
							endMs: BigInt(Date.now()),
							minimumGapMs: 60_000n
						}),
						totals: create(RecordingCoverageTotalsSchema, { cameras: 0n }),
						storage: create(RecordingCoverageStorageSchema, {
							pressure: 'normal',
							recordingState: 'active',
							projectionAssumption: 'default'
						}),
						groups: [],
						cameras: [],
						findings: []
					});
			return encodedOk(request.requestId, {
				case: 'recordingCoverageResult',
				value: coverage
			});
		}
		if (request.command.case === 'reportingCommand') {
			if (options.onReportingCommand) {
				const result = await options.onReportingCommand(request.command.value);
				if ('error' in result) return encodedError(request.requestId, result.error);
				return encodedOk(request.requestId, {
					case: 'reportingResult',
					value: result
				});
			}
			const actionCase = request.command.value.action.case;
			const fallbackResult =
				actionCase === 'getStatus'
					? create(ReportingResultSchema, {
							result: {
								case: 'status',
								value: create(ReportingStatusResultSchema, { configured: false })
							}
						})
					: actionCase === 'recordAudit'
						? create(ReportingResultSchema, {
								result: { case: 'audit', value: create(ReportingAuditResultSchema) }
							})
						: create(ReportingResultSchema, {
								result: {
									case: 'grant',
									value: create(ReportingGrantResultSchema, {
										id: 'mock-report-1',
										grant: 'mock-grant-1',
										expires: BigInt(Math.floor(Date.now() / 1000) + 300)
									})
								}
							});
			return encodedOk(request.requestId, {
				case: 'reportingResult',
				value: fallbackResult
			});
		}
		if (request.command.case === 'loggingCommand') {
			const action = request.command.value.action;
			if (action.case === 'getSnapshot') {
				const snap = options.logSnapshot?.() ?? { entries: [], truncated: false };
				return encodedOk(request.requestId, {
					case: 'logSnapshotResult',
					value: create(LogSnapshotResultSchema, {
						entries: snap.entries.map((entry) =>
							create(LogEntrySchema, {
								sequence: entry.sequence,
								timestampMs: entry.timestampMs,
								level: entry.level,
								target: entry.target,
								message: entry.message,
								...(entry.fields ? { fields: entry.fields } : {})
							})
						),
						...(snap.oldestSequence !== undefined ? { oldestSequence: snap.oldestSequence } : {}),
						...(snap.newestSequence !== undefined ? { newestSequence: snap.newestSequence } : {}),
						truncated: snap.truncated ?? false,
						...(snap.generation !== undefined ? { generation: snap.generation } : {}),
						stats: create(LogBufferStatsSchema, {
							entryCount: BigInt(snap.entries.length),
							byteCount: 256n,
							maxEntries: 10_000n,
							maxBytes: 8_388_608n,
							activeStreams: snap.activeStreams ?? 1n,
							maxStreams: 8n
						})
					})
				});
			}
			if (action.case === 'subscribeLogs') {
				for (const entry of options.logStreamEvents ?? []) {
					const note = create(ControlEnvelopeSchema, {
						message: {
							case: 'notification',
							value: create(NotificationSchema, {
								event: {
									case: 'logStreamEvent',
									value: create(LogStreamEventSchema, {
										event: {
											case: 'entry',
											value: create(LogEntrySchema, {
												sequence: entry.sequence,
												timestampMs: entry.timestampMs,
												level: entry.level,
												target: entry.target,
												message: entry.message,
												...(entry.fields ? { fields: entry.fields } : {})
											})
										}
									})
								}
							})
						}
					});
					pendingControlNotifications.push(Array.from(toBinary(ControlEnvelopeSchema, note)));
				}
				return encodedOk(request.requestId, {
					case: 'subscribeLogsResult',
					value: create(SubscribeLogsResultSchema, { replayTruncated: false })
				});
			}
			if (action.case === 'unsubscribeLogs') {
				return encodedOk(request.requestId, {
					case: 'subscribeLogsResult',
					value: create(SubscribeLogsResultSchema, { replayTruncated: false })
				});
			}
			if (action.case === 'setFilter') {
				requests.loggingFilters.push(action.value.filter);
				if (action.value.filter.includes('verbose')) {
					return encodedError(request.requestId, 'invalid log filter');
				}
				activeFilter = action.value.filter;
			} else if (action.case !== 'getSettings') {
				throw new Error(`unexpected logging action ${action.case}`);
			}
			return encodedOk(request.requestId, {
				case: 'loggingSettingsResult',
				value: create(LoggingSettingsResultSchema, {
					activeFilter,
					defaultFilter: 'info,keeppeek=debug',
					version: '0.1.0',
					buffer: create(LogBufferStatsSchema, {
						entryCount: 1n,
						byteCount: 256n,
						maxEntries: 10_000n,
						maxBytes: 8_388_608n,
						activeStreams: 1n,
						maxStreams: 8n
					})
				})
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'getAccessSession'
		) {
			return encodedOk(request.requestId, {
				case: 'accessSessionResult',
				value: create(AccessSessionResultSchema, { current: accessSessions[0], sessions: [] })
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'listAccessCredentials'
		) {
			return encodedOk(request.requestId, {
				case: 'accessCredentialResult',
				value: create(AccessCredentialResultSchema, { credentials: accessCredentials })
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'createAccessCredential'
		) {
			requests.accessCredentialCreates += 1;
			const action = request.command.value.action.value;
			const credential = create(AccessCredentialSchema, {
				credentialId: `550e8400-e29b-41d4-a716-${String(446655440001 + requests.accessCredentialCreates)}`,
				name: action.name,
				description: action.description,
				role: action.role,
				createdAtMs: 1_777_000_020_000n,
				expiresAtMs: action.expiresAtMs,
				revision: 1n
			});
			accessCredentials = [...accessCredentials, credential];
			return encodedOk(request.requestId, {
				case: 'accessCredentialResult',
				value: create(AccessCredentialResultSchema, {
					credentials: [credential],
					accessKey: '550e8400-e29b-41d4-a716-446655440002'
				})
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'rotateAccessCredential'
		) {
			requests.accessCredentialRotations += 1;
			const credentialId = request.command.value.action.value.credentialId;
			const index = accessCredentials.findIndex(
				(credential) => credential.credentialId === credentialId
			);
			const current = accessCredentials[index];
			if (!current) return encodedError(request.requestId, 'credential not found');
			const credential = create(AccessCredentialSchema, {
				...current,
				rotatedAtMs: 1_777_000_030_000n,
				revision: current.revision + 1n,
				initialAccessKeyPending: false
			});
			accessCredentials[index] = credential;
			return encodedOk(request.requestId, {
				case: 'accessCredentialResult',
				value: create(AccessCredentialResultSchema, {
					credentials: [credential],
					accessKey: options.rotatedAccessKey ?? '3d813cbb-47fb-4a95-953d-1339b8ff7f54'
				})
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'setAccessCredentialEnabled'
		) {
			const action = request.command.value.action.value;
			const index = accessCredentials.findIndex(
				(credential) => credential.credentialId === action.credentialId
			);
			const current = accessCredentials[index];
			if (!current) return encodedError(request.requestId, 'credential not found');
			const credential = create(AccessCredentialSchema, {
				...current,
				disabled: !action.enabled,
				revision: current.revision + 1n
			});
			accessCredentials[index] = credential;
			return encodedOk(request.requestId, {
				case: 'accessCredentialResult',
				value: create(AccessCredentialResultSchema, { credentials: [credential] })
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'revokeAccessCredential'
		) {
			requests.accessCredentialRevocations += 1;
			const credentialId = request.command.value.action.value.credentialId;
			const index = accessCredentials.findIndex(
				(credential) => credential.credentialId === credentialId
			);
			const current = accessCredentials[index];
			if (!current) return encodedError(request.requestId, 'credential not found');
			const credential = create(AccessCredentialSchema, {
				...current,
				revokedAtMs: 1_777_000_040_000n,
				revision: current.revision + 1n
			});
			accessCredentials[index] = credential;
			return encodedOk(request.requestId, {
				case: 'accessCredentialResult',
				value: create(AccessCredentialResultSchema, { credentials: [credential] })
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'listAccessSessions'
		) {
			return encodedOk(request.requestId, {
				case: 'accessSessionResult',
				value: create(AccessSessionResultSchema, {
					current: accessSessions[0],
					sessions: accessSessions
				})
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'revokeAccessSession'
		) {
			requests.accessSessionRevocations += 1;
			const sessionId = request.command.value.action.value.sessionId;
			const current = accessSessions[0];
			accessSessions = accessSessions.filter((session) => session.sessionId !== sessionId);
			return encodedOk(request.requestId, {
				case: 'accessSessionResult',
				value: create(AccessSessionResultSchema, { current, sessions: [] })
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'listAccessAudit'
		) {
			return encodedOk(request.requestId, {
				case: 'accessAuditResult',
				value: create(AccessAuditResultSchema, { events: accessAudit })
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'restart'
		) {
			requests.restarts += 1;
			return encodedOk(request.requestId, {
				case: 'restartResult',
				value: create(RestartResultSchema, { restarting: true })
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'checkForUpdates'
		) {
			const requestedChannel = request.command.value.action.value.channel;
			requests.updateChecks.push(
				requestedChannel === ProtoSupervisorUpdateChannel.RELEASE
					? 'release'
					: requestedChannel === ProtoSupervisorUpdateChannel.MAIN
						? 'main'
						: 'default'
			);
			const result = options.updateCheckResult;
			const channel =
				result?.channel === 'main' || requestedChannel === ProtoSupervisorUpdateChannel.MAIN
					? ProtoSupervisorUpdateChannel.MAIN
					: ProtoSupervisorUpdateChannel.RELEASE;
			const supervisor =
				result?.supervisor ?? supervisorOverride ?? options.health?.system?.supervisor ?? undefined;
			return encodedOk(request.requestId, {
				case: 'checkForUpdatesResult',
				value: create(CheckForUpdatesResultSchema, {
					channel,
					currentVersion: result?.current_version ?? options.health?.version ?? '0.4.1-test',
					notModified: result?.not_modified ?? false,
					compatibleTag: result?.compatible_tag ?? undefined,
					compatibleVersion: result?.compatible_version ?? undefined,
					signedManifestAvailable: result?.signed_manifest_available ?? true,
					standaloneBinaryAvailable: result?.standalone_binary_available ?? true,
					newerMajorVersion: result?.newer_major_version ?? undefined,
					requiresFreshInstall: result?.requires_fresh_install ?? false,
					checkedAtUnixMs: fixtureBigInt(result?.checked_at_unix_ms ?? 1_750_000_000_000),
					updateAvailable: result?.update_available ?? false,
					compatibleBuildSeq: optionalFixtureBigInt(result?.compatible_build_seq),
					compatibleCommitSha: result?.compatible_commit_sha ?? undefined,
					upToDate: result?.up_to_date ?? !(result?.update_available ?? false),
					breakingRunnerReason: result?.breaking_runner_reason ?? undefined,
					installerUrl: result?.installer_url ?? undefined,
					currentCommitSha: result?.current_commit_sha ?? undefined,
					currentBuildSeq: optionalFixtureBigInt(result?.current_build_seq),
					supervisor: supervisor ? protoSupervisorStatus(supervisor) : undefined
				})
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'setUpdateSettings'
		) {
			if (options.updateSettingsError) {
				return encodedError(request.requestId, options.updateSettingsError);
			}
			const req = request.command.value.action.value;
			const channel: 'release' | 'main' | null =
				req.channel === ProtoSupervisorUpdateChannel.MAIN
					? 'main'
					: req.channel === ProtoSupervisorUpdateChannel.RELEASE
						? 'release'
						: null;
			const mode: SupervisorUpdateMode =
				req.mode === ProtoSupervisorUpdateMode.AUTO
					? 'auto'
					: req.mode === ProtoSupervisorUpdateMode.MANUAL
						? 'manual'
						: 'notify';
			requests.updateSettings.push({ channel, mode });
			const baseSupervisor: DeepPartial<SupervisorUpdateStatus> = supervisorOverride ??
				options.health?.system?.supervisor ?? { supervised: false };
			supervisorOverride = {
				...baseSupervisor,
				configured_channel: channel ?? baseSupervisor.configured_channel,
				active_channel:
					channel && baseSupervisor.supervised ? channel : baseSupervisor.active_channel,
				update_mode: mode
			};
			return encodedOk(request.requestId, {
				case: 'setUpdateSettingsResult',
				value: create(SetUpdateSettingsResultSchema, {
					supervisor: protoSupervisorStatus(supervisorOverride)
				})
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'applyUpdate'
		) {
			if (options.applyUpdateError) {
				return encodedError(request.requestId, options.applyUpdateError);
			}
			const requestedChannel = request.command.value.action.value.channel;
			requests.applyUpdates.push(
				requestedChannel === ProtoSupervisorUpdateChannel.RELEASE
					? 'release'
					: requestedChannel === ProtoSupervisorUpdateChannel.MAIN
						? 'main'
						: 'default'
			);
			const result = options.applyUpdateResult;
			const baseSupervisor: DeepPartial<SupervisorUpdateStatus> = supervisorOverride ??
				options.health?.system?.supervisor ?? { supervised: true };
			const nextSupervisor: DeepPartial<SupervisorUpdateStatus> = result?.supervisor
				? { ...baseSupervisor, ...result.supervisor }
				: {
						...baseSupervisor,
						update_state: 'applying'
					};
			supervisorOverride = nextSupervisor;
			applyTriggered = true;
			const channel = protoSupervisorChannel(
				result?.channel ??
					(requestedChannel === ProtoSupervisorUpdateChannel.MAIN ? 'main' : 'release')
			);
			return encodedOk(request.requestId, {
				case: 'applyUpdateResult',
				value: create(ApplyUpdateResultSchema, {
					channel,
					queued: result?.queued ?? true,
					detail: result?.detail ?? 'Update queued with supervisor.',
					supervisor: protoSupervisorStatus(nextSupervisor)
				})
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'getAccessKey'
		) {
			requests.accessKeyReveals += 1;
			accessCredentials = accessCredentials.map((credential) =>
				create(AccessCredentialSchema, { ...credential, initialAccessKeyPending: false })
			);
			return encodedOk(request.requestId, {
				case: 'accessKeyResult',
				value: create(AccessKeyResultSchema, {
					accessKey: options.accessKey ?? '550e8400-e29b-41d4-a716-446655440000',
					rotated: false
				})
			});
		}
		if (
			request.command.case === 'serverCommand' &&
			request.command.value.action.case === 'rotateAccessKey'
		) {
			requests.accessKeyRotations += 1;
			return encodedOk(request.requestId, {
				case: 'accessKeyResult',
				value: create(AccessKeyResultSchema, {
					accessKey: options.rotatedAccessKey ?? '3d813cbb-47fb-4a95-953d-1339b8ff7f54',
					rotated: true
				})
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'getOnboardingDefaults'
		) {
			const defaults = options.onboardingDefaults ?? {
				username_configured: false,
				password_configured: false,
				networks: [{ cidr: '192.168.1.0/24', interface_name: 'test0', preferred: true }]
			};
			return encodedOk(request.requestId, {
				case: 'cameraOnboardingDefaults',
				value: create(CameraOnboardingDefaultsSchema, {
					usernameConfigured: defaults.username_configured,
					passwordConfigured: defaults.password_configured,
					networks: defaults.networks.map((network) =>
						create(CameraDiscoveryNetworkSchema, {
							cidr: network.cidr,
							interfaceName: network.interface_name,
							preferred: network.preferred
						})
					)
				})
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'discover'
		) {
			const discovery = request.command.value.action.value;
			activeDiscoveryId = discovery.discoveryId;
			discoveryComplete = false;
			discoveryCancelled = false;
			requests.discoveryNetworks.push([...discovery.networks]);
			await options.discoveryGate;
			discoveryComplete = !discoveryCancelled;
			return encodedOk(request.requestId, {
				case: 'cameraDiscoveryResult',
				value: protoCameraDiscoveryResult(
					discovery.discoveryId,
					discoveryCancelled
						? (options.discoveryPartialCameras ?? [])
						: (options.discoveredCameras ?? []),
					discoveryComplete,
					discoveryCancelled
				)
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'getDiscovery'
		) {
			requests.discoveryPolls += 1;
			return encodedOk(request.requestId, {
				case: 'cameraDiscoveryResult',
				value: protoCameraDiscoveryResult(
					activeDiscoveryId,
					discoveryComplete
						? (options.discoveredCameras ?? [])
						: (options.discoveryPartialCameras ?? []),
					discoveryComplete,
					discoveryCancelled
				)
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'cancelDiscovery'
		) {
			const discoveryId = request.command.value.action.value.discoveryId;
			requests.discoveryCancelIds.push(discoveryId);
			discoveryCancelled = true;
			return encodedOk(request.requestId, {
				case: 'cameraDiscoveryResult',
				value: protoCameraDiscoveryResult(
					discoveryId,
					options.discoveryPartialCameras ?? [],
					false,
					true
				)
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'getCatalog'
		) {
			return encodedOk(request.requestId, {
				case: 'cameraCatalogInfo',
				value: protoCameraCatalogInfo(options.cameraCatalog ?? defaultCameraCatalog)
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'searchCatalog'
		) {
			const search = request.command.value.action.value;
			requests.catalogSearches.push({ query: search.query, limit: search.limit, ip: search.ip });
			return encodedOk(request.requestId, {
				case: 'cameraCatalogSearchResult',
				value: create(CameraCatalogSearchResultSchema, {
					cameras: (options.cameraCatalogSearchResults ?? []).map((camera) =>
						protoCameraCatalogCamera(cameraCatalogCameraForSearch(camera, search.ip))
					)
				})
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'probeLogin'
		) {
			const sourceId = request.command.value.action.value.sourceId;
			requests.loginProbes.push(sourceId);
			await options.loginProbeGate;
			if (options.accessRole === 'user') {
				return encodedError(
					request.requestId,
					'camera login probe requires administrator access',
					ErrorCode.REJECTED
				);
			}
			if (options.loginProbeError) {
				return encodedError(request.requestId, options.loginProbeError);
			}
			const override = options.loginProbeResult;
			const ok = override?.ok ?? true;
			const method =
				override?.method === 'reolink'
					? CameraLoginProbeMethod.REOLINK
					: override?.method === 'rtsp'
						? CameraLoginProbeMethod.RTSP
						: override?.method === 'unknown'
							? CameraLoginProbeMethod.UNSPECIFIED
							: CameraLoginProbeMethod.ONVIF;
			const failureKind = ok
				? CameraLoginProbeFailureKind.UNSPECIFIED
				: override?.failure_kind === 'auth_failed'
					? CameraLoginProbeFailureKind.AUTH_FAILED
					: override?.failure_kind === 'lockout_or_rate_limited'
						? CameraLoginProbeFailureKind.LOCKOUT_OR_RATE_LIMITED
						: override?.failure_kind === 'timeout'
							? CameraLoginProbeFailureKind.TIMEOUT
							: override?.failure_kind === 'tls_error'
								? CameraLoginProbeFailureKind.TLS_ERROR
								: override?.failure_kind === 'credentials_missing'
									? CameraLoginProbeFailureKind.CREDENTIALS_MISSING
									: CameraLoginProbeFailureKind.UNREACHABLE;
			return encodedOk(request.requestId, {
				case: 'cameraLoginProbeResult',
				value: create(CameraLoginProbeResultSchema, {
					sourceId: override?.source_id ?? sourceId,
					ok,
					method,
					failureKind,
					summary:
						override?.summary ??
						(ok
							? 'Saved ONVIF credentials authenticated successfully.'
							: 'Saved credentials were rejected by the camera.'),
					elapsedMs: BigInt(override?.elapsed_ms ?? 45)
				})
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'probeStreams'
		) {
			const probe = request.command.value.action.value;
			requests.streamProbes.push({ ip: probe.ip, onvifPort: probe.onvifPort ?? null });
			await options.streamProbeGate;
			const mainRtspUrl =
				probe.mainRtspUrl ??
				(options.streamProbeResult?.main_rtsp_url === undefined
					? `rtsp://${probe.ip}:554/onvif-main`
					: options.streamProbeResult.main_rtsp_url);
			const subRtspUrl =
				probe.subRtspUrl ??
				(options.streamProbeResult?.sub_rtsp_url === undefined
					? `rtsp://${probe.ip}:554/onvif-sub`
					: options.streamProbeResult.sub_rtsp_url);
			const result: CameraStreamProbeResult = {
				main_rtsp_url: mainRtspUrl,
				sub_rtsp_url: subRtspUrl,
				onvif_port: options.streamProbeResult?.onvif_port ?? probe.onvifPort ?? 80,
				manufacturer: options.streamProbeResult?.manufacturer ?? 'ONVIF',
				model: options.streamProbeResult?.model ?? null,
				firmware_version: options.streamProbeResult?.firmware_version ?? null,
				serial_number: options.streamProbeResult?.serial_number ?? null,
				hardware_id: options.streamProbeResult?.hardware_id ?? null,
				profiles: options.streamProbeResult?.profiles ?? [],
				streams:
					options.streamProbeResult?.streams ??
					[
						{ stream: 'main' as const, rtspUrl: mainRtspUrl },
						{ stream: 'sub' as const, rtspUrl: subRtspUrl }
					].map(({ stream, rtspUrl }) => ({
						stream,
						verified: rtspUrl !== null,
						codec: rtspUrl === null ? null : 'h264',
						resolution: rtspUrl === null ? null : stream === 'main' ? '1920x1080' : '640x360',
						declared_fps: rtspUrl === null ? null : 25,
						frames_received: rtspUrl === null ? 0 : 1,
						keyframe_received: rtspUrl !== null,
						elapsed_ms: rtspUrl === null ? 0 : 120,
						error: rtspUrl === null ? 'No RTSP endpoint is available for this stream.' : null
					})),
				onvif_error: options.streamProbeResult?.onvif_error ?? null
			};
			return encodedOk(request.requestId, {
				case: 'cameraStreamProbeResult',
				value: create(CameraStreamProbeResultSchema, {
					mainRtspUrl: result.main_rtsp_url ?? undefined,
					subRtspUrl: result.sub_rtsp_url ?? undefined,
					onvifPort: result.onvif_port ?? undefined,
					manufacturer: result.manufacturer ?? undefined,
					model: result.model ?? undefined,
					firmwareVersion: result.firmware_version ?? undefined,
					serialNumber: result.serial_number ?? undefined,
					hardwareId: result.hardware_id ?? undefined,
					profiles: result.profiles.map((profile) =>
						create(HealthProfileSummarySchema, {
							name: profile.name,
							stream: profile.stream,
							encoding: profile.encoding ?? undefined,
							resolution: profile.resolution ?? undefined,
							framerate: profile.framerate ?? undefined,
							bitrateKbps: profile.bitrate_kbps ?? undefined,
							gop: profile.gop ?? undefined,
							h264Profile: profile.h264_profile ?? undefined,
							audio: profile.audio
								? create(HealthAudioProfileSummarySchema, {
										encoding: profile.audio.encoding,
										sampleRate: profile.audio.sample_rate ?? undefined,
										bitrateKbps: profile.audio.bitrate_kbps ?? undefined
									})
								: undefined
						})
					),
					streams: result.streams.map((stream) =>
						create(CameraStreamVerificationSchema, {
							stream: stream.stream,
							verified: stream.verified,
							codec: stream.codec ?? undefined,
							resolution: stream.resolution ?? undefined,
							declaredFps: stream.declared_fps ?? undefined,
							framesReceived: stream.frames_received,
							keyframeReceived: stream.keyframe_received,
							elapsedMs: BigInt(stream.elapsed_ms),
							error: stream.error ?? undefined
						})
					),
					onvifError: result.onvif_error ?? undefined
				})
			});
		}
		if (
			request.command.case === 'runtimeConfigurationCommand' &&
			request.command.value.action.case === 'probeStorage'
		) {
			requests.storageProbePaths.push(request.command.value.action.value.path);
			const probe = options.storageWriteProbe ?? {
				writable: true,
				detail: 'Write, flush, rename, and cleanup succeeded.'
			};
			return encodedOk(request.requestId, {
				case: 'storageWriteProbeResult',
				value: create(StorageWriteProbeResultSchema, probe)
			});
		}
		if (
			request.command.case === 'runtimeConfigurationCommand' &&
			request.command.value.action.case === 'get'
		) {
			if (!options.runtimeConfiguration) {
				throw new Error('runtime configuration result is not configured');
			}
			return encodedOk(request.requestId, {
				case: 'runtimeConfigurationResult',
				value: protoRuntimeResult({
					config: options.runtimeConfiguration,
					restart_required: false
				})
			});
		}
		if (
			request.command.case === 'runtimeConfigurationCommand' &&
			request.command.value.action.case === 'update'
		) {
			const update = runtimeUpdate(request.command.value.action.value);
			requests.runtimeUpdates.push(update);
			await options.runtimeUpdateGate;
			if (options.runtimeUpdateError) {
				return encodedError(request.requestId, options.runtimeUpdateError);
			}
			if (!options.runtimeUpdateResult) throw new Error('runtime update result is not configured');
			return encodedOk(request.requestId, {
				case: 'runtimeConfigurationResult',
				value: protoRuntimeResult(options.runtimeUpdateResult)
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'get'
		) {
			currentCameraSettings = cameraSettingsSequence.shift() ?? currentCameraSettings;
			return encodedOk(request.requestId, {
				case: 'cameraConfigurationResult',
				value: create(CameraConfigurationResultSchema, {
					cameras: currentCameraSettings.map(protoCameraSettings),
					configurationRevision: cameraConfigurationRevision
				})
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'update'
		) {
			const update = request.command.value.action.value;
			requests.cameraUpdates.push({ ip: update.ip, update: cameraUpdate(update) });
			if (options.cameraUpdateConflictRevision) {
				cameraConfigurationRevision = options.cameraUpdateConflictRevision;
				return encodedConfigurationError(
					request.requestId,
					'camera configuration changed after this editor was opened; reload current values before retrying',
					cameraConfigurationRevision
				);
			}
			if (options.cameraUpdateError) {
				return encodedError(request.requestId, options.cameraUpdateError);
			}
			if (!options.cameraUpdateResult) throw new Error('camera update result is not configured');
			cameraConfigurationRevision =
				options.cameraUpdateResult.configuration_revision ?? cameraConfigurationRevision;
			currentCameraSettings = [options.cameraUpdateResult.camera];
			return encodedOk(request.requestId, {
				case: 'cameraConfigurationResult',
				value: create(CameraConfigurationResultSchema, {
					camera: protoCameraSettings(options.cameraUpdateResult.camera),
					restartRequired: options.cameraUpdateResult.restart_required,
					configurationRevision: cameraConfigurationRevision
				})
			});
		}
		if (
			request.command.case === 'cameraConfigurationCommand' &&
			request.command.value.action.case === 'remove'
		) {
			const { ip, expectedConfigurationRevision } = request.command.value.action.value;
			requests.removedCameraIps.push(ip);
			requests.removedCameras.push({
				ip,
				expectedConfigurationRevision: expectedConfigurationRevision ?? ''
			});
			if (pendingCameraRemoveConflictRevision) {
				cameraConfigurationRevision = pendingCameraRemoveConflictRevision;
				pendingCameraRemoveConflictRevision = undefined;
				return encodedConfigurationError(
					request.requestId,
					'camera configuration changed before removal; reload current values before retrying',
					cameraConfigurationRevision
				);
			}
			const nextRemoveError = pendingCameraRemoveErrors.shift();
			if (nextRemoveError) {
				return encodedError(request.requestId, nextRemoveError);
			}
			currentCameras = currentCameras.filter((camera) => camera.ip !== ip && camera.id !== ip);
			currentCameraSettings = currentCameraSettings.filter(
				(camera) => camera.ip !== ip && camera.id !== ip
			);
			return encodedOk(request.requestId, {
				case: 'cameraConfigurationResult',
				value: create(CameraConfigurationResultSchema, {
					removed: true,
					configurationRevision: cameraConfigurationRevision
				})
			});
		}
		if (
			request.command.case === 'storageVolumeCommand' &&
			request.command.value.action.case === 'list'
		) {
			return encodedOk(request.requestId, {
				case: 'storageVolumeResult',
				value: create(StorageVolumeResultSchema, {
					result: { case: 'volumes', value: { runtimeAvailable: false, volumes: [] } }
				})
			});
		}
		if (request.command.case === 'storageVolumeCommand') {
			const action = request.command.value.action;
			if (action.case === 'cancelMetadata') {
				if (action.value.expectedConfigurationRevision !== `metadata-${metadataRevision}`)
					throw new Error('Stale metadata status');
				metadataPending = undefined;
				metadataRevision += 1;
			}
			if (action.case === 'metadata' || action.case === 'cancelMetadata') {
				return encodedOk(request.requestId, {
					case: 'storageVolumeResult',
					value: create(StorageVolumeResultSchema, {
						result: {
							case: 'metadata',
							value: {
								configurationRevision: `metadata-${metadataRevision}`,
								pendingVolumeId: metadataPending,
								restartRequired: !!metadataPending
							}
						}
					})
				});
			}
		}
		if (request.command.case === 'talkbackCommand') {
			requests.talkbackCommands++;
			return encodedError(request.requestId, 'Unexpected microphone request');
		}
		if (request.command.case !== 'cameraControlCommand') {
			throw new Error(`unexpected command ${request.command.case}`);
		}
		const action = request.command.value.action;
		if (action.case === 'playQuickReply' || action.case === 'playChime') {
			requests.doorbellSounds.push({
				action: action.case,
				sourceId: action.value.sourceId,
				assetId: action.value.assetId
			});
			return encodedOk(request.requestId);
		}
		const result: Ok['result'] =
			action.case === 'ptz'
				? (() => {
						const ptzAction = action.value.action;
						if (ptzAction.case === undefined) throw new Error('PTZ action is empty');
						if (
							ptzAction.case !== 'continuous' &&
							ptzAction.case !== 'stop' &&
							ptzAction.case !== 'listPresets' &&
							ptzAction.case !== 'gotoPreset'
						) {
							throw new Error(`unsupported PTZ action ${ptzAction.case}`);
						}
						requests.ptz.push({
							sourceId: action.value.sourceId,
							action: ptzAction.case,
							...(ptzAction.case === 'continuous'
								? {
										pan: ptzAction.value.pan,
										tilt: ptzAction.value.tilt,
										zoom: ptzAction.value.zoom
									}
								: {}),
							...(ptzAction.case === 'gotoPreset' ? { presetId: ptzAction.value.presetId } : {})
						});
						return {
							case: 'ptzResult' as const,
							value: create(PtzResultSchema, {
								sourceId: action.value.sourceId,
								presets:
									ptzAction.case === 'listPresets'
										? (options.ptzPresets ?? []).map((preset) =>
												create(PtzPresetSchema, {
													presetId: preset.id,
													name: preset.name
												})
											)
										: []
							})
						};
					})()
				: action.case === 'getMotionDetection'
					? {
							case: 'motionDetectionResult' as const,
							value: create(MotionDetectionResultSchema, {
								supported: options.motionDetection?.supported ?? false,
								controllable: options.motionDetection?.controllable ?? false,
								enabled: options.motionDetection?.enabled ?? undefined,
								error: options.motionDetection?.error ?? undefined
							})
						}
					: action.case === 'setMotionDetection'
						? (() => {
								requests.motion.push({
									sourceId: action.value.sourceId,
									enabled: action.value.enabled
								});
								return {
									case: 'motionDetectionResult' as const,
									value: create(MotionDetectionResultSchema, {
										supported: true,
										controllable: true,
										enabled: action.value.enabled
									})
								};
							})()
						: action.case === 'setManufacturer'
							? (() => {
									const update = action.value.manufacturer?.value;
									if (!update || update.case === undefined) {
										throw new Error('manufacturer update is empty');
									}
									const manufacturer = update.case === 'set' ? update.value : null;
									requests.manufacturer.push({ sourceId: action.value.sourceId, manufacturer });
									return {
										case: 'cameraManufacturerResult' as const,
										value: create(CameraManufacturerResultSchema, {
											sourceId: action.value.sourceId,
											manufacturer: manufacturer ?? reportedManufacturer
										})
									};
								})()
							: (() => {
									throw new Error(`unexpected camera action ${action.case}`);
								})();
		return encodedOk(request.requestId, result);
	});
	await page.addInitScript(() => {
		type ControlWindow = Window & {
			handleKeepPeekControl(payload: number[]): Promise<number[]>;
			takeKeepPeekData(): Promise<number[][]>;
			takeKeepPeekNotifications(): Promise<number[][]>;
			getKeepPeekCapabilities(): Promise<number[]>;
			closeKeepPeekControl(): void;
			pushKeepPeekCapabilities(payload: number[]): void;
		};
		let activeControlChannel: MockDataChannel | null = null;
		const openControlChannels = new Set<MockDataChannel>();

		class MockDataChannel {
			readyState: RTCDataChannelState = 'connecting';
			binaryType: BinaryType = 'blob';
			onopen: RTCDataChannel['onopen'] = null;
			onclose: RTCDataChannel['onclose'] = null;
			onerror: RTCDataChannel['onerror'] = null;
			onmessage: RTCDataChannel['onmessage'] = null;

			constructor(
				readonly label: string,
				private deliver: (label: string, payload: ArrayBuffer) => void
			) {}

			send(data: string | Blob | ArrayBuffer | ArrayBufferView): void {
				if (this.label !== 'control-channel' || typeof data === 'string' || data instanceof Blob) {
					return;
				}
				const bytes =
					data instanceof ArrayBuffer
						? new Uint8Array(data)
						: new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
				void (window as unknown as ControlWindow)
					.handleKeepPeekControl(Array.from(bytes))
					.then(async (response) => {
						const payload = Uint8Array.from(response).buffer;
						this.receive(payload);
						const messages = await (window as unknown as ControlWindow).takeKeepPeekData();
						for (const message of messages) {
							this.deliver('reliable-data', Uint8Array.from(message).buffer);
						}
						const notifications = await (
							window as unknown as ControlWindow
						).takeKeepPeekNotifications();
						for (const notification of notifications) {
							this.receive(Uint8Array.from(notification).buffer);
						}
					});
			}

			receive(payload: ArrayBuffer): void {
				this.onmessage?.call(
					this as unknown as RTCDataChannel,
					new MessageEvent('message', { data: payload })
				);
			}

			open(): void {
				this.readyState = 'open';
				this.onopen?.call(this as unknown as RTCDataChannel, new Event('open'));
				if (this.label === 'control-channel') {
					openControlChannels.add(this);
					void (window as unknown as ControlWindow).getKeepPeekCapabilities().then((message) => {
						this.receive(Uint8Array.from(message).buffer);
					});
				}
			}

			close(): void {
				openControlChannels.delete(this);
				this.readyState = 'closed';
			}

			remoteClose(): void {
				this.close();
				this.onclose?.call(this as unknown as RTCDataChannel, new Event('close'));
			}
		}

		class MockPeerConnection {
			localDescription: RTCSessionDescriptionInit | null = null;
			iceGatheringState: RTCIceGatheringState = 'complete';
			connectionState: RTCPeerConnectionState = 'new';
			iceConnectionState: RTCIceConnectionState = 'new';
			ontrack: RTCPeerConnection['ontrack'] = null;
			onconnectionstatechange: RTCPeerConnection['onconnectionstatechange'] = null;
			oniceconnectionstatechange: RTCPeerConnection['oniceconnectionstatechange'] = null;
			private channels: MockDataChannel[] = [];
			private transceivers: RTCRtpTransceiver[] = [];

			createDataChannel(label: string): RTCDataChannel {
				const channel = new MockDataChannel(label, (target, payload) => {
					this.channels.find((candidate) => candidate.label === target)?.receive(payload);
				});
				this.channels.push(channel);
				if (label === 'control-channel') activeControlChannel = channel;
				return channel as unknown as RTCDataChannel;
			}

			addTransceiver(): RTCRtpTransceiver {
				const transceiver = {
					mid: null,
					setCodecPreferences() {}
				} as unknown as RTCRtpTransceiver;
				this.transceivers.push(transceiver);
				return transceiver;
			}

			async createOffer(): Promise<RTCSessionDescriptionInit> {
				this.transceivers.forEach((transceiver, index) => {
					(transceiver as unknown as { mid: string }).mid = String(index);
				});
				return { type: 'offer', sdp: 'v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel' };
			}

			async setLocalDescription(description: RTCSessionDescriptionInit): Promise<void> {
				this.localDescription = description;
			}

			async setRemoteDescription(): Promise<void> {
				this.connectionState = 'connected';
				this.iceConnectionState = 'connected';
				for (const channel of this.channels) channel.open();
			}

			close(): void {
				this.connectionState = 'closed';
				for (const channel of this.channels) channel.close();
			}
		}

		Object.defineProperty(window, 'RTCPeerConnection', { value: MockPeerConnection });
		Object.defineProperty(window, 'closeKeepPeekControl', {
			value: () => activeControlChannel?.remoteClose()
		});
		Object.defineProperty(window, 'pushKeepPeekCapabilities', {
			value: (payload: number[]) => {
				for (const channel of openControlChannels) channel.receive(Uint8Array.from(payload).buffer);
			}
		});
		class MockVideoFrame {
			displayWidth = 1;
			displayHeight = 1;
			close(): void {}
		}
		class MockVideoDecoder {
			static async isConfigSupported(config: VideoDecoderConfig) {
				return { supported: true, config };
			}
			state: CodecState = 'unconfigured';
			constructor(
				private readonly callbacks: {
					output(frame: VideoFrame): void;
					error(error: DOMException): void;
				}
			) {}
			configure(): void {
				this.state = 'configured';
			}
			decode(): void {
				queueMicrotask(() => this.callbacks.output(new MockVideoFrame() as unknown as VideoFrame));
			}
			async flush(): Promise<void> {}
			close(): void {
				this.state = 'closed';
			}
		}
		class MockOffscreenCanvas {
			constructor(
				readonly width: number,
				readonly height: number
			) {}
			getContext() {
				return { drawImage() {} };
			}
			async convertToBlob(): Promise<Blob> {
				return new Blob([Uint8Array.from([1])], { type: 'image/jpeg' });
			}
		}
		Object.defineProperty(window, 'VideoDecoder', { value: MockVideoDecoder });
		Object.defineProperty(window, 'OffscreenCanvas', { value: MockOffscreenCanvas });
		Object.defineProperty(navigator, 'sendBeacon', { value: () => true });
	});
	await mockControlHttp(page, options, requests);
	return requests;
}

function mockAuthenticationCommand(
	request: import('../../src/lib/proto/webrtc_pb').Request
): number[] | undefined {
	if (
		request.command.case === 'configurationCommand' &&
		request.command.value.action.case === 'getExternalAuthentication'
	) {
		return encodedConfigurationResult(request.requestId, {
			case: 'externalAuthentication',
			value: create(ExternalAuthenticationConfigurationSchema, {
				configurationRevision: 'fixture-disabled-authentication'
			})
		});
	}
	if (
		request.command.case !== 'serverCommand' ||
		request.command.value.action.case !== 'externalAuthentication'
	)
		return undefined;
	const action = request.command.value.action.value.action;
	if (action.case === 'listIdentities' || action.case === 'listSessions') {
		return encodedOk(request.requestId, {
			case: 'externalAuthenticationResult',
			value: create(ExternalAuthenticationResultSchema, {
				result:
					action.case === 'listIdentities'
						? { case: 'identities', value: create(ExternalIdentityListSchema) }
						: { case: 'sessions', value: create(BrowserSessionListSchema) }
			})
		});
	}
	return encodedError(request.requestId, 'external authentication action is not configured');
}

async function mockControlHttp(
	page: Page,
	options: MockControlPeerOptions,
	requests: ControlRequests
): Promise<void> {
	const bootstrap: BrowserSession = {
		local: options.accessLocal !== false,
		bearer_enabled: Boolean(options.requiredAccessKey),
		methods: [],
		identity:
			options.requiredAccessKey && options.accessLocal === false
				? null
				: {
						id:
							options.accessLocal === false
								? '550e8400-e29b-41d4-a716-446655440001'
								: 'local-administrator',
						display_name: options.accessLocal === false ? 'Remote browser' : 'Local Administrator',
						role: options.accessRole ?? 'administrator'
					},
		csrf_token:
			options.accessLocal === false && !options.requiredAccessKey ? 'playwright-csrf' : null
	};
	await page.route('**/auth/session', (route) => route.fulfill({ json: bootstrap }));
	await page.route('**/create', async (route) => {
		const authorization = route.request().headers().authorization ?? null;
		requests.createAuthorizations.push(authorization);
		if (options.requiredAccessKey && authorization !== `Bearer ${options.requiredAccessKey}`) {
			await route.fulfill({ status: 401 });
			return;
		}
		await route.fulfill({
			json: { session_id: 'playwright-control', answer: { type: 'answer', sdp: 'v=0' } }
		});
	});
	await page.route(
		(url) => url.pathname === '/delete',
		async (route) => {
			await route.fulfill({ status: 204 });
		}
	);
}

function encodedCapabilities(
	cameras: readonly FixtureCamera[],
	storedRanges: readonly StoredRangeFixture[],
	capabilityIds: readonly string[],
	accessRole: ProtoAccessRole,
	accessLocal: boolean
): number[] {
	const envelope = create(ControlEnvelopeSchema, {
		message: {
			case: 'notification',
			value: create(NotificationSchema, {
				event: {
					case: 'initialCapabilities',
					value: create(ServerCapabilitiesSchema, {
						revision: 2n,
						selfSourceSessionId: 'webrtc-client-playwright',
						capabilityIds: [...capabilityIds],
						accessSession: create(AccessSessionSchema, {
							sessionId: 'playwright-control',
							principalId: accessLocal
								? 'local-administrator'
								: '550e8400-e29b-41d4-a716-446655440001',
							displayName: accessLocal ? 'Local Administrator' : 'Remote browser',
							role: accessRole,
							local: accessLocal,
							clientClassification: accessLocal ? 'direct_local' : 'direct_remote',
							createdAtMs: 1_777_000_000_000n,
							lastActivityAtMs: 1_777_000_010_000n,
							absoluteExpiresAtMs: 1_777_086_400_000n
						}),
						cameras: cameras.map((camera) =>
							create(CameraInfoSchema, {
								sourceId: camera.id,
								displayName: camera.name ?? camera.id,
								manufacturer: camera.manufacturer ?? undefined,
								model: camera.model ?? undefined,
								firmwareVersion: camera.firmware_version ?? undefined,
								serialNumber: camera.serial_number ?? undefined,
								hardwareId: camera.hardware_id ?? undefined,
								ip: camera.ip,
								hostname: camera.hostname ?? undefined,
								macAddress: camera.mac_address ?? undefined,
								webUrl: camera.web_url,
								httpPort: camera.ports?.http ?? undefined,
								httpsPort: camera.ports?.https ?? undefined,
								rtspPort: camera.ports?.rtsp ?? undefined,
								onvifPort: camera.ports?.onvif ?? undefined,
								isReolink: camera.is_reolink,
								groupIds: camera.groupIds,
								deviceCapabilities: create(CameraDeviceCapabilitiesSchema, {
									audio: camera.capabilities?.audio ?? false,
									events: camera.capabilities?.events ?? false,
									recording: camera.capabilities?.recording ?? false,
									analytics: camera.capabilities?.analytics ?? false,
									imaging: camera.capabilities?.imaging ?? false,
									twoWayAudio: camera.capabilities?.two_way_audio ?? false,
									...camera.sounds
								}),
								ptz: create(PtzCapabilitySchema, {
									supported: camera.capabilities?.ptz ?? false
								})
							})
						),
						sourceSessions: cameras
							.filter((camera) => camera.profiles.some((profile) => profile.encoding))
							.map((camera) =>
								create(SourceSessionSchema, {
									sourceSessionId: `camera:${camera.id}`,
									sourceId: camera.id,
									displayName: camera.name ?? camera.id,
									audio: capabilityIds.includes('keeppeek.live-audio-timing.v1')
										? {
												variants: camera.profiles.flatMap((profile) =>
													profile.audio
														? [
																{
																	variantId: profile.stream,
																	codec: { name: profile.audio.encoding ?? '' },
																	deliveryTransports: [DeliveryTransport.RTP]
																}
															]
														: []
												)
											}
										: undefined,
									video: create(MediaStreamCapabilitySchema, {
										variants: camera.profiles
											.filter((profile) => profile.encoding)
											.map((profile) =>
												create(MediaVariantCapabilitySchema, {
													variantId: profile.stream,
													qualityRank: profile.quality_rank ?? 0,
													codec: create(CodecDescriptorSchema, {
														name: profile.encoding ?? ''
													}),
													format: create(MediaDataFormatSchema, {
														format: {
															case: 'video',
															value: create(VideoDataFormatSchema, resolution(profile.resolution))
														}
													}),
													deliveryTransports: [DeliveryTransport.RTP],
													nominalBitrateBps: BigInt(profile.bitrate_kbps ?? 0) * 1_000n
												})
											)
									})
								})
							),
						storedMediaSources: cameras.map((camera) => {
							const streamIds = new Set(
								storedRanges
									.filter((range) => range.sourceId === camera.id)
									.map((range) => range.streamId)
							);
							for (const profile of camera.profiles) streamIds.add(profile.stream);
							return create(StoredMediaSourceCapabilitySchema, {
								sourceId: camera.id,
								displayName: camera.name ?? camera.id,
								streams: [...streamIds].map((streamId) =>
									create(StoredMediaStreamCapabilitySchema, {
										streamId,
										contentType: 'video/mp4',
										deliveryChannels: [DataChannelKind.RELIABLE_DATA]
									})
								)
							});
						})
					})
				}
			})
		}
	});
	return Array.from(toBinary(ControlEnvelopeSchema, envelope));
}

function fixtureExportJob(fixture: ExportJobFixture, sha256: string): ExportJob {
	const startMs = fixture.requestedStartMs ?? Date.parse('2026-08-18T06:11:48Z');
	const endMs = fixture.requestedEndMs ?? Date.parse('2026-08-18T06:14:20Z');
	const base = create(ExportJobSchema, {
		jobId: fixture.jobId ?? 'export-fixture',
		sourceId: fixture.sourceId ?? 'front-door',
		streamId: fixture.streamId ?? 'main',
		requestedStartTime: timestampFromDate(new Date(startMs)),
		requestedEndTime: timestampFromDate(new Date(endMs)),
		status: exportJobStatus(fixture.status)
	});
	return applyExportFixture(base, fixture, sha256);
}

function applyExportFixture(base: ExportJob, fixture: ExportJobFixture, sha256: string): ExportJob {
	const status = exportJobStatus(fixture.status);
	return create(ExportJobSchema, {
		...base,
		jobId: fixture.jobId ?? base.jobId,
		sourceId: fixture.sourceId ?? base.sourceId,
		streamId: fixture.streamId ?? base.streamId,
		requestedStartTime:
			fixture.requestedStartMs === undefined
				? base.requestedStartTime
				: timestampFromDate(new Date(fixture.requestedStartMs)),
		requestedEndTime:
			fixture.requestedEndMs === undefined
				? base.requestedEndTime
				: timestampFromDate(new Date(fixture.requestedEndMs)),
		alignedStartTime:
			fixture.alignedStartMs === undefined
				? base.alignedStartTime
				: timestampFromDate(new Date(fixture.alignedStartMs)),
		status,
		progressPerMille:
			fixture.progress === undefined
				? status === ExportJobStatus.READY
					? 1_000
					: base.progressPerMille
				: Math.round(fixture.progress * 1_000),
		bytesWritten:
			fixture.bytesWritten === undefined ? base.bytesWritten : BigInt(fixture.bytesWritten),
		estimatedBytes:
			fixture.estimatedBytes === undefined ? base.estimatedBytes : BigInt(fixture.estimatedBytes),
		fileName:
			fixture.fileName ??
			(status === ExportJobStatus.READY
				? 'front-door_2026-08-18T06-11-48Z_152s.mp4'
				: base.fileName),
		sha256: fixture.sha256 ?? (status === ExportJobStatus.READY ? sha256 : base.sha256),
		expiresAt:
			fixture.expiresAtMs === undefined
				? status === ExportJobStatus.READY
					? timestampFromDate(new Date(Date.now() + 24 * 60 * 60_000))
					: base.expiresAt
				: timestampFromDate(new Date(fixture.expiresAtMs)),
		missingRanges:
			fixture.missingRanges?.map((missing) =>
				create(ExportMissingRangeSchema, {
					startTime: timestampFromDate(new Date(missing.startMs)),
					endTime: timestampFromDate(new Date(missing.endMs))
				})
			) ?? base.missingRanges,
		error: fixture.error ?? base.error,
		retryable: fixture.retryable ?? base.retryable,
		burnInTimestamp: fixture.burnInTimestamp ?? base.burnInTimestamp,
		eventSeed:
			fixture.eventId === undefined
				? base.eventSeed
				: create(EventExportSeedSchema, { eventId: fixture.eventId, revision: 1n })
	});
}

function exportJobStatus(status: ExportJobFixture['status']): ExportJobStatus {
	return status === 'running'
		? ExportJobStatus.RUNNING
		: status === 'partial'
			? ExportJobStatus.PARTIAL
			: status === 'ready'
				? ExportJobStatus.READY
				: status === 'failed'
					? ExportJobStatus.FAILED
					: status === 'cancelled'
						? ExportJobStatus.CANCELLED
						: ExportJobStatus.EXPIRED;
}

function resolution(value: string | null): { width: number; height: number } {
	const [width, height] = value?.split('x').map(Number) ?? [];
	return {
		width: Number.isSafeInteger(width) ? width : 0,
		height: Number.isSafeInteger(height) ? height : 0
	};
}

function protoHealthSnapshot(health: HealthFixture) {
	const totals = health.totals ?? {};
	const system = health.system ?? {};
	const process = system.process ?? {};
	const memory = system.memory ?? {};
	const load = system.load ?? {};
	const storage = health.storage ?? {};
	const demand = storage.demand ?? {};
	const webrtc = health.webrtc ?? {};
	return create(ServerHealthSnapshotSchema, {
		status: health.status ?? 'healthy',
		healthContractVersion: health.health_contract_version ?? 1,
		generatedAtMs: fixtureBigInt(health.generated_at_ms),
		uptimeSeconds: fixtureBigInt(health.uptime_seconds),
		version: health.version ?? 'test',
		totals: create(HealthTotalsSnapshotSchema, {
			configuredCameras: fixtureBigInt(totals.configured_cameras),
			configuredVideoStreams: fixtureBigInt(totals.configured_video_streams),
			ingressFps: totals.ingress_fps ?? 0,
			ingressBitrateBps: fixtureBigInt(totals.ingress_bitrate_bps),
			frames: fixtureBigInt(totals.frames),
			keyframes: fixtureBigInt(totals.keyframes),
			drops: fixtureBigInt(totals.drops),
			errors: fixtureBigInt(totals.errors),
			reconnects: fixtureBigInt(totals.reconnects),
			connectedCameras: fixtureBigInt(totals.connected_cameras),
			freshCameras: fixtureBigInt(totals.fresh_cameras),
			decodableCameras: fixtureBigInt(totals.decodable_cameras),
			recordingRequestedCameras: fixtureBigInt(totals.recording_requested_cameras),
			recordingCameras: fixtureBigInt(totals.recording_cameras),
			unknownCameras: fixtureBigInt(totals.unknown_cameras),
			connectedVideoStreams: fixtureBigInt(totals.connected_video_streams),
			freshVideoStreams: fixtureBigInt(totals.fresh_video_streams),
			decodableVideoStreams: fixtureBigInt(totals.decodable_video_streams),
			recordingRequestedVideoStreams: fixtureBigInt(totals.recording_requested_video_streams),
			recordingVideoStreams: fixtureBigInt(totals.recording_video_streams)
		}),
		system: create(SystemHealthSnapshotSchema, {
			hostName: system.host_name ?? undefined,
			osName: system.os_name ?? undefined,
			osVersion: system.os_version ?? undefined,
			kernelVersion: system.kernel_version ?? undefined,
			architecture: system.architecture ?? 'test',
			systemUptimeSeconds: fixtureBigInt(system.system_uptime_seconds),
			bootTimeSeconds: fixtureBigInt(system.boot_time_seconds),
			logicalCores: fixtureBigInt(system.logical_cores),
			physicalCores: optionalFixtureBigInt(system.physical_cores),
			cpuBrand: system.cpu_brand ?? undefined,
			systemCpuPercent: system.system_cpu_percent ?? 0,
			process: create(ProcessHealthSnapshotSchema, {
				pid: process.pid ?? 0,
				name: process.name ?? undefined,
				executable: process.executable ?? undefined,
				workingDirectory: process.working_directory ?? undefined,
				cpuPercent: process.cpu_percent ?? undefined,
				cpuCapacityPercent: process.cpu_capacity_percent ?? undefined,
				cpuCoreEquivalents: process.cpu_core_equivalents ?? undefined,
				residentMemoryBytes: optionalFixtureBigInt(process.resident_memory_bytes),
				memoryCapacityPercent: process.memory_capacity_percent ?? undefined,
				virtualMemoryBytes: optionalFixtureBigInt(process.virtual_memory_bytes),
				startedAtSeconds: optionalFixtureBigInt(process.started_at_seconds),
				uptimeSeconds: optionalFixtureBigInt(process.uptime_seconds),
				tasks: optionalFixtureBigInt(process.tasks),
				readBytesPerSecond: optionalFixtureBigInt(process.read_bytes_per_second),
				writeBytesPerSecond: optionalFixtureBigInt(process.write_bytes_per_second),
				totalReadBytes: optionalFixtureBigInt(process.total_read_bytes),
				totalWrittenBytes: optionalFixtureBigInt(process.total_written_bytes)
			}),
			memory: create(MemoryHealthSnapshotSchema, {
				totalBytes: fixtureBigInt(memory.total_bytes),
				usedBytes: fixtureBigInt(memory.used_bytes),
				availableBytes: fixtureBigInt(memory.available_bytes),
				totalSwapBytes: fixtureBigInt(memory.total_swap_bytes),
				usedSwapBytes: fixtureBigInt(memory.used_swap_bytes)
			}),
			load: create(LoadHealthSnapshotSchema, {
				oneMinute: load.one_minute ?? 0,
				fiveMinutes: load.five_minutes ?? 0,
				fifteenMinutes: load.fifteen_minutes ?? 0
			}),
			cpus: (system.cpus ?? []).map((cpu) =>
				create(CpuHealthSnapshotSchema, {
					name: cpu.name ?? '',
					usagePercent: cpu.usage_percent ?? 0,
					frequencyMhz: fixtureBigInt(cpu.frequency_mhz)
				})
			),
			networkEgressBps: fixtureBigInt(system.network_egress_bps),
			networks: (system.networks ?? []).map((network) =>
				create(NetworkHealthSnapshotSchema, {
					name: network.name ?? '',
					receivedBytesPerSecond: fixtureBigInt(network.received_bytes_per_second),
					transmittedBytesPerSecond: fixtureBigInt(network.transmitted_bytes_per_second),
					receivedPacketsPerSecond: fixtureBigInt(network.received_packets_per_second),
					transmittedPacketsPerSecond: fixtureBigInt(network.transmitted_packets_per_second),
					receiveErrors: fixtureBigInt(network.receive_errors),
					transmitErrors: fixtureBigInt(network.transmit_errors),
					totalReceivedBytes: fixtureBigInt(network.total_received_bytes),
					totalTransmittedBytes: fixtureBigInt(network.total_transmitted_bytes)
				})
			),
			disks: (system.disks ?? []).map((disk) =>
				create(DiskHealthSnapshotSchema, {
					name: disk.name ?? '',
					kind: disk.kind ?? '',
					fileSystem: disk.file_system ?? '',
					mountPoint: disk.mount_point ?? '',
					totalBytes: fixtureBigInt(disk.total_bytes),
					availableBytes: fixtureBigInt(disk.available_bytes),
					usedBytes: fixtureBigInt(disk.used_bytes),
					removable: disk.removable ?? false,
					storesRecordings: disk.stores_recordings ?? false
				})
			),
			temperatures: (system.temperatures ?? []).map((temperature) =>
				create(TemperatureHealthSnapshotSchema, {
					label: temperature.label ?? '',
					currentCelsius: temperature.current_celsius ?? undefined,
					maxCelsius: temperature.max_celsius ?? undefined,
					criticalCelsius: temperature.critical_celsius ?? undefined
				})
			),
			timezoneName: system.timezone_name ?? undefined,
			timezoneOffsetSeconds: system.timezone_offset_seconds ?? undefined,
			configFilePath: system.config_file_path ?? undefined,
			supervisor: system.supervisor ? protoSupervisorStatus(system.supervisor) : undefined
		}),
		storage: create(StorageHealthSnapshotSchema, {
			mediumTermPath: storage.medium_term_path ?? '',
			longTermPath: storage.long_term_path ?? '',
			pathsAreSame: storage.paths_are_same ?? false,
			shortTermSeconds: fixtureBigInt(storage.short_term_seconds),
			mediumTermSeconds: fixtureBigInt(storage.medium_term_seconds),
			flushIntervalSeconds: fixtureBigInt(storage.flush_interval_seconds),
			writeBufferBytes: fixtureBigInt(storage.write_buffer_bytes),
			longTermMaxBytes: fixtureBigInt(storage.long_term_max_bytes),
			minimumFreeBytes: fixtureBigInt(storage.minimum_free_bytes),
			maximumUsedPercent: storage.maximum_used_percent ?? undefined,
			warningFreeBytes: fixtureBigInt(storage.warning_free_bytes),
			criticalFreeBytes: fixtureBigInt(storage.critical_free_bytes),
			cleanupHysteresisBytes: fixtureBigInt(storage.cleanup_hysteresis_bytes),
			catalogBytes: optionalFixtureBigInt(storage.catalog_bytes),
			catalog: storage.catalog
				? create(CatalogHealthSnapshotSchema, {
						recordingFiles: fixtureBigInt(storage.catalog.recording_files),
						finalizedFiles: fixtureBigInt(storage.catalog.finalized_files),
						activeFiles: fixtureBigInt(storage.catalog.active_files),
						protectedFiles: fixtureBigInt(storage.catalog.protected_files),
						recordingBytes: fixtureBigInt(storage.catalog.recording_bytes),
						fragments: fixtureBigInt(storage.catalog.fragments),
						fragmentBytes: fixtureBigInt(storage.catalog.fragment_bytes),
						events: fixtureBigInt(storage.catalog.events),
						openEvents: fixtureBigInt(storage.catalog.open_events),
						eventThumbnails: fixtureBigInt(storage.catalog.event_thumbnails),
						oldestRecordingAtMs: optionalFixtureBigInt(storage.catalog.oldest_recording_at_ms),
						newestRecordingAtMs: optionalFixtureBigInt(storage.catalog.newest_recording_at_ms)
					})
				: undefined,
			safety: storage.safety
				? create(StorageSafetyHealthSnapshotSchema, {
						pressure: storage.safety.pressure ?? '',
						recordingState: storage.safety.recording_state ?? '',
						totalBytes: optionalFixtureBigInt(storage.safety.total_bytes),
						availableBytes: optionalFixtureBigInt(storage.safety.available_bytes),
						keeppeekBytes: optionalFixtureBigInt(storage.safety.keeppeek_bytes),
						effectiveLimitBytes: optionalFixtureBigInt(storage.safety.effective_limit_bytes),
						cleanupTargetBytes: optionalFixtureBigInt(storage.safety.cleanup_target_bytes),
						warningFreeBytes: fixtureBigInt(storage.safety.warning_free_bytes),
						criticalFreeBytes: fixtureBigInt(storage.safety.critical_free_bytes),
						recoveryFreeBytes: fixtureBigInt(storage.safety.recovery_free_bytes),
						lastEvaluationAtMs: optionalFixtureBigInt(storage.safety.last_evaluation_at_ms),
						lastEvaluationTrigger: storage.safety.last_evaluation_trigger ?? undefined,
						cleanupRunning: storage.safety.cleanup_running ?? false,
						lastCleanupStartedAtMs: optionalFixtureBigInt(
							storage.safety.last_cleanup_started_at_ms
						),
						lastCleanupEndedAtMs: optionalFixtureBigInt(storage.safety.last_cleanup_ended_at_ms),
						lastCleanupFilesRemoved: fixtureBigInt(storage.safety.last_cleanup_files_removed),
						lastCleanupBytesRemoved: fixtureBigInt(storage.safety.last_cleanup_bytes_removed),
						lastCleanupReason: storage.safety.last_cleanup_reason ?? undefined,
						lastFailureAtMs: optionalFixtureBigInt(storage.safety.last_failure_at_ms),
						lastFailure: storage.safety.last_failure ?? undefined,
						lastRecoveredAtMs: optionalFixtureBigInt(storage.safety.last_recovered_at_ms)
					})
				: undefined,
			demand: create(RecordingDemandHealthSnapshotSchema, {
				activeStreams: fixtureBigInt(demand.active_streams),
				totalViewers: fixtureBigInt(demand.total_viewers),
				leasedStreams: fixtureBigInt(demand.leased_streams),
				streams: (demand.streams ?? []).map((stream) =>
					create(RecordingDemandStreamHealthSnapshotSchema, {
						streamId: stream.stream_id ?? '',
						viewers: fixtureBigInt(stream.viewers),
						leaseRemainingMs: optionalFixtureBigInt(stream.lease_remaining_ms)
					})
				)
			})
		}),
		webrtc: create(WebRtcHealthSnapshotSchema, {
			activeSessions: fixtureBigInt(webrtc.active_sessions),
			adaptiveSessions: fixtureBigInt(webrtc.adaptive_sessions),
			multiTrackSessions: fixtureBigInt(webrtc.browser_sessions),
			multiTracks: fixtureBigInt(webrtc.browser_tracks),
			fixedSessions: fixtureBigInt(webrtc.fixed_sessions),
			activeMain: fixtureBigInt(webrtc.active_main),
			activeSub: fixtureBigInt(webrtc.active_sub),
			requestedAuto: fixtureBigInt(webrtc.requested_auto),
			requestedHigh: fixtureBigInt(webrtc.requested_high),
			requestedLow: fixtureBigInt(webrtc.requested_low),
			estimatedBitrateMinBps: optionalFixtureBigInt(webrtc.estimated_bitrate_min_bps),
			estimatedBitrateAvgBps: optionalFixtureBigInt(webrtc.estimated_bitrate_avg_bps),
			estimatedBitrateMaxBps: optionalFixtureBigInt(webrtc.estimated_bitrate_max_bps),
			sourceBitrateBps: fixtureBigInt(webrtc.source_bitrate_bps),
			publishedFrames: fixtureBigInt(webrtc.published_frames),
			publishedBytes: fixtureBigInt(webrtc.published_bytes),
			deliveredFrames: fixtureBigInt(webrtc.delivered_frames),
			writtenFrames: fixtureBigInt(webrtc.written_frames),
			queueCapacity: fixtureBigInt(webrtc.queue_capacity),
			queuedFrames: fixtureBigInt(webrtc.queued_frames),
			queueDepthMax: fixtureBigInt(webrtc.queue_depth_max),
			queueHighWater: fixtureBigInt(webrtc.queue_high_water),
			queueDrops: fixtureBigInt(webrtc.queue_drops),
			queueDiscardedFrames: fixtureBigInt(webrtc.queue_discarded_frames),
			queueRecoveryDrops: fixtureBigInt(webrtc.queue_recovery_drops),
			sessionQueues: (webrtc.session_queues ?? []).map((queue) =>
				create(WebRtcSessionQueueHealthSnapshotSchema, {
					sessionId: fixtureBigInt(queue.session_id),
					trackId: queue.track_id ?? undefined,
					cameraIp: queue.camera_ip ?? '',
					stream: queue.stream ?? 'main',
					depth: fixtureBigInt(queue.depth),
					highWater: fixtureBigInt(queue.high_water),
					writtenFrames: fixtureBigInt(queue.written_frames),
					fullDrops: fixtureBigInt(queue.full_drops),
					discardedFrames: fixtureBigInt(queue.discarded_frames),
					recoveryDrops: fixtureBigInt(queue.recovery_drops)
				})
			),
			sources: (webrtc.sources ?? []).map((source) =>
				create(WebRtcSourceHealthSnapshotSchema, {
					cameraIp: source.camera_ip ?? '',
					stream: source.stream ?? 'main',
					subscribers: fixtureBigInt(source.subscribers),
					bitrateBps: optionalFixtureBigInt(source.bitrate_bps),
					hasKeyframe: source.has_keyframe ?? false,
					keyframeAgeMs: optionalFixtureBigInt(source.keyframe_age_ms),
					liveAudio: source.live_audio
						? create(LiveAudioTimingSchema, {
								configuredOffsetMs: source.live_audio.configured_offset_ms,
								appliedOffsetMs: source.live_audio.applied_offset_ms,
								preview: source.live_audio.preview,
								heldAudioBytes: source.live_audio.held_audio_bytes,
								heldVideoBytes: source.live_audio.held_video_bytes,
								heldVideoFrames: source.live_audio.held_video_frames,
								capacityDrops: fixtureBigInt(source.live_audio.capacity_drops),
								expiredDrops: fixtureBigInt(source.live_audio.expired_drops)
							})
						: undefined
				})
			)
		}),
		cameras: (health.cameras ?? []).map((camera) =>
			create(CameraHealthSnapshotSchema, {
				preRecording: camera.pre_recording
					? create(PreRecordingDiagnosticsSchema, {
							enabled: camera.pre_recording.enabled,
							active: camera.pre_recording.active,
							selectedStream:
								camera.pre_recording.selected_stream === 'sub'
									? ProtoEventRecordingStream.SUB
									: ProtoEventRecordingStream.MAIN,
							requestedMs: fixtureBigInt(camera.pre_recording.requested_ms),
							availableMs: fixtureBigInt(camera.pre_recording.available_ms),
							retainedBytes: fixtureBigInt(camera.pre_recording.retained_bytes),
							reason:
								PreRecordingReason[
									(camera.pre_recording.reason ?? 'unspecified')
										.toUpperCase()
										.replaceAll(' ', '_') as keyof typeof PreRecordingReason
								]
						})
					: undefined,
				id: camera.id ?? '',
				ip: camera.ip ?? '',
				name: camera.name ?? camera.id ?? '',
				manufacturer: camera.manufacturer ?? undefined,
				model: camera.model ?? undefined,
				firmwareVersion: camera.firmware_version ?? undefined,
				backend: camera.backend ?? '',
				transport: camera.transport ?? '',
				state: camera.state ?? 'starting',
				reason: camera.reason ?? '',
				reasonCodes: camera.reason_codes ?? [],
				detail: camera.detail ?? '',
				dimensions: camera.dimensions
					? create(CameraHealthDimensionsSnapshotSchema, {
							configured: camera.dimensions.configured ?? false,
							expected: camera.dimensions.expected ?? false,
							configuredVideoStreams: fixtureBigInt(camera.dimensions.configured_video_streams),
							connectedVideoStreams: optionalFixtureBigInt(
								camera.dimensions.connected_video_streams
							),
							reportingVideoStreams: fixtureBigInt(camera.dimensions.reporting_video_streams),
							freshVideoStreams: fixtureBigInt(camera.dimensions.fresh_video_streams),
							decodableVideoStreams: fixtureBigInt(camera.dimensions.decodable_video_streams),
							configuredVideoStreamIds: camera.dimensions.configured_video_stream_ids ?? [],
							connectedVideoStreamIds: camera.dimensions.connected_video_stream_ids ?? [],
							connectedVideoStreamIdsKnown:
								camera.dimensions.connected_video_stream_ids !== null &&
								camera.dimensions.connected_video_stream_ids !== undefined,
							reportingVideoStreamIds: camera.dimensions.reporting_video_stream_ids ?? [],
							freshVideoStreamIds: camera.dimensions.fresh_video_stream_ids ?? [],
							decodableVideoStreamIds: camera.dimensions.decodable_video_stream_ids ?? [],
							transportConnected: camera.dimensions.transport_connected ?? undefined,
							latestReportAtMs: optionalFixtureBigInt(camera.dimensions.latest_report_at_ms),
							reportAgeMs: optionalFixtureBigInt(camera.dimensions.report_age_ms),
							framesFresh: camera.dimensions.frames_fresh ?? undefined,
							decodable: camera.dimensions.decodable ?? undefined,
							recentReconnects: fixtureBigInt(camera.dimensions.recent_reconnects),
							recentDrops: fixtureBigInt(camera.dimensions.recent_drops),
							recentErrors: fixtureBigInt(camera.dimensions.recent_errors),
							recordingRequested: camera.dimensions.recording_requested ?? false,
							recordingVideoStreams: fixtureBigInt(camera.dimensions.recording_video_streams),
							recordingStreamsProgressing: fixtureBigInt(
								camera.dimensions.recording_streams_progressing
							),
							recordingVideoStreamIds: camera.dimensions.recording_video_stream_ids ?? [],
							recordingProgressingStreamIds:
								camera.dimensions.recording_progressing_stream_ids ?? [],
							recordingProgressing: camera.dimensions.recording_progressing ?? undefined,
							recordingProgressAgeMs: optionalFixtureBigInt(
								camera.dimensions.recording_progress_age_ms
							),
							sessionDurationMs: optionalFixtureBigInt(camera.dimensions.session_duration_ms),
							recordedMainDurationMs: fixtureBigInt(camera.dimensions.recorded_main_duration_ms),
							recordedSubDurationMs: fixtureBigInt(camera.dimensions.recorded_sub_duration_ms),
							recordedTotalDurationMs: fixtureBigInt(camera.dimensions.recorded_total_duration_ms),
							batteryConfigured: camera.dimensions.battery_configured ?? false,
							batteryRegistered: camera.dimensions.battery_registered ?? undefined,
							batteryLastSeenAgeMs: optionalFixtureBigInt(
								camera.dimensions.battery_last_seen_age_ms
							),
							batteryWakePendingAgeMs: optionalFixtureBigInt(
								camera.dimensions.battery_wake_pending_age_ms
							),
							batterySleeping: camera.dimensions.battery_sleeping ?? undefined
						})
					: undefined,
				lifecycle: camera.lifecycle ?? undefined,
				lastError: camera.last_error ?? undefined,
				configuredProfiles: (camera.configured_profiles ?? []).map((profile) =>
					create(HealthProfileSummarySchema, {
						name: profile.name ?? '',
						stream: profile.stream ?? 'main',
						encoding: profile.encoding ?? undefined,
						resolution: profile.resolution ?? undefined,
						framerate: profile.framerate ?? undefined,
						bitrateKbps: profile.bitrate_kbps ?? undefined,
						gop: profile.gop ?? undefined,
						h264Profile: profile.h264_profile ?? undefined,
						audio: profile.audio
							? create(HealthAudioProfileSummarySchema, {
									encoding: profile.audio.encoding ?? '',
									sampleRate: profile.audio.sample_rate ?? undefined,
									bitrateKbps: profile.audio.bitrate_kbps ?? undefined
								})
							: undefined
					})
				),
				streams: (camera.streams ?? []).map((stream) =>
					create(StreamHealthSnapshotSchema, {
						type: stream.type ?? '',
						codec: stream.codec,
						resolution: stream.resolution,
						fps: stream.fps,
						expectedFps: stream.expected_fps,
						kfFps: stream.kf_fps,
						kbps: stream.kbps,
						maxFrameKb: stream.max_frame_kb,
						gapMinMs: stream.gap_min_ms,
						gapAvgMs: stream.gap_avg_ms,
						gapMaxMs: stream.gap_max_ms,
						jitterSamples: optionalFixtureBigInt(stream.jitter_samples),
						jitterP50Ms: stream.jitter_p50_ms,
						jitterP99Ms: stream.jitter_p99_ms,
						frames: optionalFixtureBigInt(stream.frames),
						bytes: optionalFixtureBigInt(stream.bytes),
						keyframes: optionalFixtureBigInt(stream.keyframes),
						reconnects: optionalFixtureBigInt(stream.reconnects),
						drops: optionalFixtureBigInt(stream.drops),
						errors: optionalFixtureBigInt(stream.errors),
						updatedAtMs: fixtureBigInt(stream.updated_at_ms),
						reportAgeMs: fixtureBigInt(stream.report_age_ms),
						frameUpdatedAtMs: optionalFixtureBigInt(stream.frame_updated_at_ms),
						frameAgeMs: optionalFixtureBigInt(stream.frame_age_ms),
						keyframeUpdatedAtMs: optionalFixtureBigInt(stream.keyframe_updated_at_ms),
						keyframeAgeMs: optionalFixtureBigInt(stream.keyframe_age_ms),
						recentReconnects: fixtureBigInt(stream.recent_reconnects),
						recentDrops: fixtureBigInt(stream.recent_drops),
						recentErrors: fixtureBigInt(stream.recent_errors),
						state: stream.state ?? '',
						reason: stream.reason ?? '',
						reasonCodes: stream.reason_codes ?? [],
						detail: stream.detail ?? '',
						dimensions: stream.dimensions
							? create(StreamHealthDimensionsSnapshotSchema, {
									expected: stream.dimensions.expected ?? false,
									transportConnected: stream.dimensions.transport_connected ?? undefined,
									reportFresh: stream.dimensions.report_fresh ?? false,
									reportFreshnessThresholdMs: fixtureBigInt(
										stream.dimensions.report_freshness_threshold_ms
									),
									framesFresh: stream.dimensions.frames_fresh ?? false,
									frameFreshnessThresholdMs: fixtureBigInt(
										stream.dimensions.frame_freshness_threshold_ms
									),
									decodable: stream.dimensions.decodable ?? false,
									keyframeFreshnessThresholdMs: fixtureBigInt(
										stream.dimensions.keyframe_freshness_threshold_ms
									),
									recentReconnects: fixtureBigInt(stream.dimensions.recent_reconnects),
									recentDrops: fixtureBigInt(stream.dimensions.recent_drops),
									recentErrors: fixtureBigInt(stream.dimensions.recent_errors),
									recordingRequested: stream.dimensions.recording_requested ?? false,
									recordingProgressing: stream.dimensions.recording_progressing ?? undefined,
									recordingProgressAgeMs: optionalFixtureBigInt(
										stream.dimensions.recording_progress_age_ms
									),
									sessionDurationMs: fixtureBigInt(stream.dimensions.session_duration_ms),
									recordedDurationMs: fixtureBigInt(stream.dimensions.recorded_duration_ms)
								})
							: undefined
					})
				)
			})
		),
		issues: (health.issues ?? []).map((issue) =>
			create(HealthIssueSnapshotSchema, {
				severity: issue.severity ?? 'info',
				scope: issue.scope ?? '',
				message: issue.message ?? ''
			})
		)
	});
}

function protoSupervisorChannel(
	channel: SupervisorUpdateChannel | null | undefined
): ProtoSupervisorUpdateChannel {
	switch (channel) {
		case 'release':
			return ProtoSupervisorUpdateChannel.RELEASE;
		case 'main':
			return ProtoSupervisorUpdateChannel.MAIN;
		case 'local':
			return ProtoSupervisorUpdateChannel.LOCAL;
		default:
			return ProtoSupervisorUpdateChannel.UNSPECIFIED;
	}
}

function protoSupervisorMode(mode: SupervisorUpdateMode | undefined): ProtoSupervisorUpdateMode {
	if (mode === 'auto') return ProtoSupervisorUpdateMode.AUTO;
	if (mode === 'manual') return ProtoSupervisorUpdateMode.MANUAL;
	return ProtoSupervisorUpdateMode.NOTIFY;
}

function protoSupervisorUpdateState(
	state: SupervisorUpdateState | undefined
): ProtoSupervisorUpdateState {
	switch (state) {
		case 'checking':
			return ProtoSupervisorUpdateState.CHECKING;
		case 'downloading':
			return ProtoSupervisorUpdateState.DOWNLOADING;
		case 'staged':
			return ProtoSupervisorUpdateState.STAGED;
		case 'applying':
			return ProtoSupervisorUpdateState.APPLYING;
		case 'error':
			return ProtoSupervisorUpdateState.ERROR;
		case 'idle':
			return ProtoSupervisorUpdateState.IDLE;
		default:
			return ProtoSupervisorUpdateState.UNSPECIFIED;
	}
}

function protoSupervisorStatus(status: DeepPartial<SupervisorUpdateStatus>) {
	return create(SupervisorStatusSnapshotSchema, {
		supervised: status.supervised ?? false,
		activeChannel: protoSupervisorChannel(status.active_channel),
		configuredChannel: protoSupervisorChannel(status.configured_channel),
		updateMode: protoSupervisorMode(status.update_mode),
		updateCheckSupported: status.update_check_supported ?? false,
		updateCheckUnavailableReason: status.update_check_unavailable_reason ?? undefined,
		runningSlot: status.running_slot ?? undefined,
		runningVersion: status.running_version ?? undefined,
		pendingSlot: status.pending_slot ?? undefined,
		pendingVersion: status.pending_version ?? undefined,
		lastCheckedUnixMs: optionalFixtureBigInt(status.last_checked_unix_ms),
		allowLocal: status.allow_local ?? false,
		statusDetail: status.status_detail ?? undefined,
		buildCommitSha: status.build_commit_sha ?? undefined,
		buildSeq: optionalFixtureBigInt(status.build_seq),
		buildChannel: status.build_channel ?? undefined,
		supervisorVersion: status.supervisor_version ?? undefined,
		runnerProtocolVersion: status.runner_protocol_version ?? 0,
		upToDate: status.up_to_date ?? undefined,
		updateAvailable: status.update_available ?? undefined,
		remoteTag: status.remote_tag ?? undefined,
		remoteVersion: status.remote_version ?? undefined,
		remoteBuildSeq: optionalFixtureBigInt(status.remote_build_seq),
		remoteCommitSha: status.remote_commit_sha ?? undefined,
		requiresFreshInstall: status.requires_fresh_install ?? false,
		breakingRunnerReason: status.breaking_runner_reason ?? undefined,
		installerUrl: status.installer_url ?? undefined,
		updateState: protoSupervisorUpdateState(status.update_state),
		lastUpdateError: status.last_update_error ?? undefined
	});
}

function fixtureBigInt(value: number | undefined): bigint {
	return BigInt(Math.max(0, Math.trunc(value ?? 0)));
}

function optionalFixtureBigInt(value: number | null | undefined): bigint | undefined {
	return value === null || value === undefined ? undefined : fixtureBigInt(value);
}

function timestampFromProto(timestamp: import('@bufbuild/protobuf/wkt').Timestamp): number {
	return Number(timestamp.seconds) * 1_000 + Math.trunc(timestamp.nanos / 1_000_000);
}

function protoEvent(fixture: StoredEventFixture) {
	const event = fixture.event;
	return create(EventSchema, {
		eventId: event.id,
		revision: 1n,
		sourceId: fixture.sourceId,
		mediaKind: MediaKind.VIDEO,
		origin: event.source === 'keeppeek' ? EventOrigin.KEEPPEEK : EventOrigin.CAMERA,
		eventType: event.kind,
		startTime: timestampFromDate(new Date(event.start_time_ms)),
		endTime:
			event.end_time_ms === null ? undefined : timestampFromDate(new Date(event.end_time_ms)),
		confidence: event.confidence ?? undefined,
		boundingBox: event.bbox
			? create(EventBoundingBoxSchema, {
					x: event.bbox[0],
					y: event.bbox[1],
					width: event.bbox[2],
					height: event.bbox[3]
				})
			: undefined,
		zone: event.zone ?? undefined,
		text: event.text ?? undefined,
		attachments:
			fixture.thumbnail || fixture.thumbnailDescriptorOnly
				? [
						create(EventAttachmentDescriptorSchema, {
							attachmentId: 'thumbnail',
							attachmentType: 'thumbnail',
							contentType: 'image/jpeg',
							byteLen: BigInt(fixture.thumbnail?.byteLength ?? 1),
							ordinal: 0,
							timestamp: timestampFromDate(new Date(event.start_time_ms))
						})
					]
				: []
	});
}

function cameraUpdate(
	update: import('../../src/lib/proto/webrtc_pb').UpdateCameraConfiguration
): CameraSettingsUpdate {
	const result: CameraSettingsUpdate = {};
	result.expected_configuration_revision = update.expectedConfigurationRevision;
	if (update.recordedAudio !== undefined) {
		result.recorded_audio = recordedAudioSettings(update.recordedAudio);
	}
	if (update.liveAudio !== undefined) {
		result.live_audio = recordedAudioSettings(update.liveAudio);
	}
	applyStringPatch(result, 'display_name', update.displayName);
	applyStringPatch(result, 'manufacturer', update.manufacturer);
	if (update.username !== undefined) result.username = update.username;
	if (update.password !== undefined) result.password = update.password;
	applyNumberPatch(result, 'onvif_port', update.onvifPort);
	applyNumberPatch(result, 'http_port', update.httpPort);
	applyStringPatch(result, 'main_rtsp_url', update.mainRtspUrl);
	applyStringPatch(result, 'sub_rtsp_url', update.subRtspUrl);
	applyStringPatch(result, 'uid', update.uid);
	if (update.backend !== undefined) {
		result.backend =
			update.backend === ProtoCameraBackend.RETINA
				? 'retina'
				: update.backend === ProtoCameraBackend.REO_PROTO
					? 'reo-proto'
					: 'auto';
	}
	if (update.transport !== undefined) {
		result.transport = update.transport === ProtoCameraTransport.UDP ? 'udp' : 'tcp';
	}
	if (update.recordGenericMotionEvents !== undefined) {
		result.record_generic_motion_events = update.recordGenericMotionEvents;
	}
	if (update.recordingMode !== undefined) {
		result.recording_mode =
			update.recordingMode === ProtoCameraRecordingMode.OFF
				? 'off'
				: update.recordingMode === ProtoCameraRecordingMode.SUB
					? 'sub'
					: update.recordingMode === ProtoCameraRecordingMode.MAIN
						? 'main'
						: update.recordingMode === ProtoCameraRecordingMode.BOTH
							? 'both'
							: update.recordingMode === ProtoCameraRecordingMode.EVENT_ONLY
								? 'event-only'
								: 'event-boost';
	}
	if (update.eventPreRecordingDurationSecs !== undefined)
		result.event_pre_recording_duration_secs = update.eventPreRecordingDurationSecs;
	if (update.eventRecordingStream !== undefined)
		result.event_recording_stream =
			update.eventRecordingStream === ProtoEventRecordingStream.SUB ? 'sub' : 'main';
	if (update.eventRecordingDurationSecs !== undefined) {
		result.event_recording_duration_secs = update.eventRecordingDurationSecs;
	}
	return result;
}

function applyStringPatch(
	result: CameraSettingsUpdate,
	key: 'display_name' | 'manufacturer' | 'main_rtsp_url' | 'sub_rtsp_url' | 'uid',
	update: import('../../src/lib/proto/webrtc_pb').OptionalStringUpdate | undefined
): void {
	if (!update || update.value.case === undefined) return;
	result[key] = update.value.case === 'set' ? update.value.value : null;
}

function applyNumberPatch(
	result: CameraSettingsUpdate,
	key: 'onvif_port' | 'http_port',
	update: import('../../src/lib/proto/webrtc_pb').OptionalUint32Update | undefined
): void {
	if (!update || update.value.case === undefined) return;
	result[key] = update.value.case === 'set' ? update.value.value : null;
}

function protoCameraSettings(camera: CameraSettings) {
	return create(CameraSettingsSchema, {
		id: camera.id,
		ip: camera.ip,
		displayName: camera.display_name ?? undefined,
		manufacturerOverride: camera.manufacturer_override ?? undefined,
		usernameConfigured: camera.username_configured,
		passwordConfigured: camera.password_configured,
		onvifPort: camera.onvif_port ?? undefined,
		httpPort: camera.http_port ?? undefined,
		mainRtspUrl: camera.main_rtsp_url ?? undefined,
		subRtspUrl: camera.sub_rtsp_url ?? undefined,
		uidConfigured: camera.uid_configured,
		backend:
			camera.backend === 'retina'
				? ProtoCameraBackend.RETINA
				: camera.backend === 'reo-proto'
					? ProtoCameraBackend.REO_PROTO
					: ProtoCameraBackend.AUTO,
		transport: camera.transport === 'udp' ? ProtoCameraTransport.UDP : ProtoCameraTransport.TCP,
		recordGenericMotionEvents: camera.record_generic_motion_events,
		recordingMode:
			camera.recording_mode === 'off'
				? ProtoCameraRecordingMode.OFF
				: camera.recording_mode === 'sub'
					? ProtoCameraRecordingMode.SUB
					: camera.recording_mode === 'main'
						? ProtoCameraRecordingMode.MAIN
						: camera.recording_mode === 'both'
							? ProtoCameraRecordingMode.BOTH
							: camera.recording_mode === 'event-only'
								? ProtoCameraRecordingMode.EVENT_ONLY
								: ProtoCameraRecordingMode.EVENT_BOOST,
		eventRecordingDurationSecs: camera.event_recording_duration_secs,
		eventPreRecordingDurationSecs: camera.event_pre_recording_duration_secs ?? 0,
		eventRecordingStream:
			camera.event_recording_stream === 'sub'
				? ProtoEventRecordingStream.SUB
				: ProtoEventRecordingStream.MAIN,
		health: camera.health ?? undefined,
		model: camera.model ?? undefined,
		recordedAudio: protoRecordedAudioSettings(camera.recorded_audio),
		liveAudio: protoLiveAudioSettings(camera.live_audio)
	});
}

function protoConfigurationSnapshot(snapshot: ConfigurationSnapshot) {
	return create(ConfigurationSnapshotSchema, {
		contractVersion: snapshot.contract_version,
		configurationRevision: snapshot.configuration_revision,
		totalCameraCount: snapshot.cameras.length,
		defaults: create(CameraDefaultValuesSchema, {
			usernameConfigured: snapshot.defaults.username_configured,
			passwordConfigured: snapshot.defaults.password_configured,
			configuredBackend:
				snapshot.defaults.configured_backend === null
					? undefined
					: protoCameraBackend(snapshot.defaults.configured_backend),
			effectiveBackend: protoCameraBackend(snapshot.defaults.effective_backend),
			configuredTransport:
				snapshot.defaults.configured_transport === null
					? undefined
					: protoCameraTransport(snapshot.defaults.configured_transport),
			effectiveTransport: protoCameraTransport(snapshot.defaults.effective_transport),
			configuredRecordGenericMotionEvents:
				snapshot.defaults.configured_record_generic_motion_events ?? undefined,
			effectiveRecordGenericMotionEvents: snapshot.defaults.effective_record_generic_motion_events,
			configuredRecordingMode:
				snapshot.defaults.configured_recording_mode === null
					? undefined
					: protoCameraRecordingMode(snapshot.defaults.configured_recording_mode),
			effectiveRecordingMode: protoCameraRecordingMode(snapshot.defaults.effective_recording_mode),
			configuredEventRecordingDurationSecs:
				snapshot.defaults.configured_event_recording_duration_secs ?? undefined,
			effectiveEventRecordingDurationSecs: snapshot.defaults.effective_event_recording_duration_secs
		}),
		cameras: snapshot.cameras.map((entry) =>
			create(CameraEffectiveConfigurationSchema, {
				camera: protoCameraSettings(entry.camera),
				groupIds: entry.group_ids,
				username: create(EffectiveSecretValueSchema, {
					defaultConfigured: entry.username.default_configured,
					overrideConfigured: entry.username.override_configured,
					effectiveConfigured: entry.username.effective_configured,
					source: protoConfigurationSource(entry.username.source),
					runtimeApplied: entry.username.runtime_applied,
					warning: entry.username.warning ?? undefined
				}),
				password: create(EffectiveSecretValueSchema, {
					defaultConfigured: entry.password.default_configured,
					overrideConfigured: entry.password.override_configured,
					effectiveConfigured: entry.password.effective_configured,
					source: protoConfigurationSource(entry.password.source),
					runtimeApplied: entry.password.runtime_applied,
					warning: entry.password.warning ?? undefined
				}),
				backend: create(EffectiveCameraBackendValueSchema, {
					configuredDefault:
						entry.backend.configured_default === null
							? undefined
							: protoCameraBackend(entry.backend.configured_default),
					cameraOverride:
						entry.backend.camera_override === null
							? undefined
							: protoCameraBackend(entry.backend.camera_override),
					effective: protoCameraBackend(entry.backend.effective),
					source: protoConfigurationSource(entry.backend.source),
					runtimeApplied: entry.backend.runtime_applied,
					warning: entry.backend.warning ?? undefined
				}),
				transport: create(EffectiveCameraTransportValueSchema, {
					configuredDefault:
						entry.transport.configured_default === null
							? undefined
							: protoCameraTransport(entry.transport.configured_default),
					cameraOverride:
						entry.transport.camera_override === null
							? undefined
							: protoCameraTransport(entry.transport.camera_override),
					effective: protoCameraTransport(entry.transport.effective),
					source: protoConfigurationSource(entry.transport.source),
					runtimeApplied: entry.transport.runtime_applied,
					warning: entry.transport.warning ?? undefined
				}),
				recordGenericMotionEvents: create(EffectiveBoolValueSchema, {
					configuredDefault: entry.record_generic_motion_events.configured_default ?? undefined,
					cameraOverride: entry.record_generic_motion_events.camera_override ?? undefined,
					effective: entry.record_generic_motion_events.effective,
					source: protoConfigurationSource(entry.record_generic_motion_events.source),
					runtimeApplied: entry.record_generic_motion_events.runtime_applied,
					warning: entry.record_generic_motion_events.warning ?? undefined
				}),
				recordingMode: create(EffectiveCameraRecordingModeValueSchema, {
					configuredDefault:
						entry.recording_mode.configured_default === null
							? undefined
							: protoCameraRecordingMode(entry.recording_mode.configured_default),
					cameraOverride:
						entry.recording_mode.camera_override === null
							? undefined
							: protoCameraRecordingMode(entry.recording_mode.camera_override),
					effective: protoCameraRecordingMode(entry.recording_mode.effective),
					source: protoConfigurationSource(entry.recording_mode.source),
					runtimeApplied: entry.recording_mode.runtime_applied,
					warning: entry.recording_mode.warning ?? undefined
				}),
				eventRecordingDurationSecs: create(EffectiveUint32ValueSchema, {
					configuredDefault: entry.event_recording_duration_secs.configured_default ?? undefined,
					cameraOverride: entry.event_recording_duration_secs.camera_override ?? undefined,
					effective: entry.event_recording_duration_secs.effective,
					source: protoConfigurationSource(entry.event_recording_duration_secs.source),
					runtimeApplied: entry.event_recording_duration_secs.runtime_applied,
					warning: entry.event_recording_duration_secs.warning ?? undefined
				})
			})
		),
		templates: snapshot.templates.map(protoConfigurationTemplate),
		limits: create(ConfigurationLimitsSchema, {
			maximumTemplates: snapshot.limits.maximum_templates,
			maximumTemplateNameBytes: snapshot.limits.maximum_template_name_bytes,
			maximumTemplateDescriptionBytes: snapshot.limits.maximum_template_description_bytes,
			maximumPlanTargets: snapshot.limits.maximum_plan_targets,
			maximumImportBytes: snapshot.limits.maximum_import_bytes
		}),
		domains: snapshot.domains.map((domain) =>
			create(ConfigurationDomainSchema, {
				domainId: domain.domain_id,
				label: domain.label,
				ownerPath: domain.owner_path,
				capabilityId: domain.capability_id,
				readable: domain.readable,
				mutable: domain.mutable,
				unavailableReason: domain.unavailable_reason ?? undefined
			})
		)
	});
}

function protoConfigurationTemplate(template: ConfigurationTemplate) {
	return create(ConfigurationTemplateSchema, {
		templateId: template.template_id,
		version: BigInt(template.version),
		name: template.name,
		description: template.description,
		values: create(CameraTemplateValuesSchema, {
			usernameSecretReference: template.values.username_secret_reference,
			passwordSecretReference: template.values.password_secret_reference,
			onvifPort: template.values.onvif_port,
			httpPort: template.values.http_port,
			backend:
				template.values.backend === undefined
					? undefined
					: protoCameraBackend(template.values.backend),
			transport:
				template.values.transport === undefined
					? undefined
					: protoCameraTransport(template.values.transport),
			recordGenericMotionEvents: template.values.record_generic_motion_events,
			recordingMode:
				template.values.recording_mode === undefined
					? undefined
					: protoCameraRecordingMode(template.values.recording_mode),
			eventRecordingDurationSecs: template.values.event_recording_duration_secs,
			eventPreRecordingDurationSecs: template.values.event_pre_recording_duration_secs,
			eventRecordingStream:
				template.values.event_recording_stream === undefined
					? undefined
					: template.values.event_recording_stream === 'sub'
						? ProtoEventRecordingStream.SUB
						: ProtoEventRecordingStream.MAIN
		}),
		createdAtMs: BigInt(template.created_at_ms),
		updatedAtMs: BigInt(template.updated_at_ms)
	});
}

function protoConfigurationPlan(plan: ConfigurationPlan) {
	return create(ConfigurationPlanSchema, {
		planId: plan.plan_id,
		configurationRevision: plan.configuration_revision,
		expiresAtMs: BigInt(plan.expires_at_ms),
		authoritativeTargetCount: plan.authoritative_target_count,
		targets: plan.targets.map((target) =>
			create(ConfigurationPlanTargetSchema, {
				cameraId: target.camera_id,
				displayName: target.display_name,
				groupIds: target.group_ids,
				skipped: target.skipped,
				skipReason: target.skip_reason ?? undefined
			})
		),
		changes: plan.changes.map((change) =>
			create(ConfigurationFieldChangeSchema, {
				cameraId: change.camera_id ?? undefined,
				field: change.field,
				oldConfiguredValue: change.old_configured_value,
				oldEffectiveValue: change.old_effective_value,
				newConfiguredValue: change.new_configured_value,
				newEffectiveValue: change.new_effective_value,
				source: protoConfigurationSource(change.source),
				secret: change.secret
			})
		),
		issues: plan.issues.map(protoConfigurationIssue),
		impact: protoConfigurationImpact(plan.impact),
		valid: plan.valid,
		applySemantics: plan.apply_semantics
	});
}

function protoConfigurationApplyResult(result: ConfigurationApplyResult) {
	return create(ConfigurationApplyResultSchema, {
		planId: result.plan_id,
		configurationCommitted: result.configuration_committed,
		snapshot: protoConfigurationSnapshot(result.snapshot),
		activations: result.activations.map((activation) =>
			create(ConfigurationActivationSchema, {
				cameraId: activation.camera_id,
				status:
					activation.status === 'applied'
						? ConfigurationActivationStatus.APPLIED
						: activation.status === 'reconnect-required'
							? ConfigurationActivationStatus.RECONNECT_REQUIRED
							: activation.status === 'restart-required'
								? ConfigurationActivationStatus.RESTART_REQUIRED
								: ConfigurationActivationStatus.FAILED,
				detail: activation.detail ?? undefined
			})
		),
		impact: protoConfigurationImpact(result.impact)
	});
}

function protoConfigurationImportPreview(preview: ConfigurationTemplateImportPreview) {
	return create(ConfigurationTemplateImportPreviewSchema, {
		previewId: preview.preview_id,
		configurationRevision: preview.configuration_revision,
		expiresAtMs: BigInt(preview.expires_at_ms),
		templates: preview.templates.map(protoConfigurationTemplate),
		issues: preview.issues.map(protoConfigurationIssue),
		valid: preview.valid
	});
}

function protoConfigurationIssue(issue: ConfigurationPlan['issues'][number]) {
	return create(ConfigurationIssueSchema, {
		cameraId: issue.camera_id ?? undefined,
		field: issue.field,
		severity:
			issue.severity === 'info'
				? ConfigurationIssueSeverity.INFO
				: issue.severity === 'warning'
					? ConfigurationIssueSeverity.WARNING
					: ConfigurationIssueSeverity.ERROR,
		code: issue.code,
		message: issue.message,
		requiredCapability: issue.required_capability ?? undefined
	});
}

function protoConfigurationSource(
	source: ConfigurationPlan['changes'][number]['source']
): ProtoConfigurationValueSource {
	if (source === 'default') return ProtoConfigurationValueSource.DEFAULT;
	if (source === 'template') return ProtoConfigurationValueSource.TEMPLATE;
	if (source === 'override') return ProtoConfigurationValueSource.OVERRIDE;
	return ProtoConfigurationValueSource.BUILT_IN;
}

function protoConfigurationImpact(impact: ConfigurationPlan['impact']): ProtoConfigurationImpact {
	if (impact === 'reconnect-camera') return ProtoConfigurationImpact.RECONNECT_CAMERA;
	if (impact === 'restart-component') return ProtoConfigurationImpact.RESTART_COMPONENT;
	if (impact === 'restart-server') return ProtoConfigurationImpact.RESTART_SERVER;
	return ProtoConfigurationImpact.IMMEDIATE;
}

function protoCameraBackend(value: CameraSettings['backend']): ProtoCameraBackend {
	if (value === 'retina') return ProtoCameraBackend.RETINA;
	if (value === 'reo-proto') return ProtoCameraBackend.REO_PROTO;
	return ProtoCameraBackend.AUTO;
}

function protoCameraTransport(value: CameraSettings['transport']): ProtoCameraTransport {
	return value === 'udp' ? ProtoCameraTransport.UDP : ProtoCameraTransport.TCP;
}

function protoCameraRecordingMode(
	value: CameraSettings['recording_mode']
): ProtoCameraRecordingMode {
	if (value === 'off') return ProtoCameraRecordingMode.OFF;
	if (value === 'sub') return ProtoCameraRecordingMode.SUB;
	if (value === 'main') return ProtoCameraRecordingMode.MAIN;
	if (value === 'both') return ProtoCameraRecordingMode.BOTH;
	return ProtoCameraRecordingMode.EVENT_BOOST;
}

function protoCameraDiscoveryResult(
	discoveryId: string,
	cameras: readonly DiscoveredCameraSettings[],
	complete: boolean,
	cancelled: boolean
) {
	return create(CameraDiscoveryResultSchema, {
		discoveryId,
		complete,
		cancelled,
		cameras: cameras.map((camera) =>
			create(DiscoveredCameraSchema, {
				ip: camera.ip,
				brand: camera.brand,
				name: camera.name ?? undefined,
				model: camera.model ?? undefined,
				onvifPort: camera.onvif_port ?? undefined,
				sources: camera.sources,
				configured: camera.configured,
				health: camera.health ?? undefined,
				catalog: camera.catalog ? protoCameraCatalogCamera(camera.catalog) : undefined
			})
		)
	});
}

function protoCameraCatalogInfo(catalog: CameraCatalogInfo) {
	return create(CameraCatalogInfoSchema, {
		version: catalog.version,
		tag: catalog.tag,
		generatedAt: catalog.generated_at,
		cameraCount: catalog.camera_count,
		websiteUrl: catalog.website_url
	});
}

function cameraCatalogCameraForSearch(
	camera: CameraCatalogCamera,
	ip: string | undefined
): CameraCatalogCamera {
	if (!ip || !camera.stream_hints) return camera;
	return {
		...camera,
		stream_hints: {
			main_rtsp_url: catalogStreamHintForIp(camera.stream_hints.main_rtsp_url, ip),
			sub_rtsp_url: catalogStreamHintForIp(camera.stream_hints.sub_rtsp_url, ip)
		}
	};
}

function catalogStreamHintForIp(value: string | null, ip: string): string | null {
	if (!value) return null;
	try {
		const url = new URL(value);
		url.hostname = ip;
		return url.toString();
	} catch {
		return value;
	}
}

function protoCameraCatalogCamera(camera: CameraCatalogCamera) {
	return create(CameraCatalogCameraSchema, {
		id: camera.id,
		brand: camera.brand,
		model: camera.model,
		aliases: camera.aliases,
		cameraType: camera.camera_type,
		resolutionLabel: camera.resolution_label ?? undefined,
		megapixels: camera.megapixels ?? undefined,
		sensor: camera.sensor ?? undefined,
		fieldOfView: camera.field_of_view ?? undefined,
		nightVision: camera.night_vision ?? undefined,
		ipRating: camera.ip_rating ?? undefined,
		ikRating: camera.ik_rating ?? undefined,
		twoWayAudio: camera.two_way_audio ?? undefined,
		releaseYear: camera.release_year ?? undefined,
		communityNotesCount: camera.community_notes_count,
		protocols: camera.protocols,
		codecs: camera.codecs,
		streams: camera.streams.map((stream) =>
			create(CameraCatalogStreamSchema, {
				name: stream.name,
				resolution: stream.resolution ?? undefined,
				fps: stream.fps ?? undefined,
				codec: stream.codec ?? undefined
			})
		),
		sources: camera.sources,
		streamHints: camera.stream_hints
			? create(CameraCatalogStreamHintsSchema, {
					mainRtspUrl: camera.stream_hints.main_rtsp_url ?? undefined,
					subRtspUrl: camera.stream_hints.sub_rtsp_url ?? undefined
				})
			: undefined
	});
}

function runtimeUpdate(
	update: import('../../src/lib/proto/webrtc_pb').UpdateRuntimeConfiguration
): SettingsConfigUpdate {
	if (!update.storage) throw new Error('runtime storage is absent');
	return {
		host: update.host,
		port: update.port,
		...(update.expectedConfigurationRevision
			? { expected_configuration_revision: update.expectedConfigurationRevision }
			: {}),
		move_existing_recordings: update.moveExistingRecordings,
		storage: {
			medium_term_path: update.storage.mediumTermPath,
			long_term_path: update.storage.longTermPath,
			recording_catalog_path: update.storage.recordingCatalogPath,
			event_thumbnail_path: update.storage.eventThumbnailPath,
			event_thumbnail_max_mb: Number(update.storage.eventThumbnailMaxMb),
			short_term_secs: Number(update.storage.shortTermSecs),
			medium_term_secs: Number(update.storage.mediumTermSecs),
			flush_interval_secs: Number(update.storage.flushIntervalSecs),
			write_buffer_bytes: Number(update.storage.writeBufferBytes),
			long_term_max_gb: Number(update.storage.longTermMaxGb),
			minimum_free_gb: Number(update.storage.minimumFreeGb ?? 0n),
			maximum_used_percent:
				update.storage.maximumUsedPercent === undefined || update.storage.maximumUsedPercent === 0
					? null
					: update.storage.maximumUsedPercent,
			warning_free_gb: Number(update.storage.warningFreeGb ?? 0n),
			critical_free_gb: Number(update.storage.criticalFreeGb ?? 0n),
			cleanup_hysteresis_gb: Number(update.storage.cleanupHysteresisGb ?? 0n)
		}
	};
}

function protoRuntimeResult(result: SettingsConfigUpdateResponse) {
	const config = result.config;
	return create(RuntimeConfigurationResultSchema, {
		config: create(SanitizedRuntimeConfigurationSchema, {
			host: config.host,
			port: config.port,
			configurationRevision: config.configuration_revision ?? '',
			storage: create(RuntimeStorageConfigurationSchema, {
				mediumTermPath: config.storage.medium_term_path,
				longTermPath: config.storage.long_term_path,
				recordingCatalogPath: config.storage.recording_catalog_path,
				eventThumbnailPath: config.storage.event_thumbnail_path,
				eventThumbnailMaxMb: BigInt(config.storage.event_thumbnail_max_mb),
				shortTermSecs: BigInt(config.storage.short_term_secs),
				mediumTermSecs: BigInt(config.storage.medium_term_secs),
				flushIntervalSecs: BigInt(config.storage.flush_interval_secs),
				writeBufferBytes: BigInt(config.storage.write_buffer_bytes),
				longTermMaxGb: BigInt(config.storage.long_term_max_gb),
				minimumFreeGb: BigInt(config.storage.minimum_free_gb ?? 0),
				maximumUsedPercent: config.storage.maximum_used_percent ?? 0,
				warningFreeGb: BigInt(config.storage.warning_free_gb ?? 0),
				criticalFreeGb: BigInt(config.storage.critical_free_gb ?? 0),
				cleanupHysteresisGb: BigInt(config.storage.cleanup_hysteresis_gb ?? 0)
			}),
			cameraCount: BigInt(config.camera_count),
			recordingEstimate: create(RecordingCapacityEstimateSchema, {
				estimatedBitrateBps: BigInt(config.recording_estimate.estimated_bitrate_bps),
				bytesPerDay: BigInt(config.recording_estimate.bytes_per_day),
				knownStreams: BigInt(config.recording_estimate.known_streams),
				unknownStreams: BigInt(config.recording_estimate.unknown_streams),
				estimatedRetentionDays: config.recording_estimate.estimated_retention_days ?? undefined
			})
		}),
		restartRequired: result.restart_required
	});
}

function protoCloudNotificationState(state: CloudNotificationState): ProtoCloudNotificationState {
	switch (state) {
		case 'disabled':
			return ProtoCloudNotificationState.DISABLED;
		case 'unpaired':
			return ProtoCloudNotificationState.UNPAIRED;
		case 'ready':
			return ProtoCloudNotificationState.READY;
		case 'throttled':
			return ProtoCloudNotificationState.THROTTLED;
		case 'backing_off':
			return ProtoCloudNotificationState.BACKING_OFF;
		case 'unavailable':
			return ProtoCloudNotificationState.UNAVAILABLE;
	}
}

function protoCloudNotificationFailure(
	code: CloudNotificationFailureCode
): ProtoCloudNotificationFailureCode {
	switch (code) {
		case 'none':
			return ProtoCloudNotificationFailureCode.NONE;
		case 'local_limit':
			return ProtoCloudNotificationFailureCode.LOCAL_LIMIT;
		case 'service_limit':
			return ProtoCloudNotificationFailureCode.SERVICE_LIMIT;
		case 'dependency':
			return ProtoCloudNotificationFailureCode.DEPENDENCY;
		case 'credential_rejected':
			return ProtoCloudNotificationFailureCode.CREDENTIAL_REJECTED;
		case 'integrity':
			return ProtoCloudNotificationFailureCode.INTEGRITY;
		case 'expired':
			return ProtoCloudNotificationFailureCode.EXPIRED;
	}
}
