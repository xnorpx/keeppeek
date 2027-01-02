import { StoredFrameClock } from './stored-frame-clock';
import { createPeerConnection } from './rtc-peer-certificate';
import { talkbackCapabilityFromProto, talkbackDuplexFromProto } from './talkback';
import type {
	ActivityAnalyticsStatusData,
	ActivitySummaryData,
	ActivitySummaryQueryOptions,
	EventConfidenceBand
} from './activity-analytics';
import {
	appendAnalyticsChunk,
	buildProtoActivityQuery,
	decodeAnalyticsStatus,
	protoConfidenceBand,
	type PendingAnalyticsTransfer
} from './control-client-analytics';
import {
	buildAdvancedSearchProto,
	buildDeleteSavedSearchCommand,
	buildListSavedSearchesCommand,
	buildSaveEventSearchCommand,
	decodePlannerDiagnostics,
	decodeSavedEventSearch,
	decodeSemanticSummary,
	type EventAdvancedSearchOptions,
	type EventPlannerDiagnostics,
	type EventSemanticSummary,
	type SavedEventSearch,
	type SaveEventSearchOptions
} from './control-client-event-search';
export type {
	EventAdvancedSearchOptions,
	EventPlannerDiagnostics,
	EventSemanticSummary,
	SavedEventSearch,
	SaveEventSearchOptions
} from './control-client-event-search';
import {
	awaitFrameOperation,
	StoredFrameWindow,
	type PresentedStoredFrame
} from './stored-frame-step';
import {
	StepStoredFrameSchema,
	StoredFrameStepDirection,
	type StepStoredFrame,
	type StoredFrameStepResult,
	type StoredFrameStepChunk
} from './proto/webrtc_pb';
import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { durationFromMs, timestampDate, timestampFromDate } from '@bufbuild/protobuf/wkt';
import {
	ApiRequestError,
	applyCookieConfigurationArchive,
	createSession,
	deleteSession
} from './api';
import type { HttpCredential } from './api';
import { ExternalAuthentication, authenticationError } from './external-authentication.svelte';
import { ExternalAuthenticationAdmin } from './external-authentication-admin';
import { ConfigurationRestoreVerificationClient } from './configuration-restore-verification';
import {
	AccessAuthenticationMethod,
	type ExternalAuthenticationSettings,
	type ConfigurationPlan as ExternalAuthenticationPlan
} from './proto/webrtc_pb';
import type { MqttSettingsUpdate } from './integrations';
import { HomeKitControlClient } from './control-client-homekit';
import { MqttControlClient } from './control-client-mqtt';
import { RecordingMaintenanceClient } from './control-client-maintenance';
import { SharingControlClient } from './control-client-sharing';
import { UsageReportingControlClient } from './control-client-usage-reporting';
import { McpAccessControlClient } from './control-client-mcp-access';
import { RemoteRelayControlClient } from './control-client-remote-relay';
import { PeekLayoutControlClient } from './control-client-peek-layouts';
import {
	RetentionBookmarkControlClient,
	type CreateRetentionBookmarkInput,
	type DeleteRetentionBookmarkResult,
	type RetentionBookmark,
	type RetentionBookmarkPage,
	type RetentionBookmarkQuery
} from './control-client-retention-bookmarks';
import { RuntimeProfilesControlClient } from './control-client-runtime-profiles';
import { CameraAccessControlClient } from './control-client-camera-access';
import type { PeekLayoutRegistry } from './peek-layout';
import type {
	AccessAuditEvent,
	AccessConnectionState,
	AccessCredential,
	AccessCredentialInput,
	AccessRole,
	AccessSession,
	CameraAccessSettings,
	IssuedAccessCredential
} from './access';
import { workspaceAccessChanged } from './access';
import { NotificationControlClient } from './control-client-notifications';
import {
	CloudNotificationControlClient,
	type CloudNotificationContext,
	type CloudNotificationSettings,
	type CloudNotificationStatus,
	type CloudNotificationTestResult
} from './control-client-cloud-notifications';
import { removeKnownCamera, replaceKnownCamera } from './camera-inventory';
import {
	SystemControlClient,
	healthProfile,
	logBufferStats,
	numeric
} from './control-client-system';
import type { LogStreamEvent, LogStreamHandle } from './server-log-stream';
import { ConfigurationControlClient } from './control-client-configuration';
import { ControlClientStateStore } from './control-client-state-store';
import {
	EventWorkflowControlClient,
	decodeEventWorkflowError,
	eventWorkflowCounts,
	eventWorkflowState
} from './control-client-event-workflow';
import {
	localWorkflowId,
	type EventBookmarkChange,
	type EventReviewChange,
	type EventWorkflowCounts,
	type EventWorkflowFilter,
	type EventWorkflowIdentity,
	type EventWorkflowState,
	type EventWorkflowTarget
} from './event-workflow';
import type { EventBookmarkQuery } from './event-workflow';
import { BackupHttpClient } from './backup-http-client';
import { emitTimelinePerformanceEvent } from './timeline-observability';
import { decodeStateStoreRequestError } from './state-store-error';
import { decodeConfigurationRequestError } from './configuration-error';
import {
	recordedAudioSettings,
	protoRecordedAudioSettings,
	protoLiveAudioSettings
} from './recorded-audio';
import {
	AccessRole as ProtoAccessRole,
	CameraBackend as ProtoCameraBackend,
	ActivityAnalyticsCommandSchema,
	CancelActivityAnalyticsQuerySchema,
	CameraConfigurationCommandSchema,
	CameraControlCommandSchema,
	CameraLoginProbeFailureKind,
	CameraLoginProbeMethod,
	CameraRecordingMode as ProtoCameraRecordingMode,
	EventRecordingStream as ProtoEventRecordingStream,
	CameraTransport as ProtoCameraTransport,
	CancelCameraDiscoverySchema,
	CancelEventSearchMediaSchema,
	CancelEventSearchQuerySchema,
	CancelExportJobSchema,
	CancelStoredMediaTimelineQuerySchema,
	CloseStoredMediaSchema,
	ControlEnvelopeSchema,
	CreateAccessCredentialSchema,
	CreateExportJobSchema,
	CreateReportingGrantSchema,
	DataChannelKind,
	DiscoverCamerasSchema,
	DoorbellAutoReplySchema,
	DownloadExportSchema,
	EventAttachmentDescriptorSchema,
	EventExportSeedSchema,
	EventImageAvailability as ProtoEventImageAvailability,
	ErrorCode,
	EventImageFilter as ProtoEventImageFilter,
	EventMetadataSearchSchema,
	EventOrigin,
	PersonIdentityStatus,
	type EventObject as ProtoEventObject,
	type SceneDescription as ProtoSceneDescription,
	EventSearchCommandSchema,
	EventSearchField,
	EventSearchMediaObjectSchema,
	EventTextSearchSchema,
	ExportCommandSchema,
	ExportJobStatus,
	FetchEventSearchMediaSchema,
	GetAccessSessionSchema,
	GetActivityAnalyticsStatusSchema,
	GetCameraCatalogSchema,
	GetCameraConfigurationsSchema,
	GetCameraDiscoverySchema,
	GetCameraOnboardingDefaultsSchema,
	GetCameraSnapshotSchema,
	GetChimeSettingsSchema,
	GetDoorbellSettingsSchema,
	GetExportJobSchema,
	GetLogSnapshotSchema,
	GetMetricsSchema,
	GetMotionDetectionSchema,
	GetRecordingCoverageSchema,
	GetReportingStatusSchema,
	HardwiredChimeType,
	HealthCommandSchema,
	ListAccessAuditSchema,
	ListAccessCredentialsSchema,
	ListAccessSessionsSchema,
	ListExportJobsSchema,
	LoggingCommandSchema,
	MessageSchema,
	NotificationRuleConflictErrorSchema,
	OpenStoredMediaSchema,
	OptionalStringUpdateSchema,
	OptionalUint32UpdateSchema,
	ProbeCameraLoginSchema,
	ProbeCameraStreamsSchema,
	PtzCommandSchema,
	PtzContinuousSchema,
	PtzPresetGotoSchema,
	PtzPresetListSchema,
	PtzStopSchema,
	QueryEventsSchema,
	QueryStoredMediaTimelineSchema,
	RebuildActivityAnalyticsSchema,
	RecordedAudioPreviewSchema,
	RecordingCoverageCommandSchema,
	RecordReportingAuditSchema,
	RefillStoredMediaSchema,
	RemoveCameraConfigurationSchema,
	ReportingArtifactDescriptorSchema,
	ReportingArtifactsSchema,
	ReportingAuditEventKind,
	ReportingAuditMode,
	ReportingCommandSchema,
	ReportingManifestSchema,
	RequestSchema,
	RetryExportJobSchema,
	RevokeAccessCredentialSchema,
	RevokeAccessSessionSchema,
	RotateAccessCredentialSchema,
	SearchCameraCatalogSchema,
	SeekStoredMediaSchema,
	ServerCommandSchema,
	SetAccessCredentialEnabledSchema,
	SetCameraManufacturerSchema,
	SetChimeSettingsSchema,
	SetDoorbellSettingsSchema,
	SetMotionDetectionSchema,
	SetStoredMediaPlaybackSchema,
	StoredMediaCommandSchema,
	StoredMediaEventQuerySchema,
	StoredMediaMode,
	StoredMediaObjectRepresentation,
	StoredMediaStatus,
	SubscribeEventsSchema,
	SubscribeLogsSchema,
	CancelTimelapseSamplesSchema,
	ExportArtifactKind,
	FetchTimelapseSamplesSchema,
	PlanTimelapseSchema,
	TimelapseExportOptionsSchema,
	TimelapseGapReason as ProtoTimelapseGapReason,
	TimelapseOutputPreviewSchema,
	UnsubscribeLogsSchema,
	UnsubscribeSchema,
	UpdateCameraConfigurationSchema,
	type AccessAuditEvent as ProtoAccessAuditEvent,
	type AccessCredential as ProtoAccessCredential,
	type AccessSession as ProtoAccessSession,
	type ActivityAnalyticsChunk,
	type ActivityAnalyticsError,
	type CameraSnapshotChunk,
	type ChimeSettingsResult,
	type DoorbellSettingsResult,
	type Event as ProtoEvent,
	type EventSearchHit as ProtoEventSearchHit,
	type EventSearchMediaObject as ProtoEventSearchMediaObject,
	type EventSearchMediaChunk,
	type ExportJob as ProtoExportJob,
	type LogEntry as ProtoLogEntry,
	type LogSnapshotResult as ProtoLogSnapshotResult,
	type LogStreamEvent as ProtoLogStreamEvent,
	type MotionDetectionResult,
	type QueryEvents,
	type RecordingCoverageResult as ProtoRecordingCoverageResult,
	type ReportingManifest as ProtoReportingManifest,
	type Request,
	type Error as ControlError,
	type Response as ControlResponse,
	type ServerCapabilities,
	type StoredMediaFragment,
	type StoredMediaInitialization,
	type StoredMediaKeyFrame,
	type StoredMediaState,
	type RecordedAudioTiming,
	type RecordedAudioPreview,
	type TimelapsePlanResult as ProtoTimelapsePlanResult,
	type TimelapseSampleChunk,
	type TimelapseSampleEnd,
	type EventAttachmentDescriptor as ProtoEventAttachmentDescriptor
} from './proto/webrtc_pb';
import {
	tokenHexKey,
	type TimelapseDecodedWindow,
	type TimelapseExportDraftOptions,
	type TimelapseGapReason,
	type TimelapseJobSummaryView,
	type TimelapsePlanEntry,
	type TimelapsePlanResponse
} from './timelapse-review';
import { canonicalEventAttachment, eventIconKey } from './event-presentation';
import type {
	NotificationClearScope,
	NotificationHistoryGroup,
	NotificationInbox,
	NotificationRuleDefinition,
	NotificationRuleRecord,
	NotificationTestResult
} from './notifications';
import type {
	ApplyUpdateResult,
	CameraBackend,
	CameraCatalogCamera,
	CameraCatalogInfo,
	CameraDetailsResponse,
	CameraListItem,
	CameraLoginProbeFailureKind as CameraLoginProbeFailureKindText,
	CameraLoginProbeMethod as CameraLoginProbeMethodText,
	CameraLoginProbeResult,
	CameraOnboardingDefaults,
	CameraRecordingMode,
	CameraSettings,
	CameraSettingsUpdate,
	CameraSettingsUpdateResponse,
	CameraStreamProbeResult,
	CameraTransport,
	ConfigurationApplyResult,
	ConfigurationPlan,
	ConfigurationPlanRequest,
	ConfigurationSnapshot,
	ConfigurationTemplate,
	ConfigurationTemplateImportPreview,
	DiscoveredCameraSettings,
	EventImageAvailability as EventImageAvailabilityState,
	LogLevel,
	LogSnapshot,
	LoggingSettings,
	MotionDetection,
	RecordingEvent,
	RecordingEventAttachment,
	RecordingEventsResponse,
	RecordingCoverageQuery,
	RecordingCoverageResponse,
	RecordingCoverageState,
	RecordingGapCause,
	RecordingSegment,
	RecordingWriterState,
	RecordingsResponse,
	ReportingAuditPayload,
	ReportingStatus,
	SanitizedConfig,
	ServerHealthResponse,
	ServerLogEntry,
	SetUpdateSettingsResult,
	SettingsConfigUpdate,
	SettingsConfigUpdateResponse,
	SupervisorUpdateMode,
	UpdateCheckResult
} from './types';
import type { StorageWriteProbe } from './first-run';

const controlTimeoutMs = 10_000;
// Catalog inspection allows 5 s snapshot read + 10 s filesystem check on large archives.
const maintenanceTimeoutMs = 25_000;
const disconnectGraceMs = 4_000;
const discoveryTimeoutMs = 8 * 60_000;
const streamProbeTimeoutMs = 30_000;
const loginProbeTimeoutMs = 15_000;
const maxTimelineAttachmentBytes = 1_048_576;
const maxTimelineInFlightAttachmentBytes = 8 * 1_048_576;
const maxEventKeyframeBytes = 4 * 1_048_576;

type PendingRequest = {
	resolve: (response: ControlResponse) => void;
	reject: (error: Error) => void;
	timeout: ReturnType<typeof setTimeout>;
};

type CapabilityListener = (capabilityIds: readonly string[]) => void;
type AccessStateListener = (state: AccessConnectionState) => void;

export type PtzPreset = { id: number; name: string };

class EventSearchCapacityError extends Error {
	override name = 'EventSearchCapacityError';
}

export class NotificationConflictError extends Error {
	constructor(
		message: string,
		readonly activeRevision: bigint,
		readonly draftRevision: bigint
	) {
		super(message);
		this.name = 'NotificationConflictError';
	}
}

export type MediaExportJobStatus =
	'running' | 'partial' | 'ready' | 'failed' | 'cancelled' | 'expired';

export type MediaExportJob = {
	id: string;
	sourceId: string;
	streamId: 'main' | 'sub';
	requestedStartMs: number;
	requestedEndMs: number;
	alignedStartMs: number | null;
	status: MediaExportJobStatus;
	progress: number;
	bytesWritten: number;
	estimatedBytes: number | null;
	fileName: string | null;
	sha256: string | null;
	expiresAtMs: number | null;
	missingRanges: Array<{ startMs: number; endMs: number }>;
	error: string | null;
	retryable: boolean;
	burnInTimestamp: boolean;
	eventSeed: MediaExportEventSeed | null;
	recordedAudio?: RecordedAudioTiming;
	timelapse?: TimelapseJobSummaryView;
};

type StoredMediaOpenOptions = {
	schedule?: <T>(operation: (beforeSend?: () => void) => Promise<T>) => Promise<T>;
	sourceId: string;
	streamId: 'main' | 'sub' | 'auto';
	timestampMs: number;
	endTimeMs: number;
	playing: boolean;
	playbackRate: number;
	mode?: 'scrub' | 'playback';
	recordedAudioPreview?: number | null;
	signal?: AbortSignal;
	openTimeoutMs?: number;
};

export type MediaExportEventSeed = {
	eventId: string;
	bookmarkRevision?: string;
	revision: number;
	canonicalAttachment: RecordingEventAttachment | null;
	iconKey: RecordingEvent['icon_key'];
	imageAvailability: EventImageAvailabilityState;
};

export type MediaExportDownload = {
	job: MediaExportJob;
	blob: Blob;
	fileName?: string | null;
};

export type EventPreviewKeyframe = {
	sourceId: string;
	streamId: string;
	recordingId: string;
	fragmentSequence: bigint;
	eventTimeMs: number;
	fragmentStartMs: number;
	byteLength: number;
};

export type EventPreviewHit = {
	eventId: string;
	revision: number;
	sourceId: string;
	eventType: string;
	origin: RecordingEvent['source'];
	startMs: number;
	endMs: number | null;
	confidence: number | null;
	bbox: [number, number, number, number] | null;
	zone: string | null;
	text: string | null;
	hasImageAttachment: boolean;
	canonicalAttachment: RecordingEventAttachment | null;
	attachments: RecordingEventAttachment[];
	imageAvailability: EventImageAvailabilityState;
	iconKey: RecordingEvent['icon_key'];
	rejectedIconKey: string | null;
	bboxAttachmentId: string | null;
	previewStartMs: number;
	previewEndMs: number;
	keyframes: EventPreviewKeyframe[];
	keyframesTruncated: boolean;
	workflow?: EventWorkflowState;
};

export type EventPreviewPage = {
	hits: EventPreviewHit[];
	nextPageToken: string;
	candidatesTruncated: boolean;
	workflowCounts?: EventWorkflowCounts;
	normalizedSummary?: string;
	semanticSummary?: EventSemanticSummary;
	diagnostics?: EventPlannerDiagnostics;
};

export type EventMetadataSearchOptions = {
	eventIds?: readonly string[];
	sourceIds: readonly string[];
	streamId: 'main' | 'sub';
	startMs: number;
	endMs: number;
	eventTypes?: readonly string[];
	origins?: readonly RecordingEvent['source'][];
	zones?: readonly string[];
	includeMissingZone?: boolean;
	minimumConfidence?: number;
	confidenceBands?: readonly EventConfidenceBand[];
	image?: 'all' | 'with' | 'without';
	text?: string;
	pageSize?: number;
	pageToken?: string;
	includePreviewKeyframes?: boolean;
	workflow?: EventWorkflowFilter;
	signal?: AbortSignal;
};

export type EncodedEventKeyframe = {
	contentType: string;
	codec: string;
	width: number;
	height: number;
	decoderConfig: Uint8Array;
	nalLengthSize: number;
	payload: Uint8Array;
};

export type StoredMediaKeyFramePreview = EncodedEventKeyframe & {
	storedMediaId: string;
	generation: bigint;
	timestampMs: number;
	configurationRevision: bigint;
};

export type StoredMediaStartupPhase = 'metadata' | 'initialization' | 'first-fragment';

export type StoredMediaStartupEvent = {
	phase: StoredMediaStartupPhase;
	generation: bigint;
	contentType: string;
};

export type StoredTimelineRange = {
	sourceId: string;
	streamId: string;
	startMs: number;
	endMs: number;
};

export type StoredTimelineResult = {
	ranges: StoredTimelineRange[];
	events: RecordingEvent[];
};

export type StoredTimelineQueryOptions = {
	sourceIds: readonly string[];
	startMs: number;
	endMs: number;
	availabilityBucketMs?: number;
	eventTypes?: readonly string[];
	includeEvents: boolean;
	includeAttachments: boolean;
	includeAvailability?: boolean;
	signal?: AbortSignal;
	onPage?: (page: StoredTimelineResult) => void;
};

type TimelinePending = {
	ranges: StoredTimelineRange[];
	events: ProtoEvent[];
	pages: Set<number>;
	attachments: Map<string, TimelineAttachmentAccumulator>;
	onPage?: (page: StoredTimelineResult) => void;
	resolve: (result: StoredTimelineResult) => void;
	reject: (error: Error) => void;
	timeout: ReturnType<typeof setTimeout>;
};

type EventSearchPending = {
	hits: ProtoEventSearchHit[];
	sequences: Set<number>;
	resolve: (page: EventPreviewPage) => void;
	reject: (reason: unknown) => void;
};

type EventMediaAccumulator = {
	representation: StoredMediaObjectRepresentation;
	chunkCount: number;
	chunks: Array<Uint8Array | undefined>;
	byteLength: number;
	receivedBytes: number;
	contentType: string;
	codec: string;
	width: number;
	height: number;
	decoderConfig: Uint8Array;
	nalLengthSize: number;
	eventId: string;
	eventRevision: bigint;
	attachmentId: string;
};

type EventMediaResult =
	| { kind: 'keyframe'; media: EncodedEventKeyframe }
	| {
			kind: 'attachment';
			eventId: string;
			eventRevision: number;
			attachmentId: string;
			contentType: string;
			payload: Uint8Array;
	  };

type EventMediaPending = {
	objectIds: Set<string>;
	objects: Map<string, EventMediaAccumulator>;
	resolve: (objects: Map<string, EventMediaResult>) => void;
	reject: (error: Error) => void;
	timeout: ReturnType<typeof setTimeout>;
};

type ExportDownloadPending = {
	job: MediaExportJob | null;
	artifact: 'media' | 'manifest';
	expectedSha256: string | null;
	fileName: string | null;
	expectedChunks: number | null;
	chunks: Array<Uint8Array | undefined>;
	completing: boolean;
	resolve: (download: MediaExportDownload) => void;
	reject: (error: Error) => void;
	timeout: ReturnType<typeof setTimeout>;
};

type TimelapseUnitAccumulator = {
	presentationRank: number;
	randomAccess: boolean;
	chunkCount: number;
	chunks: Array<Uint8Array | undefined>;
};

type TimelapseSampleAccumulator = {
	tokenKey: string;
	actualTimeMs: number;
	targetPresentationRank: number;
	sampleCount: number;
	codec: string;
	width: number;
	height: number;
	decoderConfig: Uint8Array;
	units: Map<number, TimelapseUnitAccumulator>;
};

type TimelapseTransferPending = {
	samples: Map<string, TimelapseSampleAccumulator>;
	resolve: (windows: Map<string, TimelapseDecodedWindow>) => void;
	reject: (error: Error) => void;
	timeout: ReturnType<typeof setTimeout>;
};

type ChunkAccumulator = {
	chunkCount: number;
	chunks: Array<Uint8Array | undefined>;
	contentType: string;
};

type TimelineAttachmentAccumulator = ChunkAccumulator & {
	byteCount: number;
};

type SnapshotTransferPending = {
	transferId: string;
	contentType: string | null;
	width: number;
	height: number;
	capturedAtMs: number;
	cached: boolean;
	totalBytes: number | null;
	receivedBytes: number;
	expectedChunks: number | null;
	chunks: Array<Uint8Array | undefined>;
	failedMessage: string | null;
	resolve:
		| ((snapshot: {
				dataUrl: string;
				width: number;
				height: number;
				capturedAtMs: number;
				cached: boolean;
		  }) => void)
		| null;
	reject: ((error: Error) => void) | null;
	timeout: ReturnType<typeof setTimeout>;
};

type CapabilityWaiter = {
	resolve: (capabilities: ServerCapabilities) => void;
	reject: (error: Error) => void;
	timeout: ReturnType<typeof setTimeout>;
};

export type LiveEventNotification = {
	eventId: string;
	revision: number;
	sourceId: string;
	origin: 'camera' | 'keeppeek';
	eventType: string;
	startTimeMs: number;
	endTimeMs: number | null;
	text: string | null;
	canonicalAttachmentId: string | null;
	hasImageAttachment: boolean;
	subscriptionId: string;
};

export type LiveStreamMetadataUpdate = {
	sourceId: string;
	activeHints: string[];
	audioPresent: boolean;
	soundActivity: boolean;
	audioLevelDbov: number;
	updatedAtMs: number;
};

type LiveStreamMetadataListener = (update: LiveStreamMetadataUpdate) => void;

type EventSubscriptionEntry = {
	subscriptionId: string;
	sourceIds: string[];
	eventTypes: string[];
	onEvent: (event: LiveEventNotification) => void;
	abort: AbortController;
	subscribedGeneration: number | null;
};

export class ControlClient {
	#peer: RTCPeerConnection | null = null;
	#controlChannel: RTCDataChannel | null = null;
	#reliableChannel: RTCDataChannel | null = null;
	#unreliableChannel: RTCDataChannel | null = null;
	#storedMediaChannel: RTCDataChannel | null = null;
	#storedMediaScrubChannel: RTCDataChannel | null = null;
	#sessionId: string | null = null;
	#connecting: Promise<void> | null = null;
	#disconnectTimer: { peer: RTCPeerConnection; timer: ReturnType<typeof setTimeout> } | null = null;
	#transportGeneration = 0;
	#nextRequestId = 1n;
	#pending = new Map<bigint, PendingRequest>();
	#timelinePending = new Map<string, TimelinePending>();
	#eventSearchPending = new Map<string, EventSearchPending>();
	#analyticsPending = new Map<string, PendingAnalyticsTransfer>();
	#eventMediaPending = new Map<string, EventMediaPending>();
	#playbacks = new Map<string, StoredMediaPlayback>();
	#exportDownloads = new Map<string, ExportDownloadPending>();
	#snapshotTransfers = new Map<string, SnapshotTransferPending>();
	#timelapseTransfers = new Map<string, TimelapseTransferPending>();
	#eventSubscriptions = new Map<string, EventSubscriptionEntry>();
	#logStreamSubscription: {
		onEvent: (event: LogStreamEvent) => void;
		onInterrupted: () => void;
	} | null = null;
	#nextStoredId = 1;
	#nextEventSubscriptionId = 1;
	#serverCapabilities: ServerCapabilities | null = null;
	#capabilityWaiters: CapabilityWaiter[] = [];
	#objectUrls = new Set<string>();
	#capabilityIds: readonly string[] = [];
	#capabilityListeners = new Set<CapabilityListener>();
	#liveStreamMetadataListeners = new Set<LiveStreamMetadataListener>();
	#accessKey: HttpCredential = null;
	#previousSession: string | undefined;
	readonly externalAuthentication = new ExternalAuthentication();
	#externalAdministration = new ExternalAuthenticationAdmin((command) => this.request(command));
	#restoreVerification = new ConfigurationRestoreVerificationClient((command) =>
		this.requestRestoreVerification(command)
	);
	private requestRestoreVerification(command: Request['command']) {
		const original = this.#accessState;
		const admit = () => {
			const current = this.#accessState;
			if (
				current.status !== 'authenticated' ||
				!current.session ||
				current.session.local ||
				current.session.role !== 'administrator' ||
				current.session.id !== original.session?.id ||
				current.generation !== original.generation
			)
				throw new Error(
					'Restore verification requires the same live remote Administrator session.'
				);
		};
		return this.request(command, controlTimeoutMs, { admit });
	}

	beginConfigurationRestoreVerification(archiveBytes: bigint, archiveSha256: string) {
		return this.#restoreVerification.begin(archiveBytes, archiveSha256);
	}
	appendConfigurationRestoreVerification(preparationId: string, offset: bigint, data: Uint8Array) {
		return this.#restoreVerification.append(preparationId, offset, data);
	}
	getConfigurationRestoreVerification(preparationId: string) {
		return this.#restoreVerification.get(preparationId);
	}
	confirmConfigurationRestoreVerification(preparationId: string, verificationId?: string) {
		return this.#restoreVerification.confirm(preparationId, verificationId);
	}
	async prepareConfigurationRestoreVerification(
		file: File,
		signal: AbortSignal,
		onprogress?: (receivedBytes: number) => void
	) {
		const original = this.#accessState;
		let changed = false;
		const stop = this.onAccessState((state) => {
			if (
				state.status !== 'authenticated' ||
				state.session?.id !== original.session?.id ||
				state.generation !== original.generation
			)
				changed = true;
		});
		const guard = () => {
			signal.throwIfAborted();
			if (
				changed ||
				!original.session ||
				original.session.local ||
				original.session.role !== 'administrator'
			)
				throw new Error(
					'Restore verification requires the same live remote Administrator session.'
				);
		};
		try {
			return await this.#restoreVerification.prepare(file, guard, onprogress);
		} finally {
			stop();
		}
	}

	getExternalAuthentication() {
		return this.#externalAdministration.getSettings();
	}
	planExternalAuthentication(settings: ExternalAuthenticationSettings | null, revision: string) {
		return this.#externalAdministration.plan(settings, revision);
	}
	applyExternalAuthentication(plan: ExternalAuthenticationPlan, verificationId?: string) {
		return this.#externalAdministration.apply(plan, verificationId);
	}
	listExternalIdentities(pageToken = '') {
		return this.#externalAdministration.listIdentities(pageToken);
	}
	listBrowserSessions(pageToken = '') {
		return this.#externalAdministration.listSessions(pageToken);
	}
	revokeExternalIdentity(identityId: string, revision: bigint) {
		return this.#externalAdministration.revokeIdentity(identityId, revision);
	}
	revokeBrowserSession(sessionId: string) {
		return this.#externalAdministration.revokeSession(sessionId);
	}
	prepareAdministratorVerification(planId: string, providerId: string, origin: string) {
		return this.#externalAdministration.prepare(planId, providerId, origin);
	}
	getAdministratorVerification(verificationId: string) {
		return this.#externalAdministration.getVerification(verificationId);
	}
	verifyAdministratorBearer(planId: string, accessKey: string) {
		return this.#externalAdministration.verifyBearer(planId, accessKey);
	}
	#accessState: AccessConnectionState = {
		status: 'checking',
		session: null,
		message: null,
		generation: 0
	};
	#accessStateListeners = new Set<AccessStateListener>();
	#notifications = new NotificationControlClient((command) => this.request(command));
	#cloudNotifications = new CloudNotificationControlClient((command) => this.request(command));
	readonly sharing = new SharingControlClient((command, timeout) => this.request(command, timeout));
	readonly usageReporting = new UsageReportingControlClient((command, timeout) =>
		this.request(command, timeout)
	);
	readonly mcpAccess = new McpAccessControlClient((command, timeout) =>
		this.request(command, timeout)
	);
	readonly remoteRelay = new RemoteRelayControlClient((command, timeout) =>
		this.request(command, timeout)
	);
	readonly recordingMaintenance = new RecordingMaintenanceClient((command) =>
		this.request(command, maintenanceTimeoutMs)
	);
	readonly homekit = new HomeKitControlClient((command) => this.request(command));
	#mqtt = new MqttControlClient((command) => this.request(command));
	#peekLayouts = new PeekLayoutControlClient((command) => this.request(command));
	#retentionBookmarks = new RetentionBookmarkControlClient((command) => this.request(command));
	#cameraAccess = new CameraAccessControlClient((command) => this.request(command));
	#configuration = new ConfigurationControlClient((command) => this.request(command));
	#eventWorkflow = new EventWorkflowControlClient(
		(command) => this.request(command),
		() => this.eventWorkflowIdentity()
	);
	#backups = new BackupHttpClient(() => this.#accessKey ?? null);
	#system = new SystemControlClient(
		(command, signal, timeoutMs) =>
			this.request(command, timeoutMs ?? controlTimeoutMs, { signal }),
		(event) => recordingEvent(event, new Map<string, ChunkAccumulator>(), () => {})
	);
	#stateStore = new ControlClientStateStore((command) => this.request(command));
	#runtimeProfiles = new RuntimeProfilesControlClient(this.#stateStore);

	get stateStore(): ControlClientStateStore {
		return this.#stateStore;
	}

	get runtimeProfiles(): RuntimeProfilesControlClient {
		return this.#runtimeProfiles;
	}

	onCapabilities(listener: CapabilityListener): () => void {
		this.#capabilityListeners.add(listener);
		listener(this.#capabilityIds);
		return () => this.#capabilityListeners.delete(listener);
	}

	onAccessState(listener: AccessStateListener): () => void {
		this.#accessStateListeners.add(listener);
		listener(this.#accessState);
		return () => this.#accessStateListeners.delete(listener);
	}

	onLiveStreamMetadata(listener: LiveStreamMetadataListener): () => void {
		this.#liveStreamMetadataListeners.add(listener);
		return () => this.#liveStreamMetadataListeners.delete(listener);
	}

	subscribeEvents(options: {
		sourceIds?: readonly string[];
		eventTypes?: readonly string[];
		onEvent: (event: LiveEventNotification) => void;
	}): () => void {
		const subscriptionId = `ui-events-${this.#nextEventSubscriptionId++}`;
		const entry: EventSubscriptionEntry = {
			subscriptionId,
			sourceIds: [...new Set((options.sourceIds ?? []).map((id) => id.trim()).filter(Boolean))],
			eventTypes: [
				...new Set((options.eventTypes ?? []).map((kind) => kind.trim()).filter(Boolean))
			],
			onEvent: options.onEvent,
			abort: new AbortController(),
			subscribedGeneration: null
		};
		this.#eventSubscriptions.set(subscriptionId, entry);
		void this.dispatchSubscribeEvents(entry);
		return () => {
			if (!this.#eventSubscriptions.delete(subscriptionId)) return;
			entry.abort.abort();
			if (this.#controlChannel?.readyState !== 'open') return;
			void this.request({
				case: 'unsubscribe',
				value: create(UnsubscribeSchema, { subscriptionIds: [subscriptionId] })
			}).catch(() => undefined);
		};
	}

	private async dispatchSubscribeEvents(entry: EventSubscriptionEntry): Promise<void> {
		if (!this.#eventSubscriptions.has(entry.subscriptionId) || entry.abort.signal.aborted) {
			return;
		}
		if (entry.subscribedGeneration === this.#transportGeneration) return;
		let sentGeneration: number | null = null;
		try {
			await this.request(
				{
					case: 'subscribeEvents',
					value: create(SubscribeEventsSchema, {
						subscriptionId: entry.subscriptionId,
						sourceIds: entry.sourceIds,
						eventTypes: entry.eventTypes,
						attachmentRoutes: [],
						mediaKinds: []
					})
				},
				controlTimeoutMs,
				{
					signal: entry.abort.signal,
					admit: () => {
						if (entry.subscribedGeneration === this.#transportGeneration) {
							throw new DOMException('Already subscribed for transport generation', 'AbortError');
						}
					},
					onSent: () => {
						sentGeneration = this.#transportGeneration;
						entry.subscribedGeneration = sentGeneration;
					}
				}
			);
		} catch {
			if (sentGeneration !== null && entry.subscribedGeneration === sentGeneration) {
				entry.subscribedGeneration = null;
			}
			// Best-effort subscription: transient disconnects re-subscribe on initialCapabilities.
		}
	}

	private dispatchLiveEvent(protoEvent: ProtoEvent): void {
		const event = liveEventFromProto(protoEvent);
		if (!event) return;
		for (const subscription of Array.from(this.#eventSubscriptions.values())) {
			if (event.subscriptionId && event.subscriptionId !== subscription.subscriptionId) continue;
			if (
				!event.subscriptionId &&
				subscription.sourceIds.length > 0 &&
				!subscription.sourceIds.includes(event.sourceId)
			) {
				continue;
			}
			if (
				!event.subscriptionId &&
				subscription.eventTypes.length > 0 &&
				!subscription.eventTypes.includes(event.eventType)
			) {
				continue;
			}
			subscription.onEvent(event);
		}
	}

	eventWorkflowIdentity(): EventWorkflowIdentity {
		const session = this.#accessState.session;
		if (!session) throw new Error('Connect to KeepPeek before reviewing events.');
		const localWorkspaceId = session.local ? localWorkflowId(window.localStorage) : '';
		return {
			actorId: session.local ? `workspace:${localWorkspaceId}` : session.principalId,
			localWorkspaceId,
			administrator: session.role === 'administrator'
		};
	}

	async getEventWorkflow(targets: readonly EventWorkflowTarget[], includeAudit = false) {
		await this.getServerCapabilities();
		return this.#eventWorkflow.get(targets, includeAudit);
	}

	async reviewEvents(changes: readonly EventReviewChange[]) {
		const actorId = this.eventWorkflowIdentity().actorId;
		await this.getServerCapabilities();
		if (this.eventWorkflowIdentity().actorId !== actorId)
			throw new Error('Reviewer identity changed. Reload event state.');
		return this.#eventWorkflow.review(changes);
	}

	async bookmarkEvent(change: EventBookmarkChange) {
		const actorId = this.eventWorkflowIdentity().actorId;
		await this.getServerCapabilities();
		if (this.eventWorkflowIdentity().actorId !== actorId)
			throw new Error('Reviewer identity changed. Reload event state.');
		return this.#eventWorkflow.bookmark(change);
	}

	async listEventBookmarks(query: EventBookmarkQuery) {
		await this.getServerCapabilities();
		return this.#eventWorkflow.list(query);
	}

	async createRetentionBookmark(input: CreateRetentionBookmarkInput): Promise<RetentionBookmark> {
		await this.getServerCapabilities();
		return this.#retentionBookmarks.create(input);
	}

	async listRetentionBookmarks(query: RetentionBookmarkQuery = {}): Promise<RetentionBookmarkPage> {
		await this.getServerCapabilities();
		return this.#retentionBookmarks.list(query);
	}

	async deleteRetentionBookmark(bookmarkId: string): Promise<DeleteRetentionBookmarkResult> {
		await this.getServerCapabilities();
		return this.#retentionBookmarks.delete(bookmarkId);
	}

	async checkAccess(): Promise<void> {
		try {
			if (typeof this.#accessKey !== 'string') {
				await this.externalAuthentication.discover();
				this.#accessKey = this.externalAuthentication.credential;
				const session = this.externalAuthentication.session!;
				if (!session.local && !session.identity) {
					this.publishAccessState({ status: 'sign-in-required', session: null, message: null });
					return;
				}
			}
			await this.getServerCapabilities();
		} catch (error) {
			if (
				this.externalAuthentication.error ||
				this.#accessState.status === 'checking' ||
				this.#accessState.status === 'error'
			) {
				this.publishAccessState({
					status: 'error',
					session: null,
					message: this.externalAuthentication.error ?? authenticationError(error)
				});
			}
			throw error;
		}
	}

	async signIn(accessKey: string): Promise<void> {
		if (
			this.externalAuthentication.credential ||
			this.externalAuthentication.session?.bearer_enabled === false
		) {
			throw new Error('Access-key sign-in is not available for this session.');
		}
		const candidate = accessKey.trim();
		if (candidate.length === 0 || candidate.length > 128) {
			throw new Error('Enter a valid access key.');
		}
		const previousAccessKey = this.#accessKey;
		const sessionId = this.release();
		if (sessionId !== null) {
			await deleteSession(sessionId, previousAccessKey).catch(() => undefined);
		}
		this.#accessKey = candidate;
		this.publishAccessState({ status: 'checking', session: null, message: null });
		await this.checkAccess();
	}

	async signOut(): Promise<void> {
		const accessKey = this.#accessKey;
		if (accessKey && typeof accessKey !== 'string') {
			try {
				await this.externalAuthentication.logout();
			} catch (error) {
				this.externalAuthentication.error = authenticationError(error);
				return;
			}
		}
		const sessionId = this.release();
		if (sessionId !== null) await deleteSession(sessionId, accessKey).catch(() => undefined);
		this.#accessKey = null;
		this.publishAccessState({
			status: 'sign-in-required',
			session: null,
			message: 'Signed out.'
		});
	}

	async createWebRtcSession(offer: RTCSessionDescriptionInit, previousSession?: string) {
		if (this.#accessState.status === 'checking' && this.#accessState.session)
			await this.getServerCapabilities();
		if (this.#accessState.status === 'sign-in-required' || this.#accessState.status === 'error')
			throw new ApiRequestError(401, 'Sign in again before opening live media.');
		this.assertAccessReady();
		return createSession(offer, this.#accessKey, previousSession);
	}

	deleteWebRtcSession(sessionId: string, options: { keepalive?: boolean } = {}): Promise<void> {
		return deleteSession(sessionId, this.#accessKey, options);
	}

	async getLogSnapshot(signal?: AbortSignal): Promise<LogSnapshot> {
		const command = create(LoggingCommandSchema, {
			action: { case: 'getSnapshot', value: create(GetLogSnapshotSchema) }
		});
		const result = await this.request(
			{ case: 'loggingCommand', value: command },
			controlTimeoutMs,
			signal
		);
		if (result.case !== 'logSnapshotResult') {
			throw new Error('Server returned an unexpected log snapshot response.');
		}
		return logSnapshotFromProto(result.value);
	}

	async getMetricsSnapshot(signal?: AbortSignal): Promise<string> {
		const command = create(HealthCommandSchema, {
			action: { case: 'getMetrics', value: create(GetMetricsSchema) }
		});
		const result = await this.request(
			{ case: 'healthCommand', value: command },
			controlTimeoutMs,
			signal
		);
		if (result.case !== 'metricsSnapshotResult') {
			throw new Error('Server returned an unexpected metrics response.');
		}
		return result.value.prometheusText;
	}

	async getReportingStatus(signal?: AbortSignal): Promise<ReportingStatus> {
		const command = create(ReportingCommandSchema, {
			action: { case: 'getStatus', value: create(GetReportingStatusSchema) }
		});
		const result = await this.request(
			{ case: 'reportingCommand', value: command },
			controlTimeoutMs,
			signal
		);
		if (result.case !== 'reportingResult' || result.value.result.case !== 'status') {
			throw new Error('Server returned an unexpected reporting status.');
		}
		const status = result.value.result.value;
		return status.configured
			? {
					configured: true,
					...(status.origin !== undefined ? { origin: status.origin } : {}),
					...(status.retentionDays !== undefined ? { retention_days: status.retentionDays } : {})
				}
			: { configured: false };
	}

	async createReportingGrant(
		idempotencyKey: string,
		manifest: unknown,
		signal?: AbortSignal
	): Promise<{ id: string; token: string }> {
		const command = create(ReportingCommandSchema, {
			action: {
				case: 'createGrant',
				value: create(CreateReportingGrantSchema, {
					idempotencyKey,
					manifest: protoReportingManifest(manifest)
				})
			}
		});
		const result = await this.request(
			{ case: 'reportingCommand', value: command },
			controlTimeoutMs,
			signal
		);
		if (result.case !== 'reportingResult' || result.value.result.case !== 'grant') {
			throw new Error('Server returned an unexpected reporting grant.');
		}
		return { id: result.value.result.value.id, token: result.value.result.value.grant };
	}

	async recordReportingAudit(payload: ReportingAuditPayload, signal?: AbortSignal): Promise<void> {
		const command = create(ReportingCommandSchema, {
			action: {
				case: 'recordAudit',
				value: create(RecordReportingAuditSchema, {
					event: protoReportingAuditEvent(payload.event),
					mode:
						payload.mode === 'screen'
							? ReportingAuditMode.SCREEN
							: payload.mode === 'logs_only'
								? ReportingAuditMode.LOGS_ONLY
								: ReportingAuditMode.UNSPECIFIED,
					...(payload.report_id !== undefined ? { reportId: payload.report_id } : {})
				})
			}
		});
		const result = await this.request(
			{ case: 'reportingCommand', value: command },
			controlTimeoutMs,
			signal
		);
		if (result.case !== 'reportingResult' || result.value.result.case !== 'audit') {
			throw new Error('Server returned an unexpected reporting audit response.');
		}
	}

	async getMqttIntegration() {
		return this.#mqtt.get();
	}

	async updateMqttIntegration(update: MqttSettingsUpdate) {
		return this.#mqtt.update(update);
	}

	async testMqttIntegration(update: MqttSettingsUpdate) {
		return this.#mqtt.test(update);
	}

	async getPeekLayoutRegistry(): Promise<PeekLayoutRegistry> {
		return this.#peekLayouts.get();
	}

	async getCameraAccess(credentialId: string): Promise<CameraAccessSettings> {
		return this.#cameraAccess.get(credentialId);
	}

	async saveCameraAccess(settings: CameraAccessSettings): Promise<CameraAccessSettings> {
		return this.#cameraAccess.save(settings);
	}

	async savePeekLayoutRegistry(registry: PeekLayoutRegistry): Promise<PeekLayoutRegistry> {
		return this.#peekLayouts.save(registry);
	}

	async getRecordingCoverage(
		query: RecordingCoverageQuery = {},
		signal?: AbortSignal
	): Promise<RecordingCoverageResponse> {
		const requestPayload =
			query.pageToken !== undefined
				? create(GetRecordingCoverageSchema, { pageToken: query.pageToken })
				: create(GetRecordingCoverageSchema, {
						...(query.startMs !== undefined ? { startMs: BigInt(query.startMs) } : {}),
						...(query.endMs !== undefined ? { endMs: BigInt(query.endMs) } : {}),
						...(query.minimumGapMs !== undefined
							? { minimumGapMs: BigInt(query.minimumGapMs) }
							: {}),
						...(query.minimumCameraGapMs !== undefined
							? { minimumCameraGapMs: BigInt(query.minimumCameraGapMs) }
							: {}),
						...(query.pageSize !== undefined ? { pageSize: query.pageSize } : {}),
						...(query.search ? { search: query.search } : {}),
						...(query.state ? { state: query.state } : {}),
						...(query.stream ? { stream: query.stream } : {}),
						...(query.group ? { group: query.group } : {})
					});
		const command = create(RecordingCoverageCommandSchema, {
			action: {
				case: 'get',
				value: requestPayload
			}
		});
		const result = await this.request(
			{ case: 'recordingCoverageCommand', value: command },
			controlTimeoutMs,
			signal
		);
		if (result.case !== 'recordingCoverageResult') {
			throw new Error('Server returned an unexpected recording coverage response.');
		}
		return recordingCoverageFromProto(result.value);
	}

	async exportConfiguration(signal?: AbortSignal) {
		return this.authenticatedHttp(() => this.#backups.export(signal), [400, 409, 413, 503]);
	}

	async applyConfiguration(file: File, signal?: AbortSignal) {
		return this.authenticatedHttp(
			() =>
				this.#accessKey && typeof this.#accessKey !== 'string'
					? applyCookieConfigurationArchive(file, this.#accessKey, signal)
					: this.#backups.apply(file, signal),
			[400, 409, 410, 411, 413, 415, 503]
		);
	}

	async subscribeLogs(
		options: { afterSequence?: number; tail?: number; signal?: AbortSignal },
		onEvent: (event: LogStreamEvent) => void,
		onInterrupted: () => void
	): Promise<LogStreamHandle> {
		const previous = this.#logStreamSubscription;
		this.#logStreamSubscription = { onEvent, onInterrupted };
		if (previous) previous.onInterrupted();
		try {
			const command = create(LoggingCommandSchema, {
				action: {
					case: 'subscribeLogs',
					value: create(SubscribeLogsSchema, {
						...(options.afterSequence !== undefined
							? { afterSequence: BigInt(options.afterSequence) }
							: {}),
						tail: options.tail ?? 200
					})
				}
			});
			const result = await this.request(
				{ case: 'loggingCommand', value: command },
				controlTimeoutMs,
				options.signal
			);
			if (result.case !== 'subscribeLogsResult') {
				throw new Error('Server returned an unexpected log subscription response.');
			}
			const subscription = this.#logStreamSubscription;
			return {
				replayTruncated: result.value.replayTruncated,
				unsubscribe: async () => {
					if (this.#logStreamSubscription !== subscription) {
						return;
					}
					this.#logStreamSubscription = null;
					const unsub = create(LoggingCommandSchema, {
						action: { case: 'unsubscribeLogs', value: create(UnsubscribeLogsSchema) }
					});
					await this.request({ case: 'loggingCommand', value: unsub }).catch(() => undefined);
				}
			};
		} catch (error) {
			if (this.#logStreamSubscription?.onEvent === onEvent) {
				this.#logStreamSubscription = null;
			}
			throw error;
		}
	}

	releaseObjectUrl(url: string): void {
		if (!this.#objectUrls.delete(url)) return;
		URL.revokeObjectURL(url);
	}

	async getRecordings(cameraId: string, date?: string): Promise<RecordingsResponse> {
		const dates = await this.getRecordingDates(cameraId);
		const selectedDate = date ?? dates[0] ?? null;
		if (!selectedDate) return { camera_id: cameraId, date: null, dates, segments: [] };
		const [recordings] = await this.getRecordingsForDate([cameraId], selectedDate);
		return { ...recordings!, dates };
	}

	async getRecordingDates(cameraId: string, signal?: AbortSignal): Promise<string[]> {
		const tomorrow = new Date();
		tomorrow.setUTCDate(tomorrow.getUTCDate() + 1);
		tomorrow.setUTCHours(0, 0, 0, 0);
		const timeline = await this.queryStoredTimeline({
			sourceIds: [cameraId],
			startMs: 0,
			endMs: tomorrow.getTime(),
			availabilityBucketMs: 86_400_000,
			includeEvents: false,
			includeAttachments: false,
			signal
		});
		return timelineDates(timeline.ranges);
	}

	async getRecordingAvailabilityRanges(
		cameraId: string,
		bucketMs = 900_000,
		signal?: AbortSignal
	): Promise<Array<{ startMs: number; endMs: number }>> {
		// Extend 2 UTC days past today so UTC+14 civil days are never clipped at the upper bound.
		const upperBound = new Date();
		upperBound.setUTCDate(upperBound.getUTCDate() + 2);
		upperBound.setUTCHours(0, 0, 0, 0);
		const timeline = await this.queryStoredTimeline({
			sourceIds: [cameraId],
			startMs: 0,
			endMs: upperBound.getTime(),
			availabilityBucketMs: Math.max(60_000, Math.trunc(bucketMs)),
			includeEvents: false,
			includeAttachments: false,
			signal
		});
		return coalesceAvailabilityRanges(timeline.ranges);
	}

	async getRecordingsForDate(
		cameraIds: readonly string[],
		date: string,
		signal?: AbortSignal,
		onPage?: (recordings: RecordingsResponse[]) => void
	): Promise<RecordingsResponse[]> {
		const { startMs, endMs } = recordingDayWindow(date);
		return this.getRecordingsInRange(cameraIds, date, startMs, endMs, signal, onPage);
	}

	async getRecordingsInRange(
		cameraIds: readonly string[],
		date: string,
		startMs: number,
		endMs: number,
		signal?: AbortSignal,
		onPage?: (recordings: RecordingsResponse[]) => void
	): Promise<RecordingsResponse[]> {
		const sourceIds = [...new Set(cameraIds)];
		if (sourceIds.length === 0) return [];
		if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || startMs >= endMs) {
			return recordingsForSources(sourceIds, date, [], startMs, endMs);
		}
		const streamedRanges: StoredTimelineRange[] = [];
		const timeline = await this.queryStoredTimeline({
			sourceIds,
			startMs,
			endMs,
			includeEvents: false,
			includeAttachments: false,
			signal,
			onPage: onPage
				? (page) => {
						streamedRanges.push(...page.ranges);
						onPage(recordingsForSources(sourceIds, date, streamedRanges, startMs, endMs));
					}
				: undefined
		});
		return recordingsForSources(sourceIds, date, timeline.ranges, startMs, endMs);
	}

	async getRecordingEvents(
		cameraId: string,
		date: string,
		signal?: AbortSignal
	): Promise<RecordingEventsResponse> {
		const { startMs, endMs } = recordingDayWindow(date);
		const timeline = await this.queryStoredTimeline({
			sourceIds: [cameraId],
			startMs,
			endMs,
			includeEvents: true,
			includeAttachments: false,
			signal
		});
		return { camera_id: cameraId, date, events: timeline.events };
	}

	async searchEventPreviews(options: {
		sourceId: string;
		streamId: 'main' | 'sub';
		eventType: string;
		startMs: number;
		endMs: number;
		pageToken?: string;
		signal?: AbortSignal;
	}): Promise<EventPreviewPage> {
		return this.runEventSearch(options.signal, (queryId) =>
			create(QueryEventsSchema, {
				queryId,
				search: {
					case: 'text',
					value: create(EventTextSearchSchema, {
						query: options.eventType,
						field: EventSearchField.EVENT_TYPE
					})
				},
				sourceId: options.sourceId,
				streamId: options.streamId,
				startTime: timestampFromDate(new Date(options.startMs)),
				endTime: timestampFromDate(new Date(options.endMs)),
				previewBefore: durationFromMs(5_000),
				previewAfter: durationFromMs(10_000),
				pageSize: 128,
				channel: DataChannelKind.RELIABLE_DATA,
				pageToken: options.pageToken ?? ''
			})
		);
	}

	async searchEventMetadata(options: EventMetadataSearchOptions): Promise<EventPreviewPage> {
		if (options.workflow) await this.getServerCapabilities();
		const image =
			options.image === 'with'
				? ProtoEventImageFilter.WITH_IMAGE
				: options.image === 'without'
					? ProtoEventImageFilter.WITHOUT_IMAGE
					: ProtoEventImageFilter.ANY;
		return this.runEventSearch(options.signal, (queryId) =>
			create(QueryEventsSchema, {
				queryId,
				workflow: options.workflow ? this.#eventWorkflow.query(options.workflow) : undefined,
				search: {
					case: 'metadata',
					value: create(EventMetadataSearchSchema, {
						eventIds: [...(options.eventIds ?? [])],
						sourceIds: [...options.sourceIds],
						eventTypes: [...(options.eventTypes ?? [])],
						origins: (options.origins ?? []).map((origin) =>
							origin === 'keeppeek' ? EventOrigin.KEEPPEEK : EventOrigin.CAMERA
						),
						zones: [...(options.zones ?? [])],
						includeMissingZone: options.includeMissingZone ?? false,
						minimumConfidence: options.minimumConfidence,
						confidenceBands: (options.confidenceBands ?? []).map(protoConfidenceBand),
						image,
						text: options.text?.trim() || undefined,
						includePreviewKeyframes: options.includePreviewKeyframes ?? false
					})
				},
				streamId: options.streamId,
				startTime: timestampFromDate(new Date(options.startMs)),
				endTime: timestampFromDate(new Date(options.endMs)),
				previewBefore: durationFromMs(5_000),
				previewAfter: durationFromMs(10_000),
				pageSize: options.pageSize ?? 50,
				channel: DataChannelKind.RELIABLE_DATA,
				pageToken: options.pageToken ?? ''
			})
		);
	}

	async searchEventAdvanced(options: EventAdvancedSearchOptions): Promise<EventPreviewPage> {
		if (options.workflow) await this.getServerCapabilities();
		return this.runEventSearch(options.signal, (queryId) =>
			create(QueryEventsSchema, {
				queryId,
				workflow: options.workflow ? this.#eventWorkflow.query(options.workflow) : undefined,
				search: {
					case: 'advanced',
					value: buildAdvancedSearchProto(options)
				},
				sourceId: options.sourceId,
				streamId: options.streamId,
				startTime: timestampFromDate(new Date(options.startMs)),
				endTime: timestampFromDate(new Date(options.endMs)),
				previewBefore: durationFromMs(5_000),
				previewAfter: durationFromMs(10_000),
				pageSize: options.pageSize ?? 50,
				channel: DataChannelKind.RELIABLE_DATA,
				pageToken: options.pageToken ?? ''
			})
		);
	}

	async listSavedEventSearches(): Promise<{ ownerId: string; searches: SavedEventSearch[] }> {
		await this.getServerCapabilities();
		const workspaceId = this.savedSearchWorkspaceId();
		const command = buildListSavedSearchesCommand(workspaceId);
		const result = await this.request({ case: 'eventSearchCommand', value: command });
		if (result.case !== 'savedEventSearchResult') {
			throw new Error('Server returned an unexpected saved search list response.');
		}
		return {
			ownerId: result.value.ownerId,
			searches: result.value.searches.map(decodeSavedEventSearch)
		};
	}

	async saveEventSearch(options: SaveEventSearchOptions): Promise<SavedEventSearch> {
		await this.getServerCapabilities();
		const workspaceId = this.savedSearchWorkspaceId();
		const command = buildSaveEventSearchCommand(workspaceId, options);
		const result = await this.request({ case: 'eventSearchCommand', value: command });
		if (result.case !== 'savedEventSearchResult' || !result.value.search) {
			throw new Error('Server returned an unexpected saved search response.');
		}
		return decodeSavedEventSearch(result.value.search);
	}

	async deleteSavedEventSearch(searchId: string, expectedRevision: number): Promise<void> {
		await this.getServerCapabilities();
		const workspaceId = this.savedSearchWorkspaceId();
		const command = buildDeleteSavedSearchCommand(workspaceId, searchId, expectedRevision);
		const result = await this.request({ case: 'eventSearchCommand', value: command });
		if (result.case !== 'savedEventSearchResult') {
			throw new Error('Server returned an unexpected saved search delete response.');
		}
	}

	private savedSearchWorkspaceId(): string {
		const identity = this.eventWorkflowIdentity();
		return identity.localWorkspaceId ?? '';
	}

	private async admitEventSearch(
		command: Request['command'],
		signal: AbortSignal,
		onSent: () => void
	) {
		const delays = [60, 120, 240, 480, 960];
		for (let attempt = 0; ; attempt++) {
			try {
				return await this.request(command, controlTimeoutMs, { signal, onSent });
			} catch (cause) {
				const delay = delays[attempt];
				if (!(cause instanceof EventSearchCapacityError) || delay === undefined) throw cause;
				await waitForEventSearchSlot(delay, signal);
			}
		}
	}

	private async runEventSearch(
		signal: AbortSignal | undefined,
		query: (queryId: string) => QueryEvents
	): Promise<EventPreviewPage> {
		signal?.throwIfAborted();
		const queryId = `event-search-${this.#nextStoredId++}`;
		const admission = new AbortController();
		let sent = false;
		const completed = new Promise<EventPreviewPage>((resolve, reject) => {
			this.#eventSearchPending.set(queryId, { hits: [], sequences: new Set(), resolve, reject });
		});
		const cancel = (reason: unknown) => {
			if (admission.signal.aborted) return;
			const pending = this.#eventSearchPending.get(queryId);
			this.#eventSearchPending.delete(queryId);
			admission.abort(reason);
			pending?.reject(reason);
			if (sent) void this.cancelEventSearchQuery(queryId).catch(() => undefined);
		};
		const abort = () => cancel(signal?.reason ?? timelineAbortError());
		const deadline = setTimeout(
			() => cancel(new Error('Event search timed out.')),
			controlTimeoutMs
		);
		signal?.addEventListener('abort', abort, { once: true });
		try {
			const command = create(EventSearchCommandSchema, {
				action: { case: 'query', value: query(queryId) }
			});
			const admitted = this.admitEventSearch(
				{ case: 'eventSearchCommand', value: command },
				admission.signal,
				() => {
					sent = true;
				}
			).then((result) => {
				if (
					result.case !== 'eventSearchDelivery' ||
					result.value.queryId !== queryId ||
					result.value.channel !== DataChannelKind.RELIABLE_DATA
				) {
					throw new Error('Server returned an unexpected event search response.');
				}
			});
			const [, page] = await Promise.all([admitted, completed]);
			return page;
		} catch (error) {
			if (admission.signal.aborted) throw admission.signal.reason;
			throw error;
		} finally {
			clearTimeout(deadline);
			signal?.removeEventListener('abort', abort);
			this.#eventSearchPending.delete(queryId);
			admission.abort();
		}
	}

	async getActivityAnalyticsStatus(signal?: AbortSignal): Promise<ActivityAnalyticsStatusData> {
		const command = create(ActivityAnalyticsCommandSchema, {
			action: { case: 'getStatus', value: create(GetActivityAnalyticsStatusSchema, {}) }
		});
		const result = await this.request(
			{ case: 'activityAnalyticsCommand', value: command },
			controlTimeoutMs,
			{ signal }
		);
		if (result.case !== 'activityAnalyticsResult' || result.value.result.case !== 'status') {
			throw new Error('Server returned an unexpected activity analytics status response.');
		}
		return decodeAnalyticsStatus(result.value.result.value);
	}

	async rebuildActivityAnalytics(signal?: AbortSignal): Promise<ActivityAnalyticsStatusData> {
		const command = create(ActivityAnalyticsCommandSchema, {
			action: { case: 'rebuild', value: create(RebuildActivityAnalyticsSchema, {}) }
		});
		const result = await this.request(
			{ case: 'activityAnalyticsCommand', value: command },
			controlTimeoutMs,
			{ signal }
		);
		if (result.case !== 'activityAnalyticsResult' || result.value.result.case !== 'status') {
			throw new Error('Server returned an unexpected activity analytics rebuild response.');
		}
		return decodeAnalyticsStatus(result.value.result.value);
	}

	async cancelActivityAnalyticsQuery(queryId: string): Promise<void> {
		const command = create(ActivityAnalyticsCommandSchema, {
			action: {
				case: 'cancelQuery',
				value: create(CancelActivityAnalyticsQuerySchema, { queryId })
			}
		});
		await this.request({ case: 'activityAnalyticsCommand', value: command });
	}

	async queryActivitySummary(options: ActivitySummaryQueryOptions): Promise<ActivitySummaryData> {
		options.signal?.throwIfAborted();
		const needsWorkflow =
			(options.filter?.review && options.filter.review !== 'all') ||
			(options.filter?.bookmarks && options.filter.bookmarks !== 'all') ||
			options.groupBy?.includes('workflow');
		if (needsWorkflow) await this.getServerCapabilities();
		const workflowQuery = needsWorkflow
			? this.#eventWorkflow.query({
					review: options.filter?.review ?? 'all',
					bookmarked:
						options.filter?.bookmarks && options.filter.bookmarks !== 'all' ? true : undefined,
					bookmarkedByMe: options.filter?.bookmarks === 'mine'
				})
			: undefined;
		const queryId = `activity-analytics-${this.#nextStoredId++}`;
		const admission = new AbortController();
		let sent = false;
		const completed = new Promise<ActivitySummaryData>((resolve, reject) => {
			this.#analyticsPending.set(queryId, {
				chunks: new Map(),
				chunkCount: null,
				totalBytes: 0,
				resolve,
				reject
			});
		});
		const cancel = (reason: unknown) => {
			if (admission.signal.aborted) return;
			const pending = this.#analyticsPending.get(queryId);
			this.#analyticsPending.delete(queryId);
			admission.abort(reason);
			pending?.reject(reason);
			if (sent) void this.cancelActivityAnalyticsQuery(queryId).catch(() => undefined);
		};
		const abort = () => cancel(options.signal?.reason ?? timelineAbortError());
		const deadline = setTimeout(
			() => cancel(new Error('Activity analytics query timed out.')),
			controlTimeoutMs
		);
		options.signal?.addEventListener('abort', abort, { once: true });
		try {
			const command = create(ActivityAnalyticsCommandSchema, {
				action: {
					case: 'query',
					value: buildProtoActivityQuery(queryId, options, workflowQuery)
				}
			});
			const admitted = this.request(
				{ case: 'activityAnalyticsCommand', value: command },
				controlTimeoutMs,
				{
					signal: admission.signal,
					onSent: () => {
						sent = true;
					}
				}
			).then((result) => {
				if (
					result.case !== 'activityAnalyticsResult' ||
					result.value.result.case !== 'delivery' ||
					result.value.result.value.queryId !== queryId ||
					result.value.result.value.channel !== DataChannelKind.RELIABLE_DATA
				) {
					throw new Error('Server returned an unexpected activity analytics delivery response.');
				}
			});
			const [, data] = await Promise.all([admitted, completed]);
			return data;
		} catch (error) {
			if (admission.signal.aborted) throw admission.signal.reason;
			throw error;
		} finally {
			clearTimeout(deadline);
			options.signal?.removeEventListener('abort', abort);
			this.#analyticsPending.delete(queryId);
			admission.abort();
		}
	}

	private receiveAnalyticsChunk(chunk: ActivityAnalyticsChunk): void {
		const pending = this.#analyticsPending.get(chunk.queryId);
		if (!pending) return;
		try {
			const decoded = appendAnalyticsChunk(pending, chunk);
			if (decoded) {
				this.#analyticsPending.delete(chunk.queryId);
				pending.resolve(decoded);
			}
		} catch (error) {
			this.#analyticsPending.delete(chunk.queryId);
			pending.reject(error instanceof Error ? error : new Error('Invalid analytics response.'));
		}
	}

	private failAnalyticsQuery(error: ActivityAnalyticsError): void {
		const pending = this.#analyticsPending.get(error.queryId);
		if (!pending) return;
		this.#analyticsPending.delete(error.queryId);
		pending.reject(new Error(error.message || 'Activity analytics query failed.'));
	}

	async fetchEventPreviewKeyframe(
		keyframe: EventPreviewKeyframe,
		signal?: AbortSignal
	): Promise<EncodedEventKeyframe> {
		const objectId = `keyframe-${this.#nextStoredId++}`;
		const result = await this.fetchEventMediaObject(
			create(EventSearchMediaObjectSchema, {
				objectId,
				sourceId: keyframe.sourceId,
				streamId: keyframe.streamId,
				recordingId: keyframe.recordingId,
				fragmentSequence: keyframe.fragmentSequence,
				representation: StoredMediaObjectRepresentation.ENCODED_KEYFRAME
			}),
			signal
		);
		if (result.kind !== 'keyframe') {
			throw new Error('Event keyframe transfer returned an attachment.');
		}
		return result.media;
	}

	async fetchCanonicalEventAttachment(
		event: Pick<RecordingEvent, 'id' | 'source_id' | 'revision' | 'canonical_attachment_id'>,
		signal?: AbortSignal
	): Promise<Blob> {
		const revision = event.revision;
		const attachmentId = event.canonical_attachment_id;
		if (
			!event.source_id ||
			typeof revision !== 'number' ||
			!Number.isSafeInteger(revision) ||
			revision <= 0 ||
			!attachmentId
		) {
			throw new Error('Canonical event attachment identity is incomplete.');
		}
		const result = await this.fetchEventMediaObject(
			create(EventSearchMediaObjectSchema, {
				objectId: `attachment-${this.#nextStoredId++}`,
				sourceId: event.source_id,
				eventId: event.id,
				eventRevision: BigInt(revision),
				attachmentId,
				representation: StoredMediaObjectRepresentation.EVENT_ATTACHMENT
			}),
			signal
		);
		if (
			result.kind !== 'attachment' ||
			result.eventId !== event.id ||
			result.eventRevision !== revision ||
			result.attachmentId !== attachmentId
		) {
			throw new Error('Canonical event attachment identity changed during transfer.');
		}
		return new Blob([ownedArrayBuffer(result.payload)], { type: result.contentType });
	}

	private async fetchEventMediaObject(
		object: ProtoEventSearchMediaObject,
		signal?: AbortSignal
	): Promise<EventMediaResult> {
		if (signal?.aborted) throw timelineAbortError();
		const transferId = `event-media-${this.#nextStoredId++}`;
		const completed = new Promise<Map<string, EventMediaResult>>((resolve, reject) => {
			const timeout = setTimeout(() => {
				this.#eventMediaPending.delete(transferId);
				reject(new Error('Event media transfer timed out.'));
			}, controlTimeoutMs);
			this.#eventMediaPending.set(transferId, {
				objectIds: new Set([object.objectId]),
				objects: new Map(),
				resolve,
				reject,
				timeout
			});
		});
		// Pre-attach rejection handler because this.request may fail after completed already rejected.
		void completed.catch(() => undefined);
		let awaitingDelivery = false;
		let aborted = false;
		const abort = () => {
			aborted = true;
			const pending = this.#eventMediaPending.get(transferId);
			if (pending) {
				clearTimeout(pending.timeout);
				this.#eventMediaPending.delete(transferId);
				if (awaitingDelivery) pending.reject(timelineAbortError());
			}
			void this.cancelEventSearchMedia(transferId).catch(() => undefined);
		};
		signal?.addEventListener('abort', abort, { once: true });
		try {
			const command = create(EventSearchCommandSchema, {
				action: {
					case: 'fetchMedia',
					value: create(FetchEventSearchMediaSchema, {
						transferId,
						objects: [object],
						channel: DataChannelKind.RELIABLE_DATA
					})
				}
			});
			const response = await this.request({ case: 'eventSearchCommand', value: command });
			if (
				response.case !== 'eventSearchMediaDelivery' ||
				response.value.transferId !== transferId ||
				response.value.channel !== DataChannelKind.RELIABLE_DATA ||
				response.value.objectCount !== 1
			) {
				throw new Error('Server returned an unexpected event media response.');
			}
			if (aborted) throw timelineAbortError();
			awaitingDelivery = true;
			if (signal?.aborted) abort();
			const result = (await completed).get(object.objectId);
			if (!result) throw new Error('Event media transfer omitted its requested object.');
			return result;
		} catch (error) {
			const pending = this.#eventMediaPending.get(transferId);
			if (pending) clearTimeout(pending.timeout);
			this.#eventMediaPending.delete(transferId);
			throw error;
		} finally {
			signal?.removeEventListener('abort', abort);
		}
	}

	async openStoredMedia(options: StoredMediaOpenOptions): Promise<StoredMediaPlayback> {
		options.signal?.throwIfAborted();
		const storedMediaId = `review-${this.#nextStoredId++}`;
		const schedule =
			options.schedule ?? (<T>(operation: (beforeSend?: () => void) => Promise<T>) => operation());
		const playback = new StoredMediaPlayback(
			storedMediaId,
			options.sourceId,
			options.streamId,
			(timestampMs) =>
				schedule((beforeSend) => this.seekStoredMedia(storedMediaId, timestampMs, beforeSend)),
			(timestampMs) =>
				schedule((beforeSend) => this.refillStoredMedia(storedMediaId, timestampMs, beforeSend)),
			(playing, playbackRate, mode, recordedAudioPreview) =>
				schedule((beforeSend) =>
					this.updateStoredMediaPlayback(
						storedMediaId,
						playing,
						playbackRate,
						mode,
						recordedAudioPreview,
						beforeSend
					)
				),
			// Closing uses foreground control so it can release a cursor even while its background lane is full.
			() => this.closeStoredMedia(storedMediaId),
			this.#capabilityIds.includes('keeppeek.stored-frame-step.v1')
				? async (step, signal) => {
						const command = create(StoredMediaCommandSchema, {
							action: { case: 'stepFrame', value: step }
						});
						const response = await this.request(
							{ case: 'storedMediaCommand', value: command },
							2000,
							{ signal }
						);
						if (response.case !== 'storedFrameStepResult')
							throw new Error('Unexpected recorded frame response.');
						return response.value;
					}
				: undefined
		);
		this.#playbacks.set(storedMediaId, playback);
		try {
			const mode = options.mode === 'scrub' ? StoredMediaMode.SCRUB : StoredMediaMode.PLAYBACK;
			const hasDedicatedStoredChannels = this.#capabilityIds.includes(
				'keeppeek.stored-media-channels.v1'
			);
			const storedMediaUsable =
				this.#storedMediaChannel !== null &&
				this.#storedMediaChannel.readyState !== 'closing' &&
				this.#storedMediaChannel.readyState !== 'closed';
			const storedScrubUsable =
				this.#storedMediaScrubChannel !== null &&
				this.#storedMediaScrubChannel.readyState !== 'closing' &&
				this.#storedMediaScrubChannel.readyState !== 'closed';
			const mediaChannel =
				hasDedicatedStoredChannels &&
				(mode === StoredMediaMode.SCRUB ? storedScrubUsable : storedMediaUsable)
					? mode === StoredMediaMode.SCRUB
						? DataChannelKind.STORED_MEDIA_SCRUB
						: DataChannelKind.STORED_MEDIA
					: DataChannelKind.RELIABLE_DATA;
			const command = create(StoredMediaCommandSchema, {
				action: {
					case: 'open',
					value: create(OpenStoredMediaSchema, {
						storedMediaId,
						sourceId: options.sourceId,
						streamId: options.streamId,
						timestamp: timestampFromDate(new Date(options.timestampMs)),
						endTime: timestampFromDate(new Date(options.endTimeMs)),
						mode,
						recordedAudioPreview:
							options.recordedAudioPreview === undefined
								? undefined
								: recordedAudioPreview(options.recordedAudioPreview),
						playing: mode === StoredMediaMode.SCRUB ? false : options.playing,
						playbackRate: options.playbackRate,
						mediaChannel,
						dataPayloadRoutes: [],
						maxBufferDuration: durationFromMs(10_000)
					})
				}
			});
			const result = await schedule((beforeSend) =>
				this.request(
					{ case: 'storedMediaCommand', value: command },
					options.openTimeoutMs ?? 4_000,
					{
						// A dispatched shared request must drain the recorder's one background slot.
						// The comparison scheduler checks cancellation before dispatch.
						signal: options.schedule ? undefined : options.signal,
						onSent: beforeSend
					}
				)
			);
			if (result.case !== 'storedMediaState') {
				throw new Error('Server returned an unexpected stored media response.');
			}
			playback.configure(result.value);
			return playback;
		} catch (error) {
			this.#playbacks.delete(storedMediaId);
			playback.dispose();
			if (options.signal?.aborted) {
				void this.closeStoredMedia(storedMediaId).catch(() => undefined);
			}
			throw error;
		}
	}

	async getServerCapabilities(signal?: AbortSignal): Promise<ServerCapabilities> {
		signal?.throwIfAborted();
		const generation = this.#transportGeneration;
		await this.connect();
		if (generation !== this.#transportGeneration)
			throw new Error('WebRTC control connection changed.');
		signal?.throwIfAborted();
		if (this.#serverCapabilities) return this.#serverCapabilities;
		return new Promise((resolve, reject) => {
			const fail = (error: Error) => {
				this.#capabilityWaiters = this.#capabilityWaiters.filter((item) => item !== waiter);
				clearTimeout(waiter.timeout);
				waiter.reject(error);
			};
			const abort = () => fail(timelineAbortError());
			const waiter: CapabilityWaiter = {
				resolve: (capabilities) => {
					signal?.removeEventListener('abort', abort);
					resolve(capabilities);
				},
				reject: (error) => {
					signal?.removeEventListener('abort', abort);
					reject(error);
				},
				timeout: setTimeout(
					() => fail(new Error('WebRTC server capabilities did not arrive.')),
					controlTimeoutMs
				)
			};
			this.#capabilityWaiters.push(waiter);
			signal?.addEventListener('abort', abort, { once: true });
			if (signal?.aborted) abort();
		});
	}

	peekCachedCameras(): CameraListItem[] {
		return this.#serverCapabilities ? camerasFromCapabilities(this.#serverCapabilities) : [];
	}

	async getCameras(signal?: AbortSignal): Promise<CameraListItem[]> {
		return camerasFromCapabilities(await this.getServerCapabilities(signal));
	}

	async getHealth(signal?: AbortSignal): Promise<ServerHealthResponse> {
		return this.#system.getHealth(signal);
	}

	async listNotificationRules(): Promise<NotificationRuleRecord[]> {
		return this.#notifications.listRules();
	}

	async getCloudNotificationSettings(): Promise<CloudNotificationSettings> {
		return this.#cloudNotifications.getSettings();
	}

	async updateCloudNotificationSettings(
		expectedRevision: bigint,
		enabled: boolean,
		imagePreviewsEnabled: boolean
	): Promise<CloudNotificationSettings> {
		return this.#cloudNotifications.updateSettings(expectedRevision, enabled, imagePreviewsEnabled);
	}

	async getCloudNotificationStatus(): Promise<CloudNotificationStatus> {
		return this.#cloudNotifications.getStatus();
	}

	async testCloudNotification(): Promise<CloudNotificationTestResult> {
		return this.#cloudNotifications.sendTest();
	}

	async resolveCloudNotification(cloudEventId: Uint8Array): Promise<CloudNotificationContext> {
		return this.#cloudNotifications.resolve(cloudEventId);
	}

	async saveNotificationRuleDraft(
		rule: NotificationRuleDefinition,
		expectedDraftRevision: bigint
	): Promise<NotificationRuleRecord> {
		return this.#notifications.saveRuleDraft(rule, expectedDraftRevision);
	}

	async activateNotificationRule(
		ruleId: string,
		expectedActiveRevision: bigint,
		expectedDraftRevision: bigint
	): Promise<NotificationRuleRecord> {
		return this.#notifications.activateRule(ruleId, expectedActiveRevision, expectedDraftRevision);
	}

	async deleteNotificationRule(
		ruleId: string,
		expectedActiveRevision: bigint,
		expectedDraftRevision: bigint
	): Promise<void> {
		return this.#notifications.deleteRule(ruleId, expectedActiveRevision, expectedDraftRevision);
	}

	async testNotificationRule(ruleId: string): Promise<NotificationTestResult> {
		return this.#notifications.testRule(ruleId);
	}

	async getNotificationInbox(limit = 100): Promise<NotificationInbox> {
		return this.#notifications.getInbox(limit);
	}

	async getNotificationHistory(limit = 100): Promise<NotificationHistoryGroup[]> {
		return this.#notifications.getHistory(limit);
	}

	async markNotificationSeen(logicalId: string): Promise<void> {
		return this.#notifications.markSeen(logicalId);
	}

	async acknowledgeNotification(logicalId: string): Promise<void> {
		return this.#notifications.acknowledge(logicalId);
	}

	async clearNotification(logicalId: string): Promise<void> {
		return this.#notifications.clear(logicalId);
	}

	async clearNotifications(scope: NotificationClearScope): Promise<bigint> {
		return this.#notifications.clearScope(scope);
	}

	async getCameraDetails(sourceId: string, signal?: AbortSignal): Promise<CameraDetailsResponse> {
		const [cameras, health, motionDetection] = await Promise.all([
			this.getCameras(),
			this.getHealth(signal),
			this.getMotionDetection(sourceId)
		]);
		signal?.throwIfAborted();
		const camera = cameras.find((candidate) => candidate.id === sourceId);
		if (!camera) throw new Error(`Camera '${sourceId}' was not found.`);
		const cameraHealth = health.cameras.find((candidate) => candidate.id === sourceId) ?? null;
		return {
			camera: {
				...camera,
				backend: cameraHealth?.backend ?? camera.backend,
				transport: cameraHealth?.transport ?? camera.transport,
				profiles:
					cameraHealth && cameraHealth.configured_profiles.length > 0
						? cameraHealth.configured_profiles
						: camera.profiles
			},
			health: cameraHealth,
			motion_detection: motionDetection
		};
	}

	async createExport(options: {
		sourceId: string;
		streamId: 'main' | 'sub';
		startMs: number;
		endMs: number;
		allowPartial?: boolean;
		burnInTimestamp?: boolean;
		guestRangePreparation?: boolean;
		timelapse?: TimelapseExportDraftOptions;
		event?: Pick<
			RecordingEvent,
			| 'id'
			| 'revision'
			| 'attachments'
			| 'canonical_attachment_id'
			| 'icon_key'
			| 'image_availability'
		>;
	}): Promise<MediaExportJob> {
		const jobId = `export-${crypto.randomUUID()}`;
		const timelapseOptions = options.timelapse
			? create(TimelapseExportOptionsSchema, {
					cadence:
						options.timelapse.cadence.mode === 'interval'
							? {
									case: 'interval',
									value: durationFromMs(options.timelapse.cadence.intervalMs)
								}
							: {
									case: 'targetSampleCount',
									value: options.timelapse.cadence.targetSampleCount
								},
					tolerance:
						options.timelapse.toleranceMs !== undefined
							? durationFromMs(options.timelapse.toleranceMs)
							: undefined,
					outputFps: options.timelapse.outputFps,
					maxWidth: options.timelapse.maxWidth,
					maxHeight: options.timelapse.maxHeight,
					timestampOverlay: options.timelapse.timestampOverlay,
					confirmedExpensive: options.timelapse.confirmedExpensive,
					expectedSourceFingerprint: options.timelapse.expectedSourceFingerprint
				})
			: undefined;
		const command = create(ExportCommandSchema, {
			action: {
				case: 'create',
				value: create(CreateExportJobSchema, {
					jobId,
					sourceId: options.sourceId,
					streamId: options.streamId,
					startTime: timestampFromDate(new Date(options.startMs)),
					endTime: timestampFromDate(new Date(options.endMs)),
					allowPartial: options.allowPartial ?? false,
					burnInTimestamp: options.burnInTimestamp ?? false,
					guestRangePreparation: options.guestRangePreparation,
					timelapse: timelapseOptions,
					eventSeed: options.event ? protoExportEventSeed(options.event) : undefined
				})
			}
		});
		return this.exportJobRequest(command);
	}

	async planTimelapse(options: {
		sourceId: string;
		streamId: 'main' | 'sub';
		startMs: number;
		endMs: number;
		cadence:
			{ mode: 'interval'; intervalMs: number } | { mode: 'count'; targetSampleCount: number };
		toleranceMs?: number;
		pageSize?: number;
		pageToken?: string;
		outputPreview?: {
			outputFps: number;
			maxWidth: number;
			maxHeight: number;
			timestampOverlay: boolean;
		};
	}): Promise<TimelapsePlanResponse> {
		const command = create(StoredMediaCommandSchema, {
			action: {
				case: 'planTimelapse',
				value: create(PlanTimelapseSchema, {
					sourceId: options.sourceId,
					streamId: options.streamId,
					startTime: timestampFromDate(new Date(options.startMs)),
					endTime: timestampFromDate(new Date(options.endMs)),
					cadence:
						options.cadence.mode === 'interval'
							? { case: 'interval', value: durationFromMs(options.cadence.intervalMs) }
							: { case: 'targetSampleCount', value: options.cadence.targetSampleCount },
					tolerance:
						options.toleranceMs !== undefined ? durationFromMs(options.toleranceMs) : undefined,
					pageSize: options.pageSize ?? 32,
					pageToken: options.pageToken ?? '',
					outputPreview: options.outputPreview
						? create(TimelapseOutputPreviewSchema, {
								outputFps: options.outputPreview.outputFps,
								maxWidth: options.outputPreview.maxWidth,
								maxHeight: options.outputPreview.maxHeight,
								timestampOverlay: options.outputPreview.timestampOverlay
							})
						: undefined
				})
			}
		});
		const result = await this.request({ case: 'storedMediaCommand', value: command });
		if (result.case !== 'timelapsePlan') {
			throw new Error('Server returned an unexpected timelapse plan response.');
		}
		return timelapsePlanFromProto(result.value);
	}

	async fetchTimelapseSampleWindow(options: {
		sourceId: string;
		streamId: 'main' | 'sub';
		sampleToken: Uint8Array;
		signal?: AbortSignal;
	}): Promise<TimelapseDecodedWindow> {
		options.signal?.throwIfAborted();
		const transferId = `tl-${crypto.randomUUID()}`;
		const key = tokenHexKey(options.sampleToken);
		const completed = new Promise<Map<string, TimelapseDecodedWindow>>((resolve, reject) => {
			const timeout = setTimeout(() => {
				this.#timelapseTransfers.delete(transferId);
				reject(new Error('Timelapse preview request timed out.'));
			}, 20_000);
			this.#timelapseTransfers.set(transferId, {
				samples: new Map(),
				resolve,
				reject,
				timeout
			});
		});
		// Pre-attach rejection handler because this.request may fail after completed already rejected.
		void completed.catch(() => undefined);
		const onAbort = () => {
			const pending = this.#timelapseTransfers.get(transferId);
			if (pending) {
				clearTimeout(pending.timeout);
				this.#timelapseTransfers.delete(transferId);
				pending.reject(new DOMException('Timelapse sample fetch cancelled.', 'AbortError'));
			}
			void this.cancelTimelapseSamples(transferId).catch(() => {});
		};
		options.signal?.addEventListener('abort', onAbort, { once: true });
		try {
			const command = create(StoredMediaCommandSchema, {
				action: {
					case: 'fetchTimelapseSamples',
					value: create(FetchTimelapseSamplesSchema, {
						transferId,
						sourceId: options.sourceId,
						streamId: options.streamId,
						sampleTokens: [options.sampleToken],
						channel: DataChannelKind.RELIABLE_DATA
					})
				}
			});
			const result = await this.request({ case: 'storedMediaCommand', value: command });
			if (result.case !== 'timelapseSampleDelivery') {
				throw new Error('Server returned an unexpected timelapse sample delivery response.');
			}
			if (result.value.acceptedCount === 0) {
				const reason = result.value.rejected[0]?.message || 'Sample is no longer available.';
				throw new Error(reason);
			}
			const windows = await completed;
			const decoded = windows.get(key);
			if (!decoded) {
				throw new Error('Timelapse sample chunks were incomplete.');
			}
			return decoded;
		} catch (error) {
			const pending = this.#timelapseTransfers.get(transferId);
			if (pending) {
				clearTimeout(pending.timeout);
				this.#timelapseTransfers.delete(transferId);
			}
			throw error;
		} finally {
			options.signal?.removeEventListener('abort', onAbort);
		}
	}

	async cancelTimelapseSamples(transferId: string): Promise<void> {
		const command = create(StoredMediaCommandSchema, {
			action: {
				case: 'cancelTimelapseSamples',
				value: create(CancelTimelapseSamplesSchema, { transferId })
			}
		});
		await this.request({ case: 'storedMediaCommand', value: command });
	}

	async listExports(): Promise<MediaExportJob[]> {
		const command = create(ExportCommandSchema, {
			action: { case: 'list', value: create(ListExportJobsSchema) }
		});
		const result = await this.request({ case: 'exportCommand', value: command });
		if (result.case !== 'exportJobs') {
			throw new Error('Server returned an unexpected export list response.');
		}
		return result.value.jobs.map(mediaExportJob);
	}

	async getExport(jobId: string): Promise<MediaExportJob> {
		const command = create(ExportCommandSchema, {
			action: { case: 'get', value: create(GetExportJobSchema, { jobId }) }
		});
		return this.exportJobRequest(command);
	}

	async cancelExport(jobId: string): Promise<MediaExportJob> {
		const command = create(ExportCommandSchema, {
			action: { case: 'cancel', value: create(CancelExportJobSchema, { jobId }) }
		});
		return this.exportJobRequest(command);
	}

	async retryExport(jobId: string): Promise<MediaExportJob> {
		const command = create(ExportCommandSchema, {
			action: { case: 'retry', value: create(RetryExportJobSchema, { jobId }) }
		});
		return this.exportJobRequest(command);
	}

	async downloadExport(
		jobId: string,
		artifact: 'media' | 'manifest' = 'media'
	): Promise<MediaExportDownload> {
		if (this.#exportDownloads.has(jobId)) {
			throw new Error('Export download is already in progress.');
		}
		const completed = new Promise<MediaExportDownload>((resolve, reject) => {
			const timeout = setTimeout(() => {
				this.#exportDownloads.delete(jobId);
				reject(new Error('Export download timed out.'));
			}, 120_000);
			this.#exportDownloads.set(jobId, {
				job: null,
				artifact,
				expectedSha256: null,
				fileName: null,
				expectedChunks: null,
				chunks: [],
				completing: false,
				resolve,
				reject,
				timeout
			});
		});
		// Pre-attach rejection handler because this.request may fail after completed already rejected.
		void completed.catch(() => undefined);
		try {
			const command = create(ExportCommandSchema, {
				action: {
					case: 'download',
					value: create(DownloadExportSchema, {
						jobId,
						channel: DataChannelKind.RELIABLE_DATA,
						artifact:
							artifact === 'manifest' ? ExportArtifactKind.MANIFEST : ExportArtifactKind.MEDIA
					})
				}
			});
			const result = await this.request({ case: 'exportCommand', value: command });
			if (
				result.case !== 'exportDownload' ||
				!result.value.job ||
				result.value.channel !== DataChannelKind.RELIABLE_DATA ||
				result.value.chunkCount === 0
			) {
				throw new Error('Server returned an unexpected export download response.');
			}
			const pending = this.#exportDownloads.get(jobId);
			if (!pending) return await completed;
			pending.job = mediaExportJob(result.value.job);
			pending.expectedSha256 =
				result.value.sha256 ??
				(artifact === 'manifest'
					? (pending.job.timelapse?.manifestSha256 ?? null)
					: pending.job.sha256);
			pending.fileName =
				result.value.fileName ??
				(artifact === 'manifest'
					? (pending.job.timelapse?.manifestFileName ?? null)
					: pending.job.fileName);
			pending.expectedChunks = result.value.chunkCount;
			if (pending.chunks.length > result.value.chunkCount) {
				throw new Error('Export download chunk count was inconsistent.');
			}
			void this.finishExportDownload(jobId);
			return await completed;
		} catch (error) {
			const pending = this.#exportDownloads.get(jobId);
			if (pending) clearTimeout(pending.timeout);
			this.#exportDownloads.delete(jobId);
			throw error;
		}
	}

	async getMotionDetection(sourceId: string): Promise<MotionDetection> {
		const command = create(CameraControlCommandSchema, {
			action: {
				case: 'getMotionDetection',
				value: create(GetMotionDetectionSchema, { sourceId })
			}
		});
		const result = await this.request({ case: 'cameraControlCommand', value: command });
		if (result.case !== 'motionDetectionResult') {
			throw new Error('Server returned an unexpected motion detection response.');
		}
		return motionDetection(result.value);
	}

	async getCameraSnapshot(
		sourceId: string,
		maxDimension = 640
	): Promise<{
		dataUrl: string;
		width: number;
		height: number;
		capturedAtMs: number;
		cached: boolean;
	}> {
		const command = create(CameraControlCommandSchema, {
			action: {
				case: 'getSnapshot',
				value: create(GetCameraSnapshotSchema, {
					sourceId,
					maxDimension,
					allowDataChannelChunking: true
				})
			}
		});
		const result = await this.request({ case: 'cameraControlCommand', value: command });
		if (result.case !== 'cameraSnapshotResult') {
			throw new Error('Server returned an unexpected camera snapshot response.');
		}
		const rawContentType = result.value.contentType?.trim().toLowerCase() ?? '';
		const contentType = rawContentType || 'image/jpeg';
		if (
			contentType !== 'image/jpeg' &&
			contentType !== 'image/png' &&
			contentType !== 'image/webp'
		) {
			throw new Error('Server returned an unsupported camera snapshot content type.');
		}
		const transferId = result.value.transferId?.trim();
		if (!transferId) {
			return {
				dataUrl: `data:${contentType};base64,${encodeBytesToBase64(result.value.payload)}`,
				width: result.value.width,
				height: result.value.height,
				capturedAtMs: numeric(result.value.capturedAtMs),
				cached: result.value.cached
			};
		}
		const chunkCount = result.value.chunkCount ?? 0;
		const totalBytes =
			result.value.totalBytes === undefined ? null : numeric(result.value.totalBytes);
		if (chunkCount <= 0 || chunkCount > 256) {
			this.failSnapshotTransfer(transferId, 'Camera snapshot chunk count was invalid.');
			throw new Error('Camera snapshot chunk count was invalid.');
		}
		return await new Promise((resolve, reject) => {
			let pending = this.#snapshotTransfers.get(transferId);
			if (!pending) {
				if (this.#snapshotTransfers.size >= 64) {
					reject(new Error('Too many concurrent camera snapshot transfers.'));
					return;
				}
				const timeout = setTimeout(() => {
					this.failSnapshotTransfer(transferId, 'Camera snapshot transfer timed out.');
				}, 30_000);
				pending = {
					transferId,
					contentType,
					width: result.value.width,
					height: result.value.height,
					capturedAtMs: numeric(result.value.capturedAtMs),
					cached: result.value.cached,
					totalBytes,
					receivedBytes: 0,
					expectedChunks: chunkCount,
					chunks: Array.from<Uint8Array | undefined>({ length: chunkCount }),
					failedMessage: null,
					resolve,
					reject,
					timeout
				};
				this.#snapshotTransfers.set(transferId, pending);
			} else if (pending.failedMessage !== null) {
				const message = pending.failedMessage;
				this.#snapshotTransfers.delete(transferId);
				clearTimeout(pending.timeout);
				reject(new Error(message));
				return;
			} else {
				if (pending.expectedChunks !== null && pending.expectedChunks !== chunkCount) {
					this.failSnapshotTransfer(transferId, 'Camera snapshot chunk count mismatched.');
					reject(new Error('Camera snapshot chunk count mismatched.'));
					return;
				}
				pending.contentType = contentType;
				pending.width = result.value.width;
				pending.height = result.value.height;
				pending.capturedAtMs = numeric(result.value.capturedAtMs);
				pending.cached = result.value.cached;
				pending.totalBytes = totalBytes;
				pending.expectedChunks = chunkCount;
				pending.resolve = resolve;
				pending.reject = reject;
			}
			this.tryFinishSnapshotTransfer(transferId);
		});
	}

	async movePtz(
		sourceId: string,
		movement: { pan: number; tilt: number; zoom: number }
	): Promise<void> {
		await this.ptzRequest(
			create(PtzCommandSchema, {
				sourceId,
				action: {
					case: 'continuous',
					value: create(PtzContinuousSchema, movement)
				}
			})
		);
	}

	async stopPtz(sourceId: string): Promise<void> {
		await this.ptzRequest(
			create(PtzCommandSchema, {
				sourceId,
				action: { case: 'stop', value: create(PtzStopSchema) }
			})
		);
	}

	async getPtzPresets(sourceId: string): Promise<PtzPreset[]> {
		const result = await this.ptzRequest(
			create(PtzCommandSchema, {
				sourceId,
				action: { case: 'listPresets', value: create(PtzPresetListSchema) }
			})
		);
		return result.presets.map((preset) => ({ id: preset.presetId, name: preset.name }));
	}

	async gotoPtzPreset(sourceId: string, presetId: number): Promise<void> {
		await this.ptzRequest(
			create(PtzCommandSchema, {
				sourceId,
				action: {
					case: 'gotoPreset',
					value: create(PtzPresetGotoSchema, { presetId })
				}
			})
		);
	}

	async setMotionDetection(
		sourceId: string,
		enabled: boolean,
		detectionType?: string
	): Promise<MotionDetection> {
		const command = create(CameraControlCommandSchema, {
			action: {
				case: 'setMotionDetection',
				value: create(SetMotionDetectionSchema, {
					sourceId,
					enabled,
					...(detectionType ? { detectionType } : {})
				})
			}
		});
		const result = await this.request({ case: 'cameraControlCommand', value: command });
		if (result.case !== 'motionDetectionResult') {
			throw new Error('Server returned an unexpected motion detection response.');
		}
		return motionDetection(result.value);
	}

	async getDoorbellSettings(sourceId: string): Promise<DoorbellSettingsResult> {
		const command = create(CameraControlCommandSchema, {
			action: {
				case: 'getDoorbellSettings',
				value: create(GetDoorbellSettingsSchema, { sourceId })
			}
		});
		const result = await this.request({ case: 'cameraControlCommand', value: command });
		if (result.case !== 'doorbellSettingsResult') {
			throw new Error('Server returned an unexpected doorbell settings response.');
		}
		return result.value;
	}

	async setDoorbellSettings(
		sourceId: string,
		update: {
			autoReply?: { enabled: boolean; fileId: string; timeoutSecs: number };
			talkAndReplyVolume?: number;
			visitorVolume?: number;
			speakerVolume?: number;
			buttonSoundEnabled?: boolean;
			indicatorLedEnabled?: boolean;
		}
	): Promise<DoorbellSettingsResult> {
		const command = create(CameraControlCommandSchema, {
			action: {
				case: 'setDoorbellSettings',
				value: create(SetDoorbellSettingsSchema, {
					sourceId,
					...(update.autoReply
						? { autoReply: create(DoorbellAutoReplySchema, update.autoReply) }
						: {}),
					...(update.talkAndReplyVolume !== undefined
						? { talkAndReplyVolume: update.talkAndReplyVolume }
						: {}),
					...(update.visitorVolume !== undefined ? { visitorVolume: update.visitorVolume } : {}),
					...(update.speakerVolume !== undefined ? { speakerVolume: update.speakerVolume } : {}),
					...(update.buttonSoundEnabled !== undefined
						? { buttonSoundEnabled: update.buttonSoundEnabled }
						: {}),
					...(update.indicatorLedEnabled !== undefined
						? { indicatorLedEnabled: update.indicatorLedEnabled }
						: {})
				})
			}
		});
		const result = await this.request({ case: 'cameraControlCommand', value: command });
		if (result.case !== 'doorbellSettingsResult') {
			throw new Error('Server returned an unexpected doorbell settings response.');
		}
		return result.value;
	}

	async getChimeSettings(sourceId: string, chimeId?: string): Promise<ChimeSettingsResult> {
		const command = create(CameraControlCommandSchema, {
			action: {
				case: 'getChimeSettings',
				value: create(GetChimeSettingsSchema, {
					sourceId,
					...(chimeId ? { chimeId } : {})
				})
			}
		});
		const result = await this.request({ case: 'cameraControlCommand', value: command });
		if (result.case !== 'chimeSettingsResult') {
			throw new Error('Server returned an unexpected chime settings response.');
		}
		return result.value;
	}

	async setChimeSettings(
		sourceId: string,
		update: {
			chimeId?: string;
			volume?: number;
			ledEnabled?: boolean;
			silentSecs?: number;
			hardwiredChimeType?: HardwiredChimeType;
		}
	): Promise<ChimeSettingsResult> {
		const command = create(CameraControlCommandSchema, {
			action: {
				case: 'setChimeSettings',
				value: create(SetChimeSettingsSchema, {
					sourceId,
					...(update.chimeId ? { chimeId: update.chimeId } : {}),
					...(update.volume !== undefined ? { volume: update.volume } : {}),
					...(update.ledEnabled !== undefined ? { ledEnabled: update.ledEnabled } : {}),
					...(update.silentSecs !== undefined ? { silentSecs: update.silentSecs } : {}),
					...(update.hardwiredChimeType !== undefined
						? { hardwiredChimeType: update.hardwiredChimeType }
						: {})
				})
			}
		});
		const result = await this.request({ case: 'cameraControlCommand', value: command });
		if (result.case !== 'chimeSettingsResult') {
			throw new Error('Server returned an unexpected chime settings response.');
		}
		return result.value;
	}

	private async ptzRequest(command: import('./proto/webrtc_pb').PtzCommand) {
		const envelope = create(CameraControlCommandSchema, {
			action: { case: 'ptz', value: command }
		});
		const result = await this.request({ case: 'cameraControlCommand', value: envelope });
		if (result.case !== 'ptzResult' || result.value.sourceId !== command.sourceId) {
			throw new Error('Server returned an unexpected PTZ response.');
		}
		return result.value;
	}

	private async exportJobRequest(
		command: import('./proto/webrtc_pb').ExportCommand
	): Promise<MediaExportJob> {
		const result = await this.request({ case: 'exportCommand', value: command });
		if (result.case !== 'exportJob') {
			throw new Error('Server returned an unexpected export job response.');
		}
		return mediaExportJob(result.value);
	}

	async setCameraManufacturer(
		sourceId: string,
		manufacturer: string | null
	): Promise<string | null> {
		const update = create(OptionalStringUpdateSchema, {
			value:
				manufacturer === null
					? { case: 'clear', value: true }
					: { case: 'set', value: manufacturer }
		});
		const command = create(CameraControlCommandSchema, {
			action: {
				case: 'setManufacturer',
				value: create(SetCameraManufacturerSchema, { sourceId, manufacturer: update })
			}
		});
		const result = await this.request({ case: 'cameraControlCommand', value: command });
		if (result.case !== 'cameraManufacturerResult') {
			throw new Error('Server returned an unexpected manufacturer response.');
		}
		return result.value.manufacturer ?? null;
	}

	async getLoggingSettings(signal?: AbortSignal): Promise<LoggingSettings> {
		return this.#system.getLoggingSettings(signal);
	}

	async setLoggingFilter(filter: string): Promise<LoggingSettings> {
		return this.#system.setLoggingFilter(filter);
	}

	async restartServer(): Promise<void> {
		return this.#system.restartServer();
	}

	async checkForUpdates(channel?: 'release' | 'main'): Promise<UpdateCheckResult> {
		return this.#system.checkForUpdates(channel);
	}

	async setUpdateSettings(
		channel: 'release' | 'main' | undefined,
		mode: SupervisorUpdateMode
	): Promise<SetUpdateSettingsResult> {
		return this.#system.setUpdateSettings(channel, mode);
	}

	async applyUpdate(channel?: 'release' | 'main'): Promise<ApplyUpdateResult> {
		return this.#system.applyUpdate(channel);
	}

	async revealAccessKey(): Promise<string> {
		return this.#system.revealAccessKey();
	}

	async rotateAccessKey(): Promise<string> {
		return this.#system.rotateAccessKey();
	}

	async getAccessSession(): Promise<AccessSession> {
		const command = create(ServerCommandSchema, {
			action: { case: 'getAccessSession', value: create(GetAccessSessionSchema) }
		});
		const result = await this.request({ case: 'serverCommand', value: command });
		if (result.case !== 'accessSessionResult' || !result.value.current) {
			throw new Error('Server returned an unexpected access session response.');
		}
		return accessSession(result.value.current);
	}

	async listAccessCredentials(): Promise<AccessCredential[]> {
		const command = create(ServerCommandSchema, {
			action: {
				case: 'listAccessCredentials',
				value: create(ListAccessCredentialsSchema)
			}
		});
		const result = await this.request({ case: 'serverCommand', value: command });
		if (result.case !== 'accessCredentialResult' || result.value.accessKey !== undefined) {
			throw new Error('Server returned an unexpected access credential response.');
		}
		return result.value.credentials.map(accessCredential);
	}

	async createAccessCredential(input: AccessCredentialInput): Promise<IssuedAccessCredential> {
		const command = create(ServerCommandSchema, {
			action: {
				case: 'createAccessCredential',
				value: create(CreateAccessCredentialSchema, {
					name: input.name,
					description: input.description || undefined,
					role: protoAccessRole(input.role),
					expiresAtMs: input.expiresAtMs === undefined ? undefined : BigInt(input.expiresAtMs)
				})
			}
		});
		return this.issuedAccessCredential(command);
	}

	async rotateAccessCredential(credentialId: string): Promise<IssuedAccessCredential> {
		const command = create(ServerCommandSchema, {
			action: {
				case: 'rotateAccessCredential',
				value: create(RotateAccessCredentialSchema, { credentialId })
			}
		});
		return this.issuedAccessCredential(command);
	}

	async setAccessCredentialEnabled(
		credentialId: string,
		enabled: boolean
	): Promise<AccessCredential> {
		const command = create(ServerCommandSchema, {
			action: {
				case: 'setAccessCredentialEnabled',
				value: create(SetAccessCredentialEnabledSchema, { credentialId, enabled })
			}
		});
		return this.accessCredentialMutation(command);
	}

	async revokeAccessCredential(credentialId: string): Promise<AccessCredential> {
		const command = create(ServerCommandSchema, {
			action: {
				case: 'revokeAccessCredential',
				value: create(RevokeAccessCredentialSchema, { credentialId })
			}
		});
		return this.accessCredentialMutation(command);
	}

	async listAccessSessions(): Promise<AccessSession[]> {
		const command = create(ServerCommandSchema, {
			action: { case: 'listAccessSessions', value: create(ListAccessSessionsSchema) }
		});
		const result = await this.request({ case: 'serverCommand', value: command });
		if (result.case !== 'accessSessionResult') {
			throw new Error('Server returned an unexpected access session list.');
		}
		return result.value.sessions.map(accessSession);
	}

	async revokeAccessSession(sessionId: string): Promise<void> {
		const command = create(ServerCommandSchema, {
			action: {
				case: 'revokeAccessSession',
				value: create(RevokeAccessSessionSchema, { sessionId })
			}
		});
		const result = await this.request({ case: 'serverCommand', value: command });
		if (result.case !== 'accessSessionResult') {
			throw new Error('Server did not acknowledge session revocation.');
		}
	}

	async listAccessAudit(limit = 100): Promise<AccessAuditEvent[]> {
		const command = create(ServerCommandSchema, {
			action: {
				case: 'listAccessAudit',
				value: create(ListAccessAuditSchema, { limit })
			}
		});
		const result = await this.request({ case: 'serverCommand', value: command });
		if (result.case !== 'accessAuditResult') {
			throw new Error('Server returned an unexpected access audit response.');
		}
		return result.value.events.map(accessAuditEvent);
	}

	async getCameraCatalog(): Promise<CameraCatalogInfo> {
		const command = create(CameraConfigurationCommandSchema, {
			action: { case: 'getCatalog', value: create(GetCameraCatalogSchema) }
		});
		const result = await this.request({ case: 'cameraConfigurationCommand', value: command });
		if (result.case !== 'cameraCatalogInfo') {
			throw new Error('Server returned an unexpected camera catalog response.');
		}
		return cameraCatalogInfo(result.value);
	}

	async getCameraOnboardingDefaults(): Promise<CameraOnboardingDefaults> {
		const command = create(CameraConfigurationCommandSchema, {
			action: {
				case: 'getOnboardingDefaults',
				value: create(GetCameraOnboardingDefaultsSchema)
			}
		});
		const result = await this.request({ case: 'cameraConfigurationCommand', value: command });
		if (result.case !== 'cameraOnboardingDefaults') {
			throw new Error('Server returned an unexpected camera onboarding defaults response.');
		}
		return {
			username_configured: result.value.usernameConfigured,
			password_configured: result.value.passwordConfigured,
			networks: result.value.networks.map((network) => ({
				cidr: network.cidr,
				interface_name: network.interfaceName,
				preferred: network.preferred
			}))
		};
	}

	async searchCameraCatalog(
		query: string,
		options: { limit?: number; ip?: string } = {}
	): Promise<CameraCatalogCamera[]> {
		const command = create(CameraConfigurationCommandSchema, {
			action: {
				case: 'searchCatalog',
				value: create(SearchCameraCatalogSchema, {
					query,
					limit: options.limit,
					ip: options.ip
				})
			}
		});
		const result = await this.request({ case: 'cameraConfigurationCommand', value: command });
		if (result.case !== 'cameraCatalogSearchResult') {
			throw new Error('Server returned an unexpected camera catalog search response.');
		}
		return result.value.cameras.map(cameraCatalogCamera);
	}

	async discoverCameras(
		networks: string[],
		options: {
			signal?: AbortSignal;
			onProgress?: (cameras: DiscoveredCameraSettings[]) => void;
		} = {}
	): Promise<DiscoveredCameraSettings[]> {
		if (options.signal?.aborted) throw timelineAbortError();
		const discoveryId = `camera-discovery-${Date.now()}-${this.#nextStoredId++}`;
		const command = create(CameraConfigurationCommandSchema, {
			action: {
				case: 'discover',
				value: create(DiscoverCamerasSchema, { networks, discoveryId })
			}
		});
		let stopped = false;
		const completion = this.request(
			{ case: 'cameraConfigurationCommand', value: command },
			discoveryTimeoutMs
		);
		void completion.catch(() => {});
		let rejectAborted!: (error: Error) => void;
		const aborted = new Promise<never>((_, reject) => (rejectAborted = reject));
		const abort = () => {
			if (stopped) return;
			stopped = true;
			void this.cancelCameraDiscovery(discoveryId).catch(() => {});
			rejectAborted(timelineAbortError());
		};
		options.signal?.addEventListener('abort', abort, { once: true });
		const poll = (async () => {
			while (!stopped) {
				await new Promise((resolve) => setTimeout(resolve, 150));
				if (stopped) return;
				try {
					const snapshot = await this.getCameraDiscovery(discoveryId);
					options.onProgress?.(discoveredCameras(snapshot));
					if (snapshot.complete || snapshot.cancelled) return;
				} catch {
					// The first poll may arrive before the background handler registers its task.
				}
			}
		})();
		let result: Awaited<typeof completion>;
		try {
			result = await Promise.race([completion, aborted]);
		} finally {
			stopped = true;
			options.signal?.removeEventListener('abort', abort);
			await poll;
		}
		if (result.case !== 'cameraDiscoveryResult') {
			throw new Error('Server returned an unexpected camera discovery response.');
		}
		const cameras = discoveredCameras(result.value);
		options.onProgress?.(cameras);
		return cameras;
	}

	private async getCameraDiscovery(discoveryId: string) {
		const command = create(CameraConfigurationCommandSchema, {
			action: {
				case: 'getDiscovery',
				value: create(GetCameraDiscoverySchema, { discoveryId })
			}
		});
		const result = await this.request({ case: 'cameraConfigurationCommand', value: command });
		if (result.case !== 'cameraDiscoveryResult') {
			throw new Error('Server returned an unexpected camera discovery progress response.');
		}
		return result.value;
	}

	private async cancelCameraDiscovery(discoveryId: string): Promise<void> {
		const command = create(CameraConfigurationCommandSchema, {
			action: {
				case: 'cancelDiscovery',
				value: create(CancelCameraDiscoverySchema, { discoveryId })
			}
		});
		await this.request({ case: 'cameraConfigurationCommand', value: command });
	}

	async probeCameraStreams(input: {
		ip: string;
		username: string;
		password: string;
		onvif_port: number | null;
		main_rtsp_url?: string | null;
		sub_rtsp_url?: string | null;
		transport?: CameraTransport;
		query_onvif?: boolean;
	}): Promise<CameraStreamProbeResult> {
		const command = create(CameraConfigurationCommandSchema, {
			action: {
				case: 'probeStreams',
				value: create(ProbeCameraStreamsSchema, {
					ip: input.ip,
					username: input.username,
					password: input.password,
					onvifPort: input.onvif_port ?? undefined,
					mainRtspUrl: input.main_rtsp_url ?? undefined,
					subRtspUrl: input.sub_rtsp_url ?? undefined,
					transport: input.transport === undefined ? undefined : protoTransport(input.transport),
					queryOnvif: input.query_onvif
				})
			}
		});
		const result = await this.request(
			{ case: 'cameraConfigurationCommand', value: command },
			streamProbeTimeoutMs
		);
		if (result.case !== 'cameraStreamProbeResult') {
			throw new Error('Server returned an unexpected camera stream probe response.');
		}
		return {
			main_rtsp_url: result.value.mainRtspUrl ?? null,
			sub_rtsp_url: result.value.subRtspUrl ?? null,
			onvif_port: result.value.onvifPort ?? null,
			manufacturer: result.value.manufacturer ?? null,
			model: result.value.model ?? null,
			firmware_version: result.value.firmwareVersion ?? null,
			serial_number: result.value.serialNumber ?? null,
			hardware_id: result.value.hardwareId ?? null,
			profiles: result.value.profiles.map(healthProfile),
			streams: result.value.streams.map((stream) => ({
				stream: stream.stream === 'sub' ? 'sub' : 'main',
				verified: stream.verified,
				codec: stream.codec ?? null,
				resolution: stream.resolution ?? null,
				declared_fps: stream.declaredFps ?? null,
				frames_received: stream.framesReceived,
				keyframe_received: stream.keyframeReceived,
				elapsed_ms: Number(stream.elapsedMs),
				error: stream.error ?? null
			})),
			onvif_error: result.value.onvifError ?? null
		};
	}

	async probeCameraLogin(sourceId: string): Promise<CameraLoginProbeResult> {
		const command = create(CameraConfigurationCommandSchema, {
			action: {
				case: 'probeLogin',
				value: create(ProbeCameraLoginSchema, { sourceId })
			}
		});
		const result = await this.request(
			{ case: 'cameraConfigurationCommand', value: command },
			loginProbeTimeoutMs
		);
		if (result.case !== 'cameraLoginProbeResult') {
			throw new Error('Server returned an unexpected camera login probe response.');
		}
		return {
			source_id: result.value.sourceId,
			ok: result.value.ok,
			method: cameraLoginProbeMethodText(result.value.method),
			failure_kind: cameraLoginProbeFailureKindText(result.value.ok, result.value.failureKind),
			summary: result.value.summary,
			elapsed_ms: Number(result.value.elapsedMs)
		};
	}

	async getCameraSettings(): Promise<CameraSettings[]> {
		const result = await this.getCameraConfigurationCollection();
		return result.value.cameras.map((camera) => ({
			...cameraSettings(camera),
			configuration_revision: result.value.configurationRevision
		}));
	}

	private async getCameraConfigurationCollection() {
		const command = create(CameraConfigurationCommandSchema, {
			action: { case: 'get', value: create(GetCameraConfigurationsSchema) }
		});
		const result = await this.request({ case: 'cameraConfigurationCommand', value: command });
		if (result.case !== 'cameraConfigurationResult') {
			throw new Error('Server returned an unexpected camera configuration response.');
		}
		return result;
	}

	async getConfigurationSnapshot(): Promise<ConfigurationSnapshot> {
		return this.#configuration.getSnapshot();
	}

	async saveConfigurationTemplate(
		expectedConfigurationRevision: string,
		template: ConfigurationTemplate,
		expectedTemplateVersion?: number
	): Promise<ConfigurationTemplate> {
		return this.#configuration.saveTemplate(
			expectedConfigurationRevision,
			template,
			expectedTemplateVersion
		);
	}

	async duplicateConfigurationTemplate(
		expectedConfigurationRevision: string,
		templateId: string,
		name: string
	): Promise<ConfigurationTemplate> {
		return this.#configuration.duplicateTemplate(expectedConfigurationRevision, templateId, name);
	}

	async deleteConfigurationTemplate(
		expectedConfigurationRevision: string,
		templateId: string
	): Promise<ConfigurationSnapshot> {
		return this.#configuration.deleteTemplate(expectedConfigurationRevision, templateId);
	}

	async planConfigurationChange(request: ConfigurationPlanRequest): Promise<ConfigurationPlan> {
		return this.#configuration.plan(request);
	}

	async applyConfigurationPlan(
		planId: string,
		expectedConfigurationRevision: string
	): Promise<ConfigurationApplyResult> {
		return this.#configuration.apply(planId, expectedConfigurationRevision);
	}

	async exportConfigurationTemplates(templateIds: string[] = []): Promise<string> {
		return this.#configuration.exportTemplates(templateIds);
	}

	async previewConfigurationTemplateImport(
		expectedConfigurationRevision: string,
		documentJson: string
	): Promise<ConfigurationTemplateImportPreview> {
		return this.#configuration.previewImport(expectedConfigurationRevision, documentJson);
	}

	async applyConfigurationTemplateImport(
		previewId: string,
		expectedConfigurationRevision: string
	): Promise<ConfigurationSnapshot> {
		return this.#configuration.applyImport(previewId, expectedConfigurationRevision);
	}

	async updateCamera(
		ip: string,
		update: CameraSettingsUpdate
	): Promise<CameraSettingsUpdateResponse> {
		const expectedConfigurationRevision =
			update.expected_configuration_revision ??
			(await this.getCameraConfigurationCollection()).value.configurationRevision;
		const payload = create(UpdateCameraConfigurationSchema, {
			ip,
			expectedConfigurationRevision,
			displayName: stringPatch(update, 'display_name'),
			manufacturer: stringPatch(update, 'manufacturer'),
			username: update.username,
			password: update.password,
			onvifPort: numberPatch(update, 'onvif_port'),
			httpPort: numberPatch(update, 'http_port'),
			mainRtspUrl: stringPatch(update, 'main_rtsp_url'),
			subRtspUrl: stringPatch(update, 'sub_rtsp_url'),
			uid: stringPatch(update, 'uid'),
			backend: update.backend === undefined ? undefined : protoBackend(update.backend),
			transport: update.transport === undefined ? undefined : protoTransport(update.transport),
			recordGenericMotionEvents: update.record_generic_motion_events,
			recordingMode:
				update.recording_mode === undefined
					? undefined
					: protoCameraRecordingMode(update.recording_mode),
			eventRecordingDurationSecs: update.event_recording_duration_secs,
			recordedAudio: protoRecordedAudioSettings(update.recorded_audio),
			liveAudio: protoLiveAudioSettings(update.live_audio),
			eventPreRecordingDurationSecs: update.event_pre_recording_duration_secs,
			eventRecordingStream:
				update.event_recording_stream === undefined
					? undefined
					: update.event_recording_stream === 'sub'
						? ProtoEventRecordingStream.SUB
						: ProtoEventRecordingStream.MAIN
		});
		const command = create(CameraConfigurationCommandSchema, {
			action: { case: 'update', value: payload }
		});
		const result = await this.request({ case: 'cameraConfigurationCommand', value: command });
		if (result.case !== 'cameraConfigurationResult' || !result.value.camera) {
			throw new Error('Server returned an unexpected camera configuration response.');
		}
		return {
			camera: {
				...cameraSettings(result.value.camera),
				configuration_revision: result.value.configurationRevision
			},
			restart_required: result.value.restartRequired,
			configuration_revision: result.value.configurationRevision
		};
	}

	async removeCamera(ip: string, expectedConfigurationRevision?: string): Promise<void> {
		if (!expectedConfigurationRevision) {
			expectedConfigurationRevision = (await this.getCameraConfigurationCollection()).value
				.configurationRevision;
		}
		const command = create(CameraConfigurationCommandSchema, {
			action: {
				case: 'remove',
				value: create(RemoveCameraConfigurationSchema, {
					ip,
					expectedConfigurationRevision
				})
			}
		});
		const result = await this.request({ case: 'cameraConfigurationCommand', value: command });
		if (result.case !== 'cameraConfigurationResult' || !result.value.removed) {
			throw new Error('Server did not confirm camera removal.');
		}
		const updated = removeKnownCamera(this.#serverCapabilities, ip);
		if (updated) this.#serverCapabilities = updated;
	}

	async updateRuntimeConfiguration(
		update: SettingsConfigUpdate
	): Promise<SettingsConfigUpdateResponse> {
		return this.#system.updateRuntimeConfiguration(update);
	}

	async getRuntimeConfiguration(signal?: AbortSignal): Promise<SanitizedConfig> {
		return this.#system.getRuntimeConfiguration(signal);
	}

	async storageVolumes(command: import('./proto/webrtc_pb').StorageVolumeCommand) {
		return this.#system.storageVolumes(command);
	}
	async archive(command: import('./proto/webrtc_pb').ArchiveCommand) {
		return this.#system.archive(command);
	}

	async probeStorage(path: string): Promise<StorageWriteProbe> {
		return this.#system.probeStorage(path);
	}

	async close(): Promise<void> {
		this.#eventSubscriptions.clear();
		const sessionId = this.release();
		if (sessionId !== null) await deleteSession(sessionId, this.#accessKey);
	}

	closeOnPageHide(): void {
		const sessionId = this.release();
		if (sessionId === null) return;
		void deleteSession(sessionId, this.#accessKey, { keepalive: true }).catch(() => undefined);
	}

	async queryStoredTimeline(options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> {
		if (options.signal?.aborted) throw timelineAbortError();
		const queryId = `timeline-${this.#nextStoredId++}`;
		const completed = new Promise<StoredTimelineResult>((resolve, reject) => {
			const timeout = setTimeout(() => {
				this.#timelinePending.delete(queryId);
				reject(new Error('Stored timeline query timed out.'));
			}, controlTimeoutMs);
			this.#timelinePending.set(queryId, {
				ranges: [],
				events: [],
				pages: new Set(),
				attachments: new Map(),
				onPage: options.onPage,
				resolve,
				reject,
				timeout
			});
		});
		// Pre-attach rejection handler because this.request may fail after completed already rejected.
		void completed.catch(() => undefined);
		let awaitingDelivery = false;
		let aborted = false;
		const abort = () => {
			aborted = true;
			const pending = this.#timelinePending.get(queryId);
			if (pending) {
				clearTimeout(pending.timeout);
				this.#timelinePending.delete(queryId);
				if (awaitingDelivery) pending.reject(timelineAbortError());
			}
			void this.cancelStoredTimelineQuery(queryId).catch(() => undefined);
		};
		options.signal?.addEventListener('abort', abort, { once: true });
		try {
			const command = create(StoredMediaCommandSchema, {
				action: {
					case: 'queryTimeline',
					value: create(QueryStoredMediaTimelineSchema, {
						queryId,
						sourceIds: [...options.sourceIds],
						startTime: timestampFromDate(new Date(options.startMs)),
						endTime: timestampFromDate(new Date(options.endMs)),
						payloadTypes: [],
						availabilityBucket:
							options.availabilityBucketMs && options.availabilityBucketMs > 0
								? durationFromMs(options.availabilityBucketMs)
								: undefined,
						channel: DataChannelKind.RELIABLE_DATA,
						omitAvailability: options.includeAvailability === false,
						events: options.includeEvents
							? create(StoredMediaEventQuerySchema, {
									eventTypes: [...(options.eventTypes ?? [])],
									includeAttachments: options.includeAttachments
								})
							: undefined
					})
				}
			});
			const result = await this.request({ case: 'storedMediaCommand', value: command });
			if (
				result.case !== 'storedMediaQueryDelivery' ||
				result.value.queryId !== queryId ||
				result.value.channel !== DataChannelKind.RELIABLE_DATA
			) {
				throw new Error('Server returned an unexpected stored timeline response.');
			}
			if (aborted) throw timelineAbortError();
			awaitingDelivery = true;
			if (options.signal?.aborted) abort();
			return await completed;
		} catch (error) {
			const pending = this.#timelinePending.get(queryId);
			if (pending) clearTimeout(pending.timeout);
			this.#timelinePending.delete(queryId);
			throw error;
		} finally {
			options.signal?.removeEventListener('abort', abort);
		}
	}

	private async cancelStoredTimelineQuery(queryId: string): Promise<void> {
		const command = create(StoredMediaCommandSchema, {
			action: {
				case: 'cancelTimelineQuery',
				value: create(CancelStoredMediaTimelineQuerySchema, { queryId })
			}
		});
		await this.request({ case: 'storedMediaCommand', value: command });
	}

	private async cancelEventSearchQuery(queryId: string): Promise<void> {
		const command = create(EventSearchCommandSchema, {
			action: {
				case: 'cancelQuery',
				value: create(CancelEventSearchQuerySchema, { queryId })
			}
		});
		await this.request({ case: 'eventSearchCommand', value: command });
	}

	private async cancelEventSearchMedia(transferId: string): Promise<void> {
		const command = create(EventSearchCommandSchema, {
			action: {
				case: 'cancelMedia',
				value: create(CancelEventSearchMediaSchema, { transferId })
			}
		});
		await this.request({ case: 'eventSearchCommand', value: command });
	}

	private async refillStoredMedia(
		storedMediaId: string,
		playbackTimeMs: number,
		beforeSend?: () => void
	): Promise<StoredMediaState> {
		const command = create(StoredMediaCommandSchema, {
			action: {
				case: 'refill',
				value: create(RefillStoredMediaSchema, {
					storedMediaId,
					playbackTime: timestampFromDate(new Date(playbackTimeMs))
				})
			}
		});
		const result = await this.request(
			{ case: 'storedMediaCommand', value: command },
			controlTimeoutMs,
			undefined,
			undefined,
			beforeSend
		);
		if (result.case !== 'storedMediaState') {
			throw new Error('Server returned an unexpected stored media refill response.');
		}
		return result.value;
	}

	private async seekStoredMedia(
		storedMediaId: string,
		timestampMs: number,
		beforeSend?: () => void
	): Promise<StoredMediaState> {
		const command = create(StoredMediaCommandSchema, {
			action: {
				case: 'seek',
				value: create(SeekStoredMediaSchema, {
					storedMediaId,
					timestamp: timestampFromDate(new Date(timestampMs))
				})
			}
		});
		const result = await this.request(
			{ case: 'storedMediaCommand', value: command },
			controlTimeoutMs,
			undefined,
			undefined,
			beforeSend
		);
		if (result.case !== 'storedMediaState') {
			throw new Error('Server returned an unexpected stored media seek response.');
		}
		return result.value;
	}

	private async updateStoredMediaPlayback(
		storedMediaId: string,
		playing: boolean | undefined,
		playbackRate: number | undefined,
		mode: StoredMediaMode | undefined,
		recordedAudioPreview?: RecordedAudioPreview,
		beforeSend?: () => void
	): Promise<StoredMediaState> {
		const command = create(StoredMediaCommandSchema, {
			action: {
				case: 'setPlayback',
				value: create(SetStoredMediaPlaybackSchema, {
					storedMediaId,
					playing,
					playbackRate,
					mode,
					recordedAudioPreview
				})
			}
		});
		const result = await this.request(
			{ case: 'storedMediaCommand', value: command },
			controlTimeoutMs,
			undefined,
			undefined,
			beforeSend
		);
		if (result.case !== 'storedMediaState') {
			throw new Error('Server returned an unexpected stored media playback response.');
		}
		return result.value;
	}

	private async closeStoredMedia(storedMediaId: string): Promise<void> {
		const playback = this.#playbacks.get(storedMediaId);
		this.#playbacks.delete(storedMediaId);
		try {
			const command = create(StoredMediaCommandSchema, {
				action: {
					case: 'close',
					value: create(CloseStoredMediaSchema, { storedMediaId })
				}
			});
			await this.request({ case: 'storedMediaCommand', value: command });
		} finally {
			playback?.dispose();
		}
	}

	private assertAccessReady(): void {
		if (this.#accessState.status === 'checking' && this.#accessState.session)
			throw new Error('The session is reconnecting. Wait for access to be confirmed.');
	}

	private async connectForRequest(signal?: AbortSignal, admit?: () => void): Promise<void> {
		this.assertAccessReady();
		admit?.();
		signal?.throwIfAborted();
		const generation = this.#transportGeneration;
		await this.connect();
		if (generation !== this.#transportGeneration)
			throw new Error('The control connection changed before the command was sent.');
		this.assertAccessReady();
		admit?.();
		signal?.throwIfAborted();
	}

	private async request(
		command: Request['command'],
		timeoutMs = controlTimeoutMs,
		options?: { signal?: AbortSignal; admit?: () => void; onSent?: () => void } | AbortSignal,
		admit?: () => void,
		beforeSend?: () => void
	) {
		const signal =
			options && typeof options === 'object' && 'signal' in options
				? options.signal
				: (options as AbortSignal | undefined);
		const effectiveAdmit =
			options && typeof options === 'object' && 'admit' in options ? options.admit : admit;
		const onSent =
			options && typeof options === 'object' && 'onSent' in options ? options.onSent : beforeSend;
		await this.connectForRequest(signal, effectiveAdmit);
		effectiveAdmit?.();
		signal?.throwIfAborted();
		const channel = this.#controlChannel;
		if (!channel || channel.readyState !== 'open') {
			throw new Error('WebRTC control channel is unavailable.');
		}
		onSent?.();
		const requestId = this.#nextRequestId;
		this.#nextRequestId += 2n;
		const response = new Promise<ControlResponse>((resolve, reject) => {
			const timeout = setTimeout(() => {
				this.#pending.delete(requestId);
				reject(new Error('WebRTC control request timed out.'));
			}, timeoutMs);
			this.#pending.set(requestId, { resolve, reject, timeout });
		});
		const abort = () => {
			const pending = this.#pending.get(requestId);
			if (!pending) return;
			clearTimeout(pending.timeout);
			this.#pending.delete(requestId);
			pending.reject(signal?.reason ?? timelineAbortError());
		};
		signal?.addEventListener('abort', abort, { once: true });
		const envelope = create(ControlEnvelopeSchema, {
			message: {
				case: 'request',
				value: create(RequestSchema, { requestId, command })
			}
		});
		try {
			channel.send(toBinary(ControlEnvelopeSchema, envelope));
			onSent?.();
			const reply = await response;
			if (reply.result.case === 'error') {
				throw controlResponseError(command, reply.result.value);
			}
			if (reply.result.case !== 'ok') throw new Error('Server returned an empty control response.');
			return reply.result.value.result;
		} finally {
			signal?.removeEventListener('abort', abort);
			const pending = this.#pending.get(requestId);
			if (pending) {
				clearTimeout(pending.timeout);
				this.#pending.delete(requestId);
			}
		}
	}

	private async issuedAccessCredential(
		command: ReturnType<typeof create<typeof ServerCommandSchema>>
	): Promise<IssuedAccessCredential> {
		const result = await this.request({ case: 'serverCommand', value: command });
		if (
			result.case !== 'accessCredentialResult' ||
			result.value.credentials.length !== 1 ||
			!result.value.accessKey
		) {
			throw new Error('Server did not return the issued access credential.');
		}
		return {
			credential: accessCredential(result.value.credentials[0]!),
			accessKey: result.value.accessKey
		};
	}

	private async accessCredentialMutation(
		command: ReturnType<typeof create<typeof ServerCommandSchema>>
	): Promise<AccessCredential> {
		const result = await this.request({ case: 'serverCommand', value: command });
		if (
			result.case !== 'accessCredentialResult' ||
			result.value.credentials.length !== 1 ||
			result.value.accessKey !== undefined
		) {
			throw new Error('Server returned an unexpected access credential mutation.');
		}
		return accessCredential(result.value.credentials[0]!);
	}
	private connect(): Promise<void> {
		if (this.#controlChannel?.readyState === 'open') return Promise.resolve();
		if (this.#connecting) return this.#connecting;
		const attempt = this.connectNow().finally(() => {
			if (this.#connecting === attempt) this.#connecting = null;
		});
		this.#connecting = attempt;
		return attempt;
	}

	private async connectNow(): Promise<void> {
		const generation = this.#transportGeneration;
		const credential = this.#accessKey;
		const previous = this.#previousSession;
		const peer = createPeerConnection();
		this.#peer = peer;
		const control = this.openControlChannels(peer);
		const opening = watchControlOpening(control, () => this.controlTransportLost(peer));
		try {
			if (previous && credential && typeof credential !== 'string') {
				await this.externalAuthentication.discover();
				if (this.externalAuthentication.credential?.csrfToken !== credential.csrfToken)
					throw new ApiRequestError(401, 'The browser session is no longer active.');
			}
			const offer = await peer.createOffer();
			await peer.setLocalDescription(offer);
			if (peer !== this.#peer) throw new Error('The control connection changed during setup.');
			if (!peer.localDescription) throw new Error('WebRTC offer is unavailable.');
			const session = previous
				? await createSession(peer.localDescription, credential, previous)
				: await createSession(peer.localDescription, credential);
			if (peer !== this.#peer) {
				await deleteSession(session.session_id, credential);
				throw new Error('The control connection changed during setup.');
			}
			this.#previousSession = undefined;
			this.#sessionId = session.session_id;
			await peer.setRemoteDescription({
				type: session.answer.type as RTCSdpType,
				sdp: session.answer.sdp
			});
			if (control.readyState !== 'open') {
				const openingError = await opening.opened;
				if (openingError) throw openingError;
			}
		} catch (error) {
			if (peer !== this.#peer) throw error;
			const sessionId = this.releaseTransport(true);
			if (sessionId !== null) {
				await deleteSession(sessionId, credential).catch(() => undefined);
			}
			if (generation === this.#transportGeneration) this.publishConnectionError(error);
			throw error;
		} finally {
			opening.close();
		}
	}

	private openControlChannels(peer: RTCPeerConnection): RTCDataChannel {
		const control = peer.createDataChannel('control-channel', {
			negotiated: true,
			id: 0,
			ordered: true
		});
		const reliable = peer.createDataChannel('reliable-data', {
			negotiated: true,
			id: 1,
			ordered: true
		});
		const unreliable = peer.createDataChannel('unreliable-data', {
			negotiated: true,
			id: 2,
			ordered: false,
			maxRetransmits: 0
		});
		const storedMedia = peer.createDataChannel('stored-media', {
			negotiated: true,
			id: 3,
			ordered: false
		});
		const storedMediaScrub = peer.createDataChannel('stored-media-scrub', {
			negotiated: true,
			id: 4,
			ordered: false,
			maxRetransmits: 2
		});
		control.binaryType = 'arraybuffer';
		reliable.binaryType = 'arraybuffer';
		unreliable.binaryType = 'arraybuffer';
		storedMedia.binaryType = 'arraybuffer';
		storedMediaScrub.binaryType = 'arraybuffer';
		this.#controlChannel = control;
		this.#reliableChannel = reliable;
		this.#unreliableChannel = unreliable;
		this.#storedMediaChannel = storedMedia;
		this.#storedMediaScrubChannel = storedMediaScrub;

		control.onmessage = (event) => {
			if (peer === this.#peer) this.receive(event);
		};
		reliable.onmessage = (event) => {
			if (peer === this.#peer) this.receiveData(event);
		};
		storedMedia.onmessage = (event) => {
			if (peer === this.#peer) this.receiveData(event);
		};
		storedMedia.onclose = () => {
			if (this.#storedMediaChannel === storedMedia) this.#storedMediaChannel = null;
		};
		storedMediaScrub.onmessage = (event) => {
			if (peer === this.#peer) this.receiveData(event);
		};
		storedMediaScrub.onclose = () => {
			if (this.#storedMediaScrubChannel === storedMediaScrub) this.#storedMediaScrubChannel = null;
		};
		reliable.onclose = () => this.controlTransportLost(peer);
		peer.onconnectionstatechange = () => this.handleConnectionStateChange(peer);

		return control;
	}

	private clearDisconnectTimer(): void {
		if (!this.#disconnectTimer) return;
		clearTimeout(this.#disconnectTimer.timer);
		this.#disconnectTimer = null;
	}

	private handleConnectionStateChange(peer: RTCPeerConnection): void {
		if (peer !== this.#peer) return;
		if (peer.connectionState === 'connected') {
			this.clearDisconnectTimer();
			return;
		}
		if (peer.connectionState === 'failed' || peer.connectionState === 'closed') {
			this.clearDisconnectTimer();
			this.controlTransportLost(peer);
			return;
		}
		if (peer.connectionState === 'disconnected' && this.#disconnectTimer?.peer !== peer) {
			this.clearDisconnectTimer();
			const timer = setTimeout(() => {
				if (this.#disconnectTimer?.timer !== timer) return;
				this.#disconnectTimer = null;
				if (peer === this.#peer && peer.connectionState !== 'connected') {
					this.controlTransportLost(peer);
				}
			}, disconnectGraceMs);
			this.#disconnectTimer = { peer, timer };
		}
	}

	private controlTransportLost(peer: RTCPeerConnection): void {
		if (peer !== this.#peer) return;
		this.clearDisconnectTimer();
		const access = this.#accessState;
		const previous = access.status === 'authenticated' ? access.session : null;
		const credential = this.#accessKey;
		const connecting = this.#connecting;
		const generation = ++this.#transportGeneration;
		if (previous && this.#sessionId !== null) {
			this.#previousSession = this.#sessionId;
			// Playback listeners must capture their cursor and preview before transport errors reach them.
			this.publishAccessState({
				status: 'checking',
				session: previous,
				cameraSourceIds: access.cameraSourceIds,
				message: null
			});
			if (generation !== this.#transportGeneration || peer !== this.#peer) return;
		}
		const sessionId = this.releaseTransport(!previous);
		if (!previous || sessionId === null) {
			if (sessionId !== null) void deleteSession(sessionId, credential).catch(() => undefined);
			if (previous || (access.status === 'checking' && access.session))
				this.publishConnectionError(new ApiRequestError(401, 'Sign in again to continue.'));
			return;
		}
		// Session creation checks the current credential and capabilities restore all active watches.
		void (async () => {
			await connecting?.catch(() => undefined);
			if (generation !== this.#transportGeneration || credential !== this.#accessKey) return;
			try {
				await this.getServerCapabilities();
			} catch (error) {
				if (generation === this.#transportGeneration && this.#accessState.status === 'checking')
					this.publishConnectionError(error);
			}
		})();
	}

	private receive(event: MessageEvent): void {
		if (!(event.data instanceof ArrayBuffer)) {
			this.failPending('WebRTC control response was not binary.');
			return;
		}
		let envelope;
		try {
			envelope = fromBinary(ControlEnvelopeSchema, new Uint8Array(event.data));
		} catch {
			this.failPending('WebRTC control response was invalid.');
			return;
		}
		if (envelope.message.case === 'notification') {
			if (envelope.message.value.event.case === 'cameraUpdated') {
				const updated = replaceKnownCamera(
					this.#serverCapabilities,
					envelope.message.value.event.value
				);
				if (updated) this.#serverCapabilities = updated;
				return;
			}
			if (envelope.message.value.event.case === 'initialCapabilities') {
				const capabilities = envelope.message.value.event.value;
				if (
					this.#accessState.status === 'checking' &&
					this.#accessState.session &&
					!capabilities.accessSession
				) {
					const credential = this.#accessKey;
					const refused = this.release();
					if (refused) void deleteSession(refused, credential).catch(() => undefined);
					this.publishConnectionError(
						new ApiRequestError(401, 'The server did not confirm renewed access.')
					);
					return;
				}
				const cameraSourceIds = capabilities.cameras.map((camera) => camera.sourceId).toSorted();
				const previousAccess = this.#accessState;
				const nextSession = capabilities.accessSession
					? accessSession(capabilities.accessSession)
					: null;
				if (workspaceAccessChanged(previousAccess, nextSession, cameraSourceIds))
					this.revokeMediaUrls();
				this.#serverCapabilities = capabilities;
				for (const waiter of this.#capabilityWaiters) {
					clearTimeout(waiter.timeout);
					waiter.resolve(capabilities);
				}
				this.#capabilityWaiters = [];
				this.publishCapabilities(capabilities.capabilityIds);
				if (nextSession) {
					this.publishAccessState({
						status: 'authenticated',
						session: nextSession,
						cameraSourceIds,
						message: null
					});
				}
				void this.#stateStore.handleConnectionOpened();
				void this.#runtimeProfiles.handleConnectionOpened();
				for (const subscription of this.#eventSubscriptions.values()) {
					if (subscription.subscribedGeneration === this.#transportGeneration) continue;
					void this.dispatchSubscribeEvents(subscription);
				}
			}
			if (envelope.message.value.event.case === 'liveEvent') {
				this.dispatchLiveEvent(envelope.message.value.event.value);
				return;
			}
			if (envelope.message.value.event.case === 'liveStreamMetadata') {
				const value = envelope.message.value.event.value;
				const update: LiveStreamMetadataUpdate = {
					sourceId: value.sourceId,
					activeHints: [...value.activeHints],
					audioPresent: value.audioPresent,
					soundActivity: value.soundActivity,
					audioLevelDbov: value.audioLevelDbov,
					updatedAtMs: numeric(value.updatedAtMs)
				};
				for (const listener of this.#liveStreamMetadataListeners) listener(update);
				return;
			}
			if (envelope.message.value.event.case === 'storedMediaState') {
				const state = envelope.message.value.event.value;
				this.#playbacks.get(state.storedMediaId)?.configure(state);
			}
			if (envelope.message.value.event.case === 'stateStoreWatchUpdate') {
				void this.#stateStore.handleWatchUpdate(envelope.message.value.event.value);
			}
			if (envelope.message.value.event.case === 'stateStoreWatchClosed') {
				void this.#stateStore.handleWatchClosed(envelope.message.value.event.value);
			}
			if (envelope.message.value.event.case === 'logStreamEvent') {
				const subscription = this.#logStreamSubscription;
				if (subscription) {
					const mapped = mapProtoLogStreamEvent(envelope.message.value.event.value);
					if (mapped) subscription.onEvent(mapped);
				}
			}
			return;
		}
		if (envelope.message.case !== 'response') return;
		const pending = this.#pending.get(envelope.message.value.requestId);
		if (!pending) return;
		this.#pending.delete(envelope.message.value.requestId);
		clearTimeout(pending.timeout);
		pending.resolve(envelope.message.value);
	}

	private receiveData(event: MessageEvent): void {
		if (!(event.data instanceof ArrayBuffer)) {
			this.failData('WebRTC data message was not binary.');
			return;
		}
		let message;
		try {
			message = fromBinary(MessageSchema, new Uint8Array(event.data));
		} catch {
			this.failData('WebRTC data message was invalid.');
			return;
		}
		if (message.message.case === 'activityAnalytics') {
			const analytics = message.message.value.message;
			if (analytics.case === 'chunk') this.receiveAnalyticsChunk(analytics.value);
			if (analytics.case === 'error') this.failAnalyticsQuery(analytics.value);
			return;
		}
		if (message.message.case === 'eventSearch') {
			const search = message.message.value.message;
			if (search.case === 'result') this.receiveEventSearchResult(search.value);
			if (search.case === 'queryEnd') this.finishEventSearch(search.value);
			if (search.case === 'mediaChunk') this.receiveEventMediaChunk(search.value);
			if (search.case === 'mediaEnd') this.finishEventMedia(search.value);
			if (search.case === 'error') this.failEventSearch(search.value);
			return;
		}
		if (message.message.case === 'storedMediaQuery') {
			const query = message.message.value.message;
			if (query.case === 'page') this.receiveTimelinePage(query.value);
			if (query.case === 'end') this.finishTimelineQuery(query.value);
			return;
		}
		if (message.message.case === 'event') {
			const eventMessage = message.message.value.message;
			if (eventMessage.case === 'attachment') this.receiveTimelineAttachment(eventMessage.value);
			return;
		}
		if (message.message.case === 'export') {
			const exportMessage = message.message.value.message;
			if (exportMessage.case === 'fileChunk') this.receiveExportChunk(exportMessage.value);
			return;
		}
		if (message.message.case === 'cameraSnapshot') {
			const snapshotMessage = message.message.value.message;
			if (snapshotMessage.case === 'chunk') this.receiveSnapshotChunk(snapshotMessage.value);
			return;
		}
		if (message.message.case !== 'storedMedia') return;
		const stored = message.message.value.message;
		if (stored.case === 'initialization') {
			this.#playbacks.get(stored.value.storedMediaId)?.receiveInitialization(stored.value);
		}
		if (stored.case === 'fragment') {
			this.#playbacks.get(stored.value.storedMediaId)?.receiveFragment(stored.value);
		}
		if (stored.case === 'frameStepChunk') {
			this.#playbacks.get(stored.value.storedMediaId)?.receiveFrameStepChunk(stored.value);
		}
		if (stored.case === 'keyFrame') {
			this.#playbacks.get(stored.value.storedMediaId)?.receiveKeyFrame(stored.value);
		}
		if (stored.case === 'timelapseSampleChunk') {
			this.receiveTimelapseSampleChunk(stored.value);
		}
		if (stored.case === 'timelapseSampleEnd') {
			this.finishTimelapseSampleTransfer(stored.value);
		}
	}

	private receiveTimelapseSampleChunk(chunk: TimelapseSampleChunk): void {
		const pending = this.#timelapseTransfers.get(chunk.transferId);
		if (!pending || chunk.chunkCount === 0 || chunk.chunkIndex >= chunk.chunkCount) return;
		const key = tokenHexKey(chunk.sampleToken);
		let sample = pending.samples.get(key);
		if (!sample) {
			const video =
				chunk.configuration?.format?.format.case === 'video'
					? chunk.configuration.format.format.value
					: undefined;
			sample = {
				tokenKey: key,
				actualTimeMs: chunk.actualTime ? timestampDate(chunk.actualTime).getTime() : 0,
				targetPresentationRank: chunk.targetPresentationRank,
				sampleCount: chunk.sampleCount,
				codec: chunk.configuration?.codec?.name ?? '',
				width: video?.width ?? 0,
				height: video?.height ?? 0,
				decoderConfig: video?.decoderConfig ?? new Uint8Array(),
				units: new Map()
			};
			pending.samples.set(key, sample);
		} else if (!sample.codec && chunk.configuration) {
			const video =
				chunk.configuration.format?.format.case === 'video'
					? chunk.configuration.format.format.value
					: undefined;
			sample.codec = chunk.configuration.codec?.name ?? sample.codec;
			sample.width = video?.width ?? sample.width;
			sample.height = video?.height ?? sample.height;
			sample.decoderConfig = video?.decoderConfig ?? sample.decoderConfig;
		}
		let unit = sample.units.get(chunk.decodeIndex);
		if (!unit) {
			unit = {
				presentationRank: chunk.presentationRank,
				randomAccess: chunk.randomAccess,
				chunkCount: chunk.chunkCount,
				chunks: Array.from<Uint8Array | undefined>({ length: chunk.chunkCount })
			};
			sample.units.set(chunk.decodeIndex, unit);
		}
		unit.chunks[chunk.chunkIndex] = chunk.payload;
	}

	private finishTimelapseSampleTransfer(end: TimelapseSampleEnd): void {
		const pending = this.#timelapseTransfers.get(end.transferId);
		if (!pending) return;
		this.#timelapseTransfers.delete(end.transferId);
		clearTimeout(pending.timeout);
		if (end.cancelled) {
			pending.reject(new DOMException('Timelapse sample fetch cancelled.', 'AbortError'));
			return;
		}
		if (end.error) {
			pending.reject(new Error(end.error));
			return;
		}
		const windows = new Map<string, TimelapseDecodedWindow>();
		for (const [key, acc] of pending.samples) {
			const units: TimelapseDecodedWindow['samples'] = [];
			let complete = acc.units.size === acc.sampleCount && acc.sampleCount > 0;
			for (let decodeIndex = 0; decodeIndex < acc.sampleCount; decodeIndex += 1) {
				const unit = acc.units.get(decodeIndex);
				if (!unit || !unit.chunks.every((slice): slice is Uint8Array => slice !== undefined)) {
					complete = false;
					break;
				}
				units.push({
					decodeIndex,
					presentationRank: unit.presentationRank,
					randomAccess: unit.randomAccess,
					payload: concatenateChunks(unit.chunks)
				});
			}
			if (complete) {
				windows.set(key, {
					tokenKey: key,
					actualTimeMs: acc.actualTimeMs,
					targetPresentationRank: acc.targetPresentationRank,
					codec: acc.codec,
					width: acc.width,
					height: acc.height,
					decoderConfig: acc.decoderConfig,
					samples: units
				});
			}
		}
		pending.resolve(windows);
	}

	private receiveExportChunk(chunk: import('./proto/webrtc_pb').ExportFileChunk): void {
		const pending = this.#exportDownloads.get(chunk.jobId);
		if (!pending) return;
		if (
			chunk.chunkCount === 0 ||
			chunk.chunkIndex >= chunk.chunkCount ||
			(pending.expectedChunks !== null && pending.expectedChunks !== chunk.chunkCount)
		) {
			this.failExportDownload(chunk.jobId, 'Export download chunks were inconsistent.');
			return;
		}
		if (pending.chunks.length === 0) {
			pending.chunks = Array.from<Uint8Array | undefined>({ length: chunk.chunkCount });
		} else if (pending.chunks.length !== chunk.chunkCount) {
			this.failExportDownload(chunk.jobId, 'Export download chunk count changed.');
			return;
		}
		if (pending.chunks[chunk.chunkIndex] !== undefined) {
			this.failExportDownload(chunk.jobId, 'Export download repeated a chunk.');
			return;
		}
		pending.chunks[chunk.chunkIndex] = chunk.payload;
		void this.finishExportDownload(chunk.jobId);
	}

	private async finishExportDownload(jobId: string): Promise<void> {
		const pending = this.#exportDownloads.get(jobId);
		if (
			!pending?.job ||
			pending.completing ||
			pending.expectedChunks === null ||
			pending.chunks.length !== pending.expectedChunks ||
			!pending.chunks.every((chunk) => chunk !== undefined)
		) {
			return;
		}
		pending.completing = true;
		const payload = concatenateChunks(pending.chunks);
		try {
			const expectedSha = pending.expectedSha256 ?? pending.job.sha256;
			if (!expectedSha) throw new Error('Export download did not include a checksum.');
			const digest = await crypto.subtle.digest('SHA-256', ownedArrayBuffer(payload));
			if (hexDigest(digest) !== expectedSha.toLowerCase()) {
				throw new Error('Export download checksum did not match the server.');
			}
			if (this.#exportDownloads.get(jobId) !== pending) return;
			this.#exportDownloads.delete(jobId);
			clearTimeout(pending.timeout);
			pending.resolve({
				job: pending.job,
				fileName: pending.fileName,
				blob: new Blob([ownedArrayBuffer(payload)], {
					type: pending.artifact === 'manifest' ? 'application/json' : 'video/mp4'
				})
			});
		} catch (error) {
			this.failExportDownload(
				jobId,
				error instanceof Error ? error.message : 'Export download verification failed.'
			);
		}
	}

	private failExportDownload(jobId: string, message: string): void {
		const pending = this.#exportDownloads.get(jobId);
		if (!pending) return;
		this.#exportDownloads.delete(jobId);
		clearTimeout(pending.timeout);
		pending.reject(new Error(message));
	}

	private receiveSnapshotChunk(chunk: CameraSnapshotChunk): void {
		if (
			!chunk.transferId ||
			chunk.chunkCount === 0 ||
			chunk.chunkCount > 256 ||
			chunk.chunkIndex >= chunk.chunkCount
		) {
			return;
		}
		let pending = this.#snapshotTransfers.get(chunk.transferId);
		if (!pending) {
			if (this.#snapshotTransfers.size >= 64) return;
			const timeout = setTimeout(() => {
				this.failSnapshotTransfer(chunk.transferId, 'Camera snapshot transfer timed out.');
			}, 30_000);
			pending = {
				transferId: chunk.transferId,
				contentType: null,
				width: 0,
				height: 0,
				capturedAtMs: 0,
				cached: false,
				totalBytes: null,
				receivedBytes: 0,
				expectedChunks: chunk.chunkCount,
				chunks: Array.from<Uint8Array | undefined>({ length: chunk.chunkCount }),
				failedMessage: null,
				resolve: null,
				reject: null,
				timeout
			};
			this.#snapshotTransfers.set(chunk.transferId, pending);
		} else if (pending.failedMessage !== null) {
			return;
		} else if (pending.expectedChunks !== null && pending.expectedChunks !== chunk.chunkCount) {
			this.failSnapshotTransfer(chunk.transferId, 'Camera snapshot chunks were inconsistent.');
			return;
		}
		const prevLen = pending.chunks[chunk.chunkIndex]?.byteLength ?? 0;
		const nextBytes = pending.receivedBytes - prevLen + chunk.payload.byteLength;
		if (nextBytes > 1_048_576) {
			this.failSnapshotTransfer(
				chunk.transferId,
				'Camera snapshot transfer exceeded the 1 MiB chunk budget.'
			);
			return;
		}
		pending.receivedBytes = nextBytes;
		pending.chunks[chunk.chunkIndex] = new Uint8Array(chunk.payload);
		this.tryFinishSnapshotTransfer(chunk.transferId);
	}

	private tryFinishSnapshotTransfer(transferId: string): void {
		const pending = this.#snapshotTransfers.get(transferId);
		if (
			!pending?.resolve ||
			!pending.contentType ||
			pending.expectedChunks === null ||
			pending.chunks.length !== pending.expectedChunks ||
			!pending.chunks.every((part) => part !== undefined)
		) {
			return;
		}
		const payload = concatenateChunks(pending.chunks);
		if (pending.totalBytes !== null && payload.byteLength !== pending.totalBytes) {
			this.failSnapshotTransfer(transferId, 'Camera snapshot size did not match header.');
			return;
		}
		this.#snapshotTransfers.delete(transferId);
		clearTimeout(pending.timeout);
		pending.resolve({
			dataUrl: `data:${pending.contentType};base64,${encodeBytesToBase64(payload)}`,
			width: pending.width,
			height: pending.height,
			capturedAtMs: pending.capturedAtMs,
			cached: pending.cached
		});
	}

	private failSnapshotTransfer(transferId: string, message: string): void {
		const pending = this.#snapshotTransfers.get(transferId);
		if (!pending) return;
		clearTimeout(pending.timeout);
		if (!pending.reject) {
			// Retain a short-lived failure tombstone so late response binding rejects immediately.
			pending.failedMessage = message;
			pending.chunks = [];
			pending.receivedBytes = 0;
			pending.timeout = setTimeout(() => {
				if (this.#snapshotTransfers.get(transferId) === pending) {
					this.#snapshotTransfers.delete(transferId);
				}
			}, 5_000);
			return;
		}
		this.#snapshotTransfers.delete(transferId);
		pending.reject(new Error(message));
	}

	private receiveEventSearchResult(result: import('./proto/webrtc_pb').EventSearchResult): void {
		const pending = this.#eventSearchPending.get(result.queryId);
		if (!pending || !result.hit) return;
		const sequence = numeric(result.sequence);
		if (pending.sequences.has(sequence)) {
			this.failEventSearchPending(result.queryId, 'Event search repeated a result sequence.');
			return;
		}
		pending.sequences.add(sequence);
		pending.hits.push(result.hit);
	}

	private finishEventSearch(end: import('./proto/webrtc_pb').EventSearchQueryEnd): void {
		const pending = this.#eventSearchPending.get(end.queryId);
		if (!pending) return;
		this.#eventSearchPending.delete(end.queryId);
		if (pending.hits.length !== numeric(end.resultCount)) {
			pending.reject(new Error('Event search delivery was incomplete.'));
			return;
		}
		try {
			const semanticSummary = decodeSemanticSummary(end.semantic);
			const diagnostics = decodePlannerDiagnostics(end.diagnostics);
			pending.resolve({
				hits: pending.hits.map(eventPreviewHit),
				nextPageToken: end.nextPageToken,
				candidatesTruncated: end.candidatesTruncated,
				...(end.workflowCounts ? { workflowCounts: eventWorkflowCounts(end.workflowCounts) } : {}),
				...(end.normalizedSummary ? { normalizedSummary: end.normalizedSummary } : {}),
				...(semanticSummary ? { semanticSummary } : {}),
				...(diagnostics ? { diagnostics } : {})
			});
		} catch (cause) {
			pending.reject(
				cause instanceof Error ? cause : new Error('Event search result metadata was invalid.')
			);
		}
	}

	private receiveEventMediaChunk(chunk: EventSearchMediaChunk): void {
		const pending = this.#eventMediaPending.get(chunk.transferId);
		if (!pending || !pending.objectIds.has(chunk.objectId)) return;
		const byteLength = numeric(chunk.byteLen);
		const isKeyframe = chunk.representation === StoredMediaObjectRepresentation.ENCODED_KEYFRAME;
		const isAttachment = chunk.representation === StoredMediaObjectRepresentation.EVENT_ATTACHMENT;
		if (
			(!isKeyframe && !isAttachment) ||
			chunk.chunkCount === 0 ||
			chunk.chunkIndex >= chunk.chunkCount ||
			byteLength <= 0 ||
			byteLength > maxEventKeyframeBytes ||
			(isAttachment &&
				(!chunk.eventId ||
					chunk.eventRevision === 0n ||
					!chunk.attachmentId ||
					!['image/jpeg', 'image/png', 'image/webp'].includes(chunk.contentType)))
		) {
			this.failEventMediaPending(chunk.transferId, 'Event media chunk was invalid or oversized.');
			return;
		}
		const accumulator = pending.objects.get(chunk.objectId) ?? {
			representation: chunk.representation,
			chunkCount: chunk.chunkCount,
			chunks: Array.from<Uint8Array | undefined>({ length: chunk.chunkCount }),
			byteLength,
			receivedBytes: 0,
			contentType: chunk.contentType,
			codec: chunk.codec,
			width: chunk.width,
			height: chunk.height,
			decoderConfig: chunk.decoderConfig,
			nalLengthSize: chunk.nalLengthSize,
			eventId: chunk.eventId,
			eventRevision: chunk.eventRevision,
			attachmentId: chunk.attachmentId
		};
		if (
			accumulator.representation !== chunk.representation ||
			accumulator.chunkCount !== chunk.chunkCount ||
			accumulator.byteLength !== byteLength ||
			accumulator.contentType !== chunk.contentType ||
			accumulator.codec !== chunk.codec ||
			accumulator.width !== chunk.width ||
			accumulator.height !== chunk.height ||
			accumulator.nalLengthSize !== chunk.nalLengthSize ||
			accumulator.eventId !== chunk.eventId ||
			accumulator.eventRevision !== chunk.eventRevision ||
			accumulator.attachmentId !== chunk.attachmentId ||
			!bytesEqual(accumulator.decoderConfig, chunk.decoderConfig) ||
			accumulator.chunks[chunk.chunkIndex] !== undefined ||
			accumulator.receivedBytes + chunk.payload.byteLength > accumulator.byteLength
		) {
			this.failEventMediaPending(chunk.transferId, 'Event media chunks were inconsistent.');
			return;
		}
		accumulator.chunks[chunk.chunkIndex] = chunk.payload;
		accumulator.receivedBytes += chunk.payload.byteLength;
		pending.objects.set(chunk.objectId, accumulator);
	}

	private finishEventMedia(end: import('./proto/webrtc_pb').EventSearchMediaEnd): void {
		const pending = this.#eventMediaPending.get(end.transferId);
		if (!pending) return;
		this.#eventMediaPending.delete(end.transferId);
		clearTimeout(pending.timeout);
		if (
			end.objectCount !== pending.objectIds.size ||
			pending.objects.size !== pending.objectIds.size
		) {
			pending.reject(new Error('Event media delivery was incomplete.'));
			return;
		}
		const objects = new Map<string, EventMediaResult>();
		for (const objectId of pending.objectIds) {
			const object = pending.objects.get(objectId);
			if (
				!object ||
				object.receivedBytes !== object.byteLength ||
				!object.chunks.every((chunk) => chunk !== undefined)
			) {
				pending.reject(new Error('Event media delivery was incomplete.'));
				return;
			}
			const payload = concatenateChunks(object.chunks);
			if (object.representation === StoredMediaObjectRepresentation.EVENT_ATTACHMENT) {
				objects.set(objectId, {
					kind: 'attachment',
					eventId: object.eventId,
					eventRevision: numeric(object.eventRevision),
					attachmentId: object.attachmentId,
					contentType: object.contentType,
					payload
				});
			} else {
				objects.set(objectId, {
					kind: 'keyframe',
					media: {
						contentType: object.contentType,
						codec: object.codec,
						width: object.width,
						height: object.height,
						decoderConfig: object.decoderConfig,
						nalLengthSize: object.nalLengthSize,
						payload
					}
				});
			}
		}
		pending.resolve(objects);
	}

	private failEventSearch(error: import('./proto/webrtc_pb').EventSearchError): void {
		if (error.context.case === 'queryId') {
			this.failEventSearchPending(error.context.value, error.message || 'Event search failed.');
		}
		if (error.context.case === 'transferId') {
			this.failEventMediaPending(
				error.context.value,
				error.message || 'Event media transfer failed.'
			);
		}
	}

	private failEventSearchPending(queryId: string, message: string): void {
		const pending = this.#eventSearchPending.get(queryId);
		if (!pending) return;
		this.#eventSearchPending.delete(queryId);
		pending.reject(new Error(message));
	}

	private failEventMediaPending(transferId: string, message: string): void {
		const pending = this.#eventMediaPending.get(transferId);
		if (!pending) return;
		this.#eventMediaPending.delete(transferId);
		clearTimeout(pending.timeout);
		pending.reject(new Error(message));
	}

	private receiveTimelinePage(page: import('./proto/webrtc_pb').StoredMediaQueryPage): void {
		const pending = this.#timelinePending.get(page.queryId);
		if (!pending) return;
		pending.pages.add(numeric(page.sequence));
		const ranges: StoredTimelineRange[] = [];
		for (const range of page.availability) {
			if (!range.startTime || !range.endTime) continue;
			ranges.push({
				sourceId: range.sourceId,
				streamId: range.streamId,
				startMs: timestampDate(range.startTime).getTime(),
				endMs: timestampDate(range.endTime).getTime()
			});
		}
		pending.ranges.push(...ranges);
		pending.events.push(...page.events);
		pending.onPage?.({
			ranges,
			events: page.events.map((event) => recordingEvent(event, new Map(), () => undefined))
		});
	}

	private receiveTimelineAttachment(
		attachment: import('./proto/webrtc_pb').EventAttachmentChunk
	): void {
		if (attachment.context.case !== 'queryId') return;
		const pending = this.#timelinePending.get(attachment.context.value);
		if (!pending) return;
		const chunkCount = attachment.chunkCount;
		const chunkIndex = attachment.chunkIndex;
		if (chunkCount === 0 || chunkIndex >= chunkCount) {
			pending.reject(new Error('Stored event attachment chunks were invalid.'));
			this.#timelinePending.delete(attachment.context.value);
			clearTimeout(pending.timeout);
			return;
		}
		const key = `${attachment.eventId}:${attachment.attachmentId}`;
		const accumulator = pending.attachments.get(key) ?? {
			chunkCount,
			chunks: Array.from<Uint8Array | undefined>({ length: chunkCount }),
			contentType: attachment.contentType,
			byteCount: 0
		};
		const inFlightBytes = [...pending.attachments.values()].reduce(
			(total, value) => total + value.byteCount,
			0
		);
		if (
			accumulator.chunkCount !== chunkCount ||
			accumulator.contentType !== attachment.contentType ||
			accumulator.chunks[chunkIndex] !== undefined ||
			accumulator.byteCount + attachment.payload.byteLength > maxTimelineAttachmentBytes ||
			inFlightBytes + attachment.payload.byteLength > maxTimelineInFlightAttachmentBytes
		) {
			pending.reject(new Error('Stored event attachment chunks were invalid or oversized.'));
			this.#timelinePending.delete(attachment.context.value);
			clearTimeout(pending.timeout);
			return;
		}
		accumulator.chunks[chunkIndex] = attachment.payload;
		accumulator.byteCount += attachment.payload.byteLength;
		pending.attachments.set(key, accumulator);
	}

	private finishTimelineQuery(end: import('./proto/webrtc_pb').StoredMediaQueryEnd): void {
		const pending = this.#timelinePending.get(end.queryId);
		if (!pending) return;
		this.#timelinePending.delete(end.queryId);
		clearTimeout(pending.timeout);
		const attachments = [...pending.attachments.values()].filter((attachment) =>
			attachment.chunks.every((chunk) => chunk !== undefined)
		);
		if (
			pending.pages.size !== numeric(end.pageCount) ||
			attachments.length !== numeric(end.attachmentCount)
		) {
			pending.reject(new Error('Stored timeline delivery was incomplete.'));
			return;
		}
		pending.resolve({
			ranges: pending.ranges,
			events: pending.events.map((event) =>
				recordingEvent(event, pending.attachments, (url) => this.#objectUrls.add(url))
			)
		});
	}

	private failData(message: string): void {
		for (const [queryId, pending] of this.#analyticsPending) {
			this.#analyticsPending.delete(queryId);
			pending.reject(new Error(message));
		}
		for (const queryId of this.#eventSearchPending.keys()) {
			this.failEventSearchPending(queryId, message);
		}
		for (const transferId of this.#eventMediaPending.keys()) {
			this.failEventMediaPending(transferId, message);
		}
		for (const pending of this.#timelinePending.values()) {
			clearTimeout(pending.timeout);
			pending.reject(new Error(message));
		}
		this.#timelinePending.clear();
		for (const pending of this.#timelapseTransfers.values()) {
			clearTimeout(pending.timeout);
			pending.reject(new Error(message));
		}
		this.#timelapseTransfers.clear();
		for (const [jobId] of this.#exportDownloads) this.failExportDownload(jobId, message);
		for (const [transferId] of this.#snapshotTransfers)
			this.failSnapshotTransfer(transferId, message);
		for (const playback of this.#playbacks.values()) playback.fail(message);
	}

	private failPending(message: string): void {
		for (const pending of this.#pending.values()) {
			clearTimeout(pending.timeout);
			pending.reject(new Error(message));
		}
		this.#pending.clear();
	}

	private publishCapabilities(capabilityIds: readonly string[]): void {
		this.#capabilityIds = [...capabilityIds];
		for (const listener of this.#capabilityListeners) listener(this.#capabilityIds);
	}

	private publishAccessState(
		state: Omit<AccessConnectionState, 'generation'> & { generation?: number }
	): void {
		if (!state.session && this.#accessState.session) this.revokeMediaUrls();
		const authenticatedSessionChanged =
			state.status === 'authenticated' && state.session?.id !== this.#accessState.session?.id;
		this.#accessState = {
			...state,
			generation:
				state.generation ?? this.#accessState.generation + (authenticatedSessionChanged ? 1 : 0)
		};
		for (const listener of this.#accessStateListeners) listener(this.#accessState);
	}

	private publishConnectionError(error: unknown): void {
		const access = this.#accessState;
		if (access.status === 'checking' && access.session) {
			const previous = this.#previousSession;
			this.#previousSession = undefined;
			if (previous) void deleteSession(previous, this.#accessKey).catch(() => undefined);
			this.#accessKey = null;
			this.publishAccessState({
				status: access.session.local ? 'error' : 'sign-in-required',
				session: null,
				message: access.session.local
					? 'The recorder connection was interrupted. Retry to reconnect.'
					: 'The remote session expired, was revoked, or disconnected.'
			});
			return;
		}
		if (error instanceof ApiRequestError && error.status === 401) {
			const hadCredential = this.#accessKey !== null;
			const cookieSession = Boolean(this.#accessKey && typeof this.#accessKey !== 'string');
			this.#previousSession = undefined;
			this.#accessKey = null;
			this.publishAccessState({
				status: 'sign-in-required',
				session: null,
				message: cookieSession
					? authenticationError(error)
					: hadCredential
						? 'The access key is invalid, expired, or revoked.'
						: null
			});
			return;
		}
		const message =
			error instanceof ApiRequestError && error.status === 403
				? authenticationError(error)
				: error instanceof ApiRequestError && error.status === 426
					? 'Remote access requires HTTPS or a configured trusted proxy.'
					: error instanceof ApiRequestError && error.status === 429
						? 'Too many failed sign-in attempts. Try again shortly.'
						: 'KeepPeek could not establish a secure session.';
		this.publishAccessState({ status: 'error', session: null, message });
	}

	private async authenticatedHttp<T>(
		request: () => Promise<T>,
		localStatuses: readonly number[] = []
	): Promise<T> {
		this.assertAccessReady();
		try {
			return await request();
		} catch (error) {
			if (
				!(error instanceof DOMException && error.name === 'AbortError') &&
				!(error instanceof ApiRequestError && localStatuses.includes(error.status))
			) {
				this.publishConnectionError(error);
			}
			throw error;
		}
	}

	private release(): string | null {
		this.#transportGeneration++;
		const previous = this.#previousSession;
		this.#previousSession = undefined;
		const current = this.releaseTransport(true);
		return current ?? previous ?? null;
	}

	private revokeMediaUrls(): void {
		for (const url of this.#objectUrls) URL.revokeObjectURL(url);
		this.#objectUrls.clear();
	}

	private releaseTransport(revokeObjectUrls: boolean): string | null {
		this.clearDisconnectTimer();
		this.#connecting = null;
		const sessionId = this.#sessionId;
		const controlChannel = this.#controlChannel;
		const reliableChannel = this.#reliableChannel;
		const unreliableChannel = this.#unreliableChannel;
		const storedMediaChannel = this.#storedMediaChannel;
		const storedMediaScrubChannel = this.#storedMediaScrubChannel;
		const peer = this.#peer;
		this.#sessionId = null;
		this.#controlChannel = null;
		this.#reliableChannel = null;
		this.#unreliableChannel = null;
		this.#storedMediaChannel = null;
		this.#storedMediaScrubChannel = null;
		this.#peer = null;
		controlChannel?.close();
		reliableChannel?.close();
		unreliableChannel?.close();
		storedMediaChannel?.close();
		storedMediaScrubChannel?.close();
		peer?.close();
		this.#serverCapabilities = null;
		for (const waiter of this.#capabilityWaiters) {
			clearTimeout(waiter.timeout);
			waiter.reject(new Error('WebRTC control connection closed.'));
		}
		this.#capabilityWaiters = [];
		this.failData('WebRTC control connection closed.');
		const logStreamSub = this.#logStreamSubscription;
		this.#logStreamSubscription = null;
		if (logStreamSub) logStreamSub.onInterrupted();
		for (const playback of this.#playbacks.values()) playback.dispose();
		this.#playbacks.clear();
		if (revokeObjectUrls) {
			this.revokeMediaUrls();
			this.publishCapabilities([]);
		}
		this.#runtimeProfiles.handleConnectionClosed();
		this.#stateStore.handleConnectionClosed();
		this.failPending('WebRTC control connection closed.');
		return sessionId;
	}
}

function watchControlOpening(control: RTCDataChannel, transportLost: () => void) {
	let openingTimeout: ReturnType<typeof setTimeout> | undefined;
	const opened = new Promise<Error | null>((resolve) => {
		openingTimeout = setTimeout(
			() => resolve(new Error('WebRTC control channel did not open.')),
			controlTimeoutMs
		);
		control.onopen = () => {
			clearTimeout(openingTimeout);
			resolve(null);
		};
		control.onerror = () => {
			clearTimeout(openingTimeout);
			resolve(new Error('WebRTC control channel failed.'));
		};
		control.onclose = () => {
			clearTimeout(openingTimeout);
			resolve(new Error('WebRTC control channel closed before opening.'));
			transportLost();
		};
	});
	return {
		opened,
		close: () => {
			clearTimeout(openingTimeout);
			control.onopen = null;
			control.onerror = null;
			control.onclose = transportLost;
		}
	};
}

function protoAccessRole(role: AccessRole): ProtoAccessRole {
	return role === 'administrator' ? ProtoAccessRole.ADMINISTRATOR : ProtoAccessRole.USER;
}

function accessRole(role: ProtoAccessRole): AccessRole {
	if (role === ProtoAccessRole.ADMINISTRATOR) return 'administrator';
	if (role === ProtoAccessRole.USER) return 'user';
	throw new Error('Server returned an invalid access role.');
}

function optionalAccessRole(role: ProtoAccessRole): AccessRole | null {
	return role === ProtoAccessRole.UNSPECIFIED ? null : accessRole(role);
}

function accessSession(session: ProtoAccessSession): AccessSession {
	return {
		id: session.sessionId,
		principalId: session.principalId,
		displayName: session.displayName,
		role: accessRole(session.role),
		local: session.local,
		clientClassification: session.clientClassification,
		createdAtMs: Number(session.createdAtMs),
		lastActivityAtMs: Number(session.lastActivityAtMs),
		absoluteExpiresAtMs: Number(session.absoluteExpiresAtMs),
		credentialExpiresAtMs:
			session.credentialExpiresAtMs === undefined ? null : Number(session.credentialExpiresAtMs),
		...(session.authentication
			? {
					authentication: {
						method:
							session.authentication.method === AccessAuthenticationMethod.OIDC
								? ('oidc' as const)
								: session.authentication.method === AccessAuthenticationMethod.PROXY
									? ('proxy' as const)
									: session.authentication.method === AccessAuthenticationMethod.BEARER
										? ('bearer' as const)
										: session.authentication.method === AccessAuthenticationMethod.TRUSTED_LOCAL
											? ('trusted-local' as const)
											: ('unknown' as const),
						providerId: session.authentication.providerId ?? null,
						identityId: session.authentication.identityId ?? null
					}
				}
			: {})
	};
}

function accessCredential(credential: ProtoAccessCredential): AccessCredential {
	return {
		id: credential.credentialId,
		name: credential.name,
		description: credential.description ?? null,
		role: accessRole(credential.role),
		createdAtMs: Number(credential.createdAtMs),
		rotatedAtMs: credential.rotatedAtMs === undefined ? null : Number(credential.rotatedAtMs),
		lastUsedAtMs: credential.lastUsedAtMs === undefined ? null : Number(credential.lastUsedAtMs),
		expiresAtMs: credential.expiresAtMs === undefined ? null : Number(credential.expiresAtMs),
		disabled: credential.disabled,
		revokedAtMs: credential.revokedAtMs === undefined ? null : Number(credential.revokedAtMs),
		revision: credential.revision,
		initialAccessKeyPending: credential.initialAccessKeyPending
	};
}

function accessAuditEvent(event: ProtoAccessAuditEvent): AccessAuditEvent {
	return {
		id: event.eventId,
		timestampMs: Number(event.timestampMs),
		principalId: event.principalId ?? null,
		role: optionalAccessRole(event.role),
		action: event.action,
		targetId: event.targetId ?? null,
		result: event.result,
		clientClassification: event.clientClassification
	};
}

type StoredAppend = {
	catalogStartMs?: number;
	payload: Uint8Array;
	deliveredThroughMs?: number;
	sourceBufferContentType?: string;
};

type CompletedStoredObject = StoredAppend & {
	generation: bigint;
	initializationId?: bigint;
	sequence?: bigint;
};

type StoredChunkAccumulator = ChunkAccumulator & {
	catalogStartMs?: number;
	generation: bigint;
	initializationId?: bigint;
	sequence?: bigint;
	deliveredThroughMs?: number;
	sourceBufferContentType?: string;
};

type StoredKeyFrameAccumulator = {
	generation: bigint;
	frameId: bigint;
	configurationRevision: bigint;
	chunkCount: number;
	chunks: Array<Uint8Array | undefined>;
	byteCount: number;
	timestampMs: number;
	codec: string;
	width: number;
	height: number;
	decoderConfig: Uint8Array;
};

type PendingStoredSeek = {
	timestampMs: number;
	resolve: () => void;
	reject: (error: Error) => void;
};

export class StoredMediaPlayback {
	private static readonly emptyRefillDelaysMs = [400, 600, 800, 1_000, 1_500, 2_000] as const;

	readonly id: string;
	readonly sourceId: string;
	readonly streamId: 'main' | 'sub' | 'auto';
	url: string;
	anchorTimeMs = 0;
	initialOffsetSeconds = 0;
	error: string | null = null;
	recordedAudio: RecordedAudioTiming | undefined;

	#mediaSource: MediaSource;
	#objectUrls = new Set<string>();
	#sourceBuffer: SourceBuffer | null = null;
	#contentType: string | null = null;
	#sourceBufferContentType: string | null = null;
	#generation = 0n;
	#chunks = new Map<string, StoredChunkAccumulator>();
	#completed: CompletedStoredObject[] = [];
	#completedInits = new Map<string, CompletedStoredObject>();
	#completedFragments = new Map<string, CompletedStoredObject>();
	#nextExpectedSequence = 1n;
	#emittedInitId: bigint | null = null;
	#unorderedDelivery = false;
	#appendQueue: StoredAppend[] = [];
	#appending?: StoredAppend;
	#frameClock = new StoredFrameClock();
	#seek: (timestampMs: number) => Promise<StoredMediaState>;
	#refill: (timestampMs: number) => Promise<StoredMediaState>;
	#updatePlayback: (
		playing: boolean | undefined,
		playbackRate: number | undefined,
		mode: StoredMediaMode | undefined,
		recordedAudioPreview?: RecordedAudioPreview
	) => Promise<StoredMediaState>;
	#recordedAudioListeners = new Set<(timing: RecordedAudioTiming | undefined) => void>();
	#audioPreviewVersion = 0;
	#audioPreviewInFlight = false;
	#cursorOperationTail: Promise<void> = Promise.resolve();
	#cursorOperationCount = 0;
	#playingIntent: { playing: boolean } | null = null;
	#rateIntent: { playbackRate: number } | null = null;
	#close: () => Promise<void>;
	#maxBufferMs = 0;
	#deliveredThroughMs = 0;
	#endTimeMs: number | null = null;
	#refillInFlight = false;
	#refillRetryTimer: ReturnType<typeof setTimeout> | null = null;
	#emptyRefillAttempts = 0;
	#lastObservedTimeSeconds = 0;
	#ended = false;
	#playing = false;
	#playbackRate = 1;
	#closed = false;
	#mode = StoredMediaMode.PLAYBACK;
	#seekInFlight = false;
	#pendingSeek: PendingStoredSeek | null = null;
	#currentSeek: PendingStoredSeek | null = null;
	#seekTimer: ReturnType<typeof setTimeout> | null = null;
	#lastSeekDispatchMs = Number.NEGATIVE_INFINITY;
	#blockedGeneration: bigint | null = null;
	#keyFrameChunks = new Map<string, StoredKeyFrameAccumulator>();
	#keyFrameListeners = new Set<(preview: StoredMediaKeyFramePreview) => void>();
	#errorListeners = new Set<(message: string) => void>();
	#archiveListeners = new Set<(archive: boolean) => void>();
	#archive = false;
	#startupListeners = new Set<(event: StoredMediaStartupEvent) => void>();
	#startupEvents: StoredMediaStartupEvent[] = [];
	#latestKeyFrame: StoredMediaKeyFramePreview | null = null;
	#firstFragmentGenerations = new Set<bigint>();

	readonly #frameClockListeners = new Set<() => void>();
	#frameStep?: { abort: AbortController; window: StoredFrameWindow };

	constructor(
		id: string,
		sourceId: string,
		streamId: 'main' | 'sub' | 'auto',
		seek: (timestampMs: number) => Promise<StoredMediaState>,
		refill: (timestampMs: number) => Promise<StoredMediaState>,
		updatePlayback: (
			playing: boolean | undefined,
			playbackRate: number | undefined,
			mode: StoredMediaMode | undefined,
			recordedAudioPreview?: RecordedAudioPreview
		) => Promise<StoredMediaState>,
		close: () => Promise<void>,
		private readonly requestFrameStep?: (
			step: StepStoredFrame,
			signal: AbortSignal
		) => Promise<StoredFrameStepResult>
	) {
		this.id = id;
		this.sourceId = sourceId;
		this.streamId = streamId;
		this.#seek = seek;
		this.#refill = refill;
		this.#updatePlayback = updatePlayback;
		this.#close = close;
		this.#mediaSource = new MediaSource();
		this.url = URL.createObjectURL(this.#mediaSource);
		this.#objectUrls.add(this.url);
		this.listenForSourceOpen();
	}

	get canStepExactly(): boolean {
		return this.requestFrameStep !== undefined && typeof VideoDecoder !== 'undefined';
	}

	onFrameClockUpdate(listener: () => void): () => void {
		this.#frameClockListeners.add(listener);
		return () => this.#frameClockListeners.delete(listener);
	}

	storedNsForMediaUs(us: number): bigint | undefined {
		if (this.#sourceBuffer?.mode === 'segments')
			return BigInt(this.anchorTimeMs) * 1_000_000n + BigInt(us) * 1_000n;
		return this.#frameClock.storedNs(us);
	}

	mediaUsForStoredNs(ns: bigint): number | undefined {
		if (this.#sourceBuffer?.mode === 'segments')
			return Math.round(Number(ns - BigInt(this.anchorTimeMs) * 1_000_000n) / 1_000);
		return this.#frameClock.mediaUs(ns);
	}

	receiveFrameStepChunk(chunk: StoredFrameStepChunk): void {
		this.#frameStep?.window.receive(chunk);
	}

	cancelFrameStep(): void {
		this.#frameStep?.abort.abort();
	}

	async stepRecordedFrame(
		direction: -1 | 1,
		anchor: { displayedTimeNs: bigint } | { sampleToken: Uint8Array },
		signal: AbortSignal
	): Promise<PresentedStoredFrame> {
		if (!this.requestFrameStep || !this.canStepExactly)
			throw new Error('Exact picture decoding is unavailable.');
		if (this.#closed || this.#playing || this.#frameStep)
			throw new Error('Pause playback and finish the current picture request.');
		signal.throwIfAborted();
		const abort = new AbortController();
		const cancel = () => abort.abort();
		signal.addEventListener('abort', cancel, { once: true });
		const stepId = crypto.randomUUID();
		const window = new StoredFrameWindow(this.id, this.#generation, stepId);
		this.#frameStep = { abort, window };
		const startDeadline = setTimeout(cancel, 2000);
		let decodeDeadline: ReturnType<typeof setTimeout> | undefined;
		try {
			const request = create(StepStoredFrameSchema, {
				storedMediaId: this.id,
				sourceId: this.sourceId,
				streamId: this.streamId,
				generation: this.#generation,
				stepId,
				direction:
					direction < 0 ? StoredFrameStepDirection.PREVIOUS : StoredFrameStepDirection.NEXT,
				anchor:
					'sampleToken' in anchor
						? { case: 'sampleToken', value: anchor.sampleToken }
						: {
								case: 'displayedTime',
								value: {
									seconds: anchor.displayedTimeNs / 1_000_000_000n,
									nanos: Number(anchor.displayedTimeNs % 1_000_000_000n)
								}
							}
			});
			const send = this.requestFrameStep;
			const result = await awaitFrameOperation(
				this.cursorOperation(() => {
					abort.signal.throwIfAborted();
					if (this.#playing || this.#generation !== request.generation)
						throw new Error('The paused playback cursor changed.');
					return send(request, abort.signal);
				}),
				abort.signal
			);
			clearTimeout(startDeadline);
			abort.signal.throwIfAborted();
			decodeDeadline = setTimeout(cancel, 5000);
			return await window.decode(result, abort.signal);
		} finally {
			clearTimeout(startDeadline);
			clearTimeout(decodeDeadline);
			signal.removeEventListener('abort', cancel);
			this.#frameStep = undefined;
		}
	}

	get contentType(): string | null {
		return this.#contentType;
	}

	configure(state: StoredMediaState): void {
		if (this.#closed) return;
		if (!state.delivery || !state.requestedTime || !state.fragmentTime) {
			throw new Error('Server returned incomplete stored media state.');
		}
		if (this.#generation !== 0n && state.generation < this.#generation) return;
		if (state.playing || this.#generation !== state.generation) this.cancelFrameStep();
		this.recordedAudio = state.recordedAudio;
		this.publishArchive(state.archive);
		const nextMode = state.mode as StoredMediaMode;
		const generationChanged = this.#generation !== state.generation;
		if (
			nextMode === StoredMediaMode.PLAYBACK &&
			this.#generation !== 0n &&
			(generationChanged || this.#mode !== StoredMediaMode.PLAYBACK)
		) {
			this.replaceMediaSource();
		}
		if (generationChanged || this.#mode !== nextMode) {
			this.#nextExpectedSequence = 1n;
			this.#emittedInitId = null;
		}
		this.#generation = state.generation;
		this.#mode = nextMode;
		this.#unorderedDelivery = state.delivery.mediaChannel === DataChannelKind.STORED_MEDIA;
		this.#contentType = state.delivery.contentType;
		this.reportStartup('metadata', state.delivery.contentType);
		this.anchorTimeMs = timestampDate(state.fragmentTime).getTime();
		this.#maxBufferMs = state.delivery.maxBufferDuration
			? protoDurationMs(state.delivery.maxBufferDuration)
			: 0;
		this.#endTimeMs = state.endTime ? timestampDate(state.endTime).getTime() : null;
		this.#ended = state.status === StoredMediaStatus.ENDED;
		this.#playing = this.#playingIntent?.playing ?? state.playing;
		this.#playbackRate = this.#rateIntent?.playbackRate ?? state.playbackRate;
		this.#deliveredThroughMs = this.anchorTimeMs;
		this.initialOffsetSeconds = Math.max(
			0,
			(timestampDate(state.requestedTime).getTime() - this.anchorTimeMs) / 1_000
		);
		this.#lastObservedTimeSeconds = this.initialOffsetSeconds;
		this.clearRefillRetry();
		this.#completed = this.#completed.filter((object) => object.generation === this.#generation);
		for (const [key, item] of this.#completedInits) {
			if (item.generation !== this.#generation) this.#completedInits.delete(key);
		}
		for (const [key, item] of this.#completedFragments) {
			if (item.generation !== this.#generation) this.#completedFragments.delete(key);
		}
		for (const [key, chunks] of this.#chunks) {
			if (chunks.generation !== this.#generation) this.#chunks.delete(key);
		}
		for (const [key, chunks] of this.#keyFrameChunks) {
			if (chunks.generation !== this.#generation) this.#keyFrameChunks.delete(key);
		}
		if (this.#latestKeyFrame && this.#latestKeyFrame.generation < this.#generation) {
			this.#latestKeyFrame = null;
		}
		if (this.#mode === StoredMediaMode.SCRUB) {
			if (!generationChanged) {
				this.#completed = [];
				this.#completedInits.clear();
				this.#completedFragments.clear();
			}
		} else if (this.#unorderedDelivery) {
			for (const object of this.#completed) {
				this.stageOrderedObject(object);
			}
			this.#completed = [];
			this.drainOrderedMedia();
		} else {
			for (const object of this.#completed) {
				this.#appendQueue.push(object);
				if (object.deliveredThroughMs !== undefined) {
					this.#deliveredThroughMs = Math.max(this.#deliveredThroughMs, object.deliveredThroughMs);
				}
			}
			this.#completed = [];
		}
		if (this.#mode === StoredMediaMode.PLAYBACK) this.initializeSourceBuffer();
		this.syncMediaSourceDuration();
		this.flushAppendQueue();
		this.finishIfEnded();
		this.publishRecordedAudio();
	}

	seek(timestampMs: number): Promise<void> {
		this.#audioPreviewVersion += 1;
		return this.queueSeek(timestampMs);
	}

	private queueSeek(timestampMs: number): Promise<void> {
		if (this.#closed) return Promise.reject(new Error('Stored media playback is closed.'));
		if (!Number.isFinite(timestampMs)) {
			return Promise.reject(new Error('Stored media seek timestamp is invalid.'));
		}
		return new Promise((resolve, reject) => {
			this.#pendingSeek?.resolve();
			this.#pendingSeek = { timestampMs, resolve, reject };
			emitTimelinePerformanceEvent('ScrubSeekQueued', {
				sourceId: this.sourceId,
				cursorId: this.id,
				targetMs: timestampMs
			});
			this.scheduleSeek();
		});
	}

	async setRecordedAudioPreview(offsetMs: number | null, timestampMs: number): Promise<void> {
		const preview = recordedAudioPreview(offsetMs);
		if (this.#closed) throw new Error('Stored media playback is closed.');
		if (this.#audioPreviewInFlight) throw new Error('An audio preview is already applying.');
		const version = ++this.#audioPreviewVersion;
		this.#audioPreviewInFlight = true;
		try {
			await this.queueSeek(timestampMs);
			if (this.#closed) throw new Error('Stored media playback is closed.');
			if (version !== this.#audioPreviewVersion) throw timelineAbortError();
			const state = await this.cursorOperation(() => {
				if (version !== this.#audioPreviewVersion) throw timelineAbortError();
				return this.#updatePlayback(undefined, undefined, undefined, preview);
			});
			if (this.#closed || version !== this.#audioPreviewVersion) throw timelineAbortError();
			this.acceptPlaybackState(state);
		} finally {
			this.#audioPreviewInFlight = false;
		}
	}

	onRecordedAudio(listener: (timing: RecordedAudioTiming | undefined) => void): () => void {
		this.#recordedAudioListeners.add(listener);
		listener(this.recordedAudio);
		return () => {
			this.#recordedAudioListeners.delete(listener);
		};
	}

	private publishRecordedAudio(): void {
		for (const listener of this.#recordedAudioListeners) listener(this.recordedAudio);
	}

	canSeekLocally(timestampMs: number): boolean {
		return timestampMs >= this.anchorTimeMs && timestampMs < this.#deliveredThroughMs;
	}

	onKeyFrame(listener: (preview: StoredMediaKeyFramePreview) => void): () => void {
		this.#keyFrameListeners.add(listener);
		if (this.#latestKeyFrame) listener(this.#latestKeyFrame);
		return () => this.#keyFrameListeners.delete(listener);
	}

	onError(listener: (message: string) => void): () => void {
		this.#errorListeners.add(listener);
		if (this.error) listener(this.error);
		return () => this.#errorListeners.delete(listener);
	}
	onArchive(listener: (archive: boolean) => void): () => void {
		this.#archiveListeners.add(listener);
		listener(this.#archive);
		return () => {
			this.#archiveListeners.delete(listener);
		};
	}
	private publishArchive(archive: boolean): void {
		if (archive === this.#archive) return;
		this.#archive = archive;
		for (const listener of this.#archiveListeners) listener(archive);
	}

	onStartup(listener: (event: StoredMediaStartupEvent) => void): () => void {
		this.#startupListeners.add(listener);
		for (const event of this.#startupEvents) listener(event);
		return () => this.#startupListeners.delete(listener);
	}

	async enterScrub(): Promise<void> {
		if (this.#closed) throw new Error('Stored media playback is closed.');
		this.clearRefillRetry();
		if (this.#mode === StoredMediaMode.SCRUB && !this.#playing) return;
		await this.cursorOperation(async () => {
			const state = await this.#updatePlayback(false, undefined, StoredMediaMode.SCRUB);
			this.acceptPlaybackState(state);
		});
	}

	async commitPlayback(playing: boolean, playbackRate: number): Promise<void> {
		if (this.#closed) throw new Error('Stored media playback is closed.');
		await this.cursorOperation(async () => {
			const state = await this.#updatePlayback(playing, playbackRate, StoredMediaMode.PLAYBACK);
			this.acceptPlaybackState(state);
		});
		if (playing) this.observe(this.initialOffsetSeconds);
	}

	receiveInitialization(initialization: StoredMediaInitialization): void {
		this.receiveChunks(
			`init:${initialization.generation}:${initialization.initializationId}`,
			initialization.generation,
			initialization.chunkIndex,
			initialization.chunkCount,
			initialization.contentType,
			initialization.payload,
			undefined,
			initialization.contentType,
			undefined,
			initialization.initializationId,
			undefined
		);
	}

	receiveFragment(fragment: StoredMediaFragment): void {
		const deliveredThroughMs =
			fragment.startTime && fragment.duration
				? timestampDate(fragment.startTime).getTime() + protoDurationMs(fragment.duration)
				: undefined;
		this.receiveChunks(
			`fragment:${fragment.generation}:${fragment.sequence}`,
			fragment.generation,
			fragment.chunkIndex,
			fragment.chunkCount,
			'',
			fragment.payload,
			deliveredThroughMs,
			undefined,
			fragment.startTime ? timestampDate(fragment.startTime).getTime() : undefined,
			fragment.initializationId,
			fragment.sequence
		);
	}

	receiveKeyFrame(keyFrame: StoredMediaKeyFrame): void {
		const configuration = keyFrame.configuration;
		const frame = keyFrame.frame;
		const format = configuration?.format?.format;
		if (
			keyFrame.storedMediaId !== this.id ||
			!configuration ||
			!frame ||
			format?.case !== 'video' ||
			!configuration.codec?.name ||
			!frame.timestamp ||
			!frame.keyFrame ||
			frame.streamBindingId !== configuration.streamBindingId ||
			frame.configurationRevision !== configuration.configurationRevision ||
			frame.fragmentCount === 0 ||
			frame.fragmentIndex >= frame.fragmentCount
		) {
			this.fail('Stored media keyframe metadata was invalid.');
			return;
		}
		if (keyFrame.generation < this.#generation) return;
		if (this.#generation !== 0n && keyFrame.generation > this.#generation && !this.#seekInFlight) {
			return;
		}
		const timestampMs = timestampDate(frame.timestamp).getTime();
		const key = `${keyFrame.generation}:${frame.frameId}`;
		const accumulator = this.#keyFrameChunks.get(key) ?? {
			generation: keyFrame.generation,
			frameId: frame.frameId,
			configurationRevision: configuration.configurationRevision,
			chunkCount: frame.fragmentCount,
			chunks: Array.from<Uint8Array | undefined>({ length: frame.fragmentCount }),
			byteCount: 0,
			timestampMs,
			codec: configuration.codec.name,
			width: format.value.width,
			height: format.value.height,
			decoderConfig: format.value.decoderConfig
		};
		if (
			accumulator.generation !== keyFrame.generation ||
			accumulator.frameId !== frame.frameId ||
			accumulator.configurationRevision !== configuration.configurationRevision ||
			accumulator.chunkCount !== frame.fragmentCount ||
			accumulator.timestampMs !== timestampMs ||
			accumulator.codec !== configuration.codec.name ||
			accumulator.width !== format.value.width ||
			accumulator.height !== format.value.height ||
			!bytesEqual(accumulator.decoderConfig, format.value.decoderConfig) ||
			accumulator.chunks[frame.fragmentIndex] !== undefined ||
			accumulator.byteCount + frame.payload.byteLength > maxEventKeyframeBytes
		) {
			this.fail('Stored media keyframe chunks were inconsistent or oversized.');
			return;
		}
		accumulator.chunks[frame.fragmentIndex] = frame.payload;
		accumulator.byteCount += frame.payload.byteLength;
		this.#keyFrameChunks.set(key, accumulator);
		if (!accumulator.chunks.every((chunk) => chunk !== undefined)) return;
		this.#keyFrameChunks.delete(key);
		const preview: StoredMediaKeyFramePreview = {
			storedMediaId: this.id,
			generation: keyFrame.generation,
			timestampMs,
			configurationRevision: configuration.configurationRevision,
			contentType: accumulator.codec.startsWith('avc1') ? 'video/avc' : 'video/hevc',
			codec: accumulator.codec,
			width: accumulator.width,
			height: accumulator.height,
			decoderConfig: accumulator.decoderConfig,
			nalLengthSize: 0,
			payload: concatenateChunks(accumulator.chunks)
		};
		this.#latestKeyFrame = preview;
		for (const listener of this.#keyFrameListeners) listener(preview);
	}

	private clearRefillRetry(resetAttempts = true): void {
		if (this.#refillRetryTimer !== null) {
			clearTimeout(this.#refillRetryTimer);
			this.#refillRetryTimer = null;
		}
		if (resetAttempts) this.#emptyRefillAttempts = 0;
	}

	observe(currentTimeSeconds: number): void {
		if (
			this.#closed ||
			this.#ended ||
			!this.#playing ||
			this.#refillInFlight ||
			this.#seekInFlight ||
			this.#audioPreviewInFlight ||
			this.#playingIntent !== null ||
			this.#rateIntent !== null ||
			this.#maxBufferMs <= 0 ||
			this.#deliveredThroughMs <= this.anchorTimeMs
		) {
			return;
		}
		this.#lastObservedTimeSeconds = currentTimeSeconds;
		const playbackTimeMs = this.anchorTimeMs + Math.max(0, currentTimeSeconds) * 1_000;
		const lowWatermarkMs = Math.min(1_500, this.#maxBufferMs / 2);
		if (this.#deliveredThroughMs - playbackTimeMs > lowWatermarkMs) {
			this.clearRefillRetry();
			return;
		}
		this.clearRefillRetry(false);
		this.#refillInFlight = true;
		const beforeDelivered = this.#deliveredThroughMs;
		const generation = this.#generation;
		let scheduleRetry = false;
		emitTimelinePerformanceEvent('ReplayRefill', {
			sourceId: this.sourceId,
			cursorId: this.id,
			generation: String(this.#generation),
			playbackTimeMs
		});
		void this.cursorOperation(async () => {
			const state = await this.#refill(playbackTimeMs);
			this.acceptPlaybackState(state);
			if (this.#closed || this.#ended || !this.#playing || this.#generation !== generation) {
				this.clearRefillRetry();
				return;
			}
			if (
				this.#deliveredThroughMs > beforeDelivered ||
				this.#appendQueue.length > 0 ||
				this.#chunks.size > 0 ||
				this.#completedFragments.size > 0 ||
				this.#completedInits.size > 0
			) {
				this.clearRefillRetry();
			} else if (this.#emptyRefillAttempts < StoredMediaPlayback.emptyRefillDelaysMs.length) {
				scheduleRetry = true;
			}
		})
			.catch((error) => {
				if (!this.#closed) {
					this.fail(error instanceof Error ? error.message : 'Unable to refill stored media.');
				}
			})
			.finally(() => {
				this.#refillInFlight = false;
				if (
					scheduleRetry &&
					!this.#closed &&
					!this.#ended &&
					this.#playing &&
					this.#generation === generation
				) {
					const delay = StoredMediaPlayback.emptyRefillDelaysMs[this.#emptyRefillAttempts++]!;
					this.#refillRetryTimer = setTimeout(() => {
						this.#refillRetryTimer = null;
						this.observe(this.#lastObservedTimeSeconds);
					}, delay);
				}
			});
	}

	setPlaying(playing: boolean): void {
		if (this.#closed || playing === this.#playing) return;
		if (!playing) this.clearRefillRetry();
		const previous = this.#playing;
		const intent = { playing };
		this.#playingIntent = intent;
		this.#playing = playing;
		void this.cursorOperation(async () => {
			const state = await this.#updatePlayback(playing, undefined, undefined);
			if (this.#playingIntent === intent) this.#playingIntent = null;
			this.acceptPlaybackState(state);
		})
			.then(() => {
				if (playing) this.observe(this.initialOffsetSeconds);
			})
			.catch((error) => {
				if (this.#closed) return;
				if (this.#playingIntent === intent) {
					this.#playingIntent = null;
					this.#playing = previous;
				}
				this.fail(error instanceof Error ? error.message : 'Unable to update stored playback.');
			});
	}

	setPlaybackRate(playbackRate: number): void {
		if (
			this.#closed ||
			!Number.isFinite(playbackRate) ||
			playbackRate <= 0 ||
			playbackRate === this.#playbackRate
		) {
			return;
		}
		const previous = this.#playbackRate;
		const intent = { playbackRate };
		this.#rateIntent = intent;
		this.#playbackRate = playbackRate;
		void this.cursorOperation(async () => {
			const state = await this.#updatePlayback(undefined, playbackRate, undefined);
			if (this.#rateIntent === intent) this.#rateIntent = null;
			this.acceptPlaybackState(state);
		}).catch((error) => {
			if (this.#closed) return;
			if (this.#rateIntent === intent) {
				this.#rateIntent = null;
				this.#playbackRate = previous;
			}
			this.fail(error instanceof Error ? error.message : 'Unable to update stored playback.');
		});
	}

	private acceptPlaybackState(state: StoredMediaState): void {
		if (this.#closed || state.generation < this.#generation) return;
		this.publishArchive(state.archive);
		if (
			state.generation !== this.#generation ||
			state.mode !== this.#mode ||
			state.delivery?.contentType !== this.#contentType
		) {
			this.configure(state);
			return;
		}
		this.#playing = this.#playingIntent?.playing ?? state.playing;
		this.#playbackRate = this.#rateIntent?.playbackRate ?? state.playbackRate;
		this.#ended = state.status === StoredMediaStatus.ENDED;
		this.recordedAudio = state.recordedAudio;
		this.finishIfEnded();
		this.publishRecordedAudio();
	}

	async close(): Promise<void> {
		if (this.#closed) return;
		this.dispose();
		await this.#close();
	}

	private cursorOperation<T>(operation: () => Promise<T>): Promise<T> {
		if (this.#closed) return Promise.reject(new Error('Stored media playback is closed.'));
		if (this.#cursorOperationCount >= 8) {
			return Promise.reject(new Error('Stored media cursor operation queue is full.'));
		}
		this.#cursorOperationCount += 1;
		const result = this.#cursorOperationTail.then(() => {
			if (this.#closed) throw new Error('Stored media playback is closed.');
			return operation();
		});
		const completed = result.finally(() => {
			this.#cursorOperationCount -= 1;
		});
		this.#cursorOperationTail = completed.then(
			() => undefined,
			() => undefined
		);
		return completed;
	}

	fail(message: string): void {
		if (this.error === message) return;
		this.error = message;
		for (const listener of this.#errorListeners) listener(message);
	}

	dispose(): void {
		this.cancelFrameStep();
		if (this.#closed) return;
		this.#closed = true;
		this.#chunks.clear();
		this.#keyFrameChunks.clear();
		this.#keyFrameListeners.clear();
		this.#errorListeners.clear();
		this.#archiveListeners.clear();
		this.#recordedAudioListeners.clear();
		this.#startupListeners.clear();
		this.#startupEvents = [];
		this.#latestKeyFrame = null;
		this.#firstFragmentGenerations.clear();
		this.#appending = undefined;
		this.#frameClock.reset();
		this.#completed = [];
		this.#completedInits.clear();
		this.#completedFragments.clear();
		this.#nextExpectedSequence = 1n;
		this.#emittedInitId = null;
		this.#appendQueue = [];
		this.#refillInFlight = false;
		this.clearRefillRetry();
		if (this.#seekTimer) clearTimeout(this.#seekTimer);
		this.#seekTimer = null;
		const closedError = new Error('Stored media playback is closed.');
		this.#pendingSeek?.reject(closedError);
		this.#currentSeek?.reject(closedError);
		this.#pendingSeek = null;
		this.#currentSeek = null;
		for (const url of this.#objectUrls) URL.revokeObjectURL(url);
		this.#objectUrls.clear();
	}

	private receiveChunks(
		key: string,
		generation: bigint,
		chunkIndex: number,
		chunkCount: number,
		contentType: string,
		payload: Uint8Array,
		deliveredThroughMs: number | undefined,
		sourceBufferContentType?: string,
		catalogStartMs?: number,
		initializationId?: bigint,
		sequence?: bigint
	): void {
		if (this.#closed || chunkCount === 0 || chunkIndex >= chunkCount) return;
		const accumulator = this.#chunks.get(key) ?? {
			generation,
			initializationId,
			sequence,
			chunkCount,
			chunks: Array.from<Uint8Array | undefined>({ length: chunkCount }),
			contentType,
			deliveredThroughMs,
			sourceBufferContentType,
			catalogStartMs
		};
		if (
			accumulator.generation !== generation ||
			accumulator.initializationId !== initializationId ||
			accumulator.sequence !== sequence ||
			accumulator.chunkCount !== chunkCount ||
			accumulator.contentType !== contentType ||
			accumulator.deliveredThroughMs !== deliveredThroughMs ||
			accumulator.sourceBufferContentType !== sourceBufferContentType ||
			accumulator.catalogStartMs !== catalogStartMs ||
			accumulator.chunks[chunkIndex] !== undefined
		) {
			this.fail('Stored media chunks were inconsistent.');
			return;
		}
		accumulator.chunks[chunkIndex] = payload;
		this.#chunks.set(key, accumulator);
		if (!accumulator.chunks.every((chunk) => chunk !== undefined)) return;
		this.#chunks.delete(key);
		if (accumulator.sourceBufferContentType) {
			this.reportStartup('initialization', accumulator.sourceBufferContentType);
		} else if (accumulator.deliveredThroughMs !== undefined) {
			this.reportStartup('first-fragment', this.#contentType ?? 'video/mp4');
		}
		const completed: CompletedStoredObject = {
			generation,
			initializationId,
			sequence,
			payload: concatenateChunks(accumulator.chunks),
			deliveredThroughMs: accumulator.deliveredThroughMs,
			sourceBufferContentType: accumulator.sourceBufferContentType,
			catalogStartMs: accumulator.catalogStartMs
		};
		if (this.#generation !== 0n && generation < this.#generation) return;
		if (this.#generation === 0n || this.#mode === StoredMediaMode.SCRUB) {
			// Early media arriving before open configure() or during SCRUB -> PLAYBACK promotion
			// must wait for configure() so replaceMediaSource() does not drop it.
			this.#completed.push(completed);
			return;
		}
		if (generation > this.#generation) {
			if (this.#seekInFlight || this.#audioPreviewInFlight) this.#completed.push(completed);
			return;
		}
		if (generation !== this.#generation || generation === this.#blockedGeneration) return;
		if (this.#unorderedDelivery) {
			this.stageOrderedObject(completed);
			this.drainOrderedMedia();
			return;
		}
		if (accumulator.deliveredThroughMs !== undefined) {
			if (accumulator.deliveredThroughMs > this.#deliveredThroughMs) this.clearRefillRetry();
			this.#deliveredThroughMs = Math.max(this.#deliveredThroughMs, accumulator.deliveredThroughMs);
		}
		this.#appendQueue.push(completed);
		if (
			accumulator.deliveredThroughMs !== undefined &&
			!this.#firstFragmentGenerations.has(generation)
		) {
			this.#firstFragmentGenerations.add(generation);
			emitTimelinePerformanceEvent('ReplayFirstFragment', {
				sourceId: this.sourceId,
				cursorId: this.id,
				generation: String(generation)
			});
		}
		this.flushAppendQueue();
	}

	private static readonly maxBufferedOrderedInits = 32;
	private static readonly maxBufferedOrderedFragments = 128;

	private stageOrderedObject(completed: CompletedStoredObject): void {
		if (completed.sequence === undefined) {
			if (
				this.#emittedInitId !== null &&
				completed.initializationId !== undefined &&
				completed.initializationId <= this.#emittedInitId
			) {
				return;
			}
			if (this.#completedInits.size >= StoredMediaPlayback.maxBufferedOrderedInits) {
				this.fail('Stored media initialization reorder buffer overflowed.');
				return;
			}
			this.#completedInits.set(
				`${completed.generation}:${completed.initializationId ?? 0n}`,
				completed
			);
		} else {
			if (this.#completedFragments.size >= StoredMediaPlayback.maxBufferedOrderedFragments) {
				this.fail('Stored media fragment reorder buffer overflowed.');
				return;
			}
			this.#completedFragments.set(`${completed.generation}:${completed.sequence}`, completed);
		}
	}

	private pruneConsumedInits(emittedInitId: bigint): void {
		for (const [key, item] of this.#completedInits) {
			if (
				item.generation === this.#generation &&
				item.initializationId !== undefined &&
				item.initializationId <= emittedInitId
			) {
				this.#completedInits.delete(key);
			}
		}
	}

	private drainOrderedMedia(): void {
		if (this.#generation === 0n || this.#generation === this.#blockedGeneration) return;
		// Warm up the SourceBuffer with the initial period header before fragment 1 finishes arriving.
		if (this.#emittedInitId === null) {
			const firstInit = this.#completedInits.get(`${this.#generation}:1`);
			if (firstInit) {
				this.#appendQueue.push(firstInit);
				this.#emittedInitId = 1n;
				this.pruneConsumedInits(1n);
			}
		}
		while (true) {
			const fragmentKey = `${this.#generation}:${this.#nextExpectedSequence}`;
			const fragment = this.#completedFragments.get(fragmentKey);
			if (!fragment) break;
			const initId = fragment.initializationId;
			if (initId !== undefined && initId !== this.#emittedInitId) {
				const init = this.#completedInits.get(`${this.#generation}:${initId}`);
				if (!init) break;
				this.#appendQueue.push(init);
				this.#emittedInitId = initId;
				this.pruneConsumedInits(initId);
			}
			this.#completedFragments.delete(fragmentKey);
			this.#nextExpectedSequence += 1n;
			if (fragment.deliveredThroughMs !== undefined) {
				if (fragment.deliveredThroughMs > this.#deliveredThroughMs) this.clearRefillRetry();
				this.#deliveredThroughMs = Math.max(this.#deliveredThroughMs, fragment.deliveredThroughMs);
			}
			this.#appendQueue.push(fragment);
			if (
				fragment.deliveredThroughMs !== undefined &&
				!this.#firstFragmentGenerations.has(this.#generation)
			) {
				this.#firstFragmentGenerations.add(this.#generation);
				emitTimelinePerformanceEvent('ReplayFirstFragment', {
					sourceId: this.sourceId,
					cursorId: this.id,
					generation: String(this.#generation)
				});
			}
		}
		this.flushAppendQueue();
	}

	private scheduleSeek(): void {
		if (this.#seekInFlight || this.#seekTimer || !this.#pendingSeek || this.#closed) return;
		const delayMs = Math.max(0, 50 - (performance.now() - this.#lastSeekDispatchMs));
		if (this.#mode === StoredMediaMode.SCRUB && delayMs === 0) {
			this.dispatchSeek();
			return;
		}
		this.#seekTimer = setTimeout(() => {
			this.#seekTimer = null;
			this.dispatchSeek();
		}, delayMs);
	}

	private dispatchSeek(): void {
		const seek = this.#pendingSeek;
		if (!seek || this.#seekInFlight || this.#closed) return;
		this.#pendingSeek = null;
		this.#currentSeek = seek;
		this.#seekInFlight = true;
		this.#blockedGeneration = this.#generation;
		this.#lastSeekDispatchMs = performance.now();
		emitTimelinePerformanceEvent('ScrubSeekSent', {
			sourceId: this.sourceId,
			cursorId: this.id,
			generation: String(this.#generation),
			targetMs: seek.timestampMs
		});
		void this.cursorOperation(async () => {
			const state = await this.#seek(seek.timestampMs);
			if (this.#closed) return;
			this.configure(state);
			seek.resolve();
		})
			.catch((cause) => {
				seek.reject(cause instanceof Error ? cause : new Error('Stored media seek failed.'));
			})
			.finally(() => {
				if (this.#currentSeek === seek) this.#currentSeek = null;
				this.#seekInFlight = false;
				this.#blockedGeneration = null;
				this.scheduleSeek();
			});
	}

	private replaceMediaSource(): void {
		this.#appending = undefined;
		this.#frameClock.reset();
		this.#sourceBuffer = null;
		this.#sourceBufferContentType = null;
		this.#appendQueue = [];
		this.#refillInFlight = false;
		this.#mediaSource = new MediaSource();
		this.url = URL.createObjectURL(this.#mediaSource);
		this.#objectUrls.add(this.url);
		this.listenForSourceOpen();
	}

	private reportStartup(phase: StoredMediaStartupPhase, contentType: string): void {
		if (
			this.#startupEvents.some(
				(event) => event.generation === this.#generation && event.phase === phase
			)
		) {
			return;
		}
		const event = { phase, generation: this.#generation, contentType };
		this.#startupEvents.push(event);
		for (const listener of this.#startupListeners) listener(event);
	}

	private listenForSourceOpen(): void {
		const mediaSource = this.#mediaSource;
		mediaSource.addEventListener(
			'sourceopen',
			() => {
				if (this.#mediaSource === mediaSource) this.initializeSourceBuffer();
			},
			{ once: true }
		);
	}

	private initializeSourceBuffer(): void {
		if (
			this.#mode !== StoredMediaMode.PLAYBACK ||
			this.#sourceBuffer ||
			!this.#contentType ||
			this.#mediaSource.readyState !== 'open' ||
			this.#closed
		) {
			return;
		}
		if (!MediaSource.isTypeSupported(this.#contentType)) {
			this.fail(`Browser does not support ${this.#contentType}.`);
			return;
		}
		try {
			const sourceBuffer = this.#mediaSource.addSourceBuffer(this.#contentType);
			this.#sourceBuffer = sourceBuffer;
			this.#sourceBufferContentType = this.#contentType;
			sourceBuffer.mode = this.recordedAudio?.appliedOffsetMs ? 'segments' : 'sequence';
			sourceBuffer.addEventListener('updateend', () => {
				if (this.#sourceBuffer !== sourceBuffer) return;
				const appended = this.#appending;
				this.#appending = undefined;
				if (this.requestFrameStep && sourceBuffer.mode === 'sequence' && appended) {
					if (appended.sourceBufferContentType) this.#frameClock.initialization(appended.payload);
					else if (appended.catalogStartMs !== undefined)
						this.#frameClock.fragment(
							appended.payload,
							appended.catalogStartMs,
							sourceBuffer.timestampOffset
						);
					else this.#frameClock.reset();
				}
				for (const listener of this.#frameClockListeners) listener();
				this.flushAppendQueue();
				this.finishIfEnded();
			});
			sourceBuffer.addEventListener('error', () => {
				if (this.#sourceBuffer !== sourceBuffer) return;
				this.#appending = undefined;
				this.#frameClock.reset();
				this.fail('Browser rejected stored media bytes.');
			});
			this.syncMediaSourceDuration();
			this.flushAppendQueue();
		} catch (error) {
			this.fail(error instanceof Error ? error.message : 'Unable to initialize stored playback.');
		}
	}

	private syncMediaSourceDuration(): void {
		if (
			this.#endTimeMs === null ||
			this.#mediaSource.readyState !== 'open' ||
			this.#sourceBuffer?.updating
		) {
			return;
		}
		this.#mediaSource.duration = Math.max(0, (this.#endTimeMs - this.anchorTimeMs) / 1_000);
	}

	private flushAppendQueue(): void {
		const sourceBuffer = this.#sourceBuffer;
		// updating becomes false before updateend publishes this append's video clock.
		if (!sourceBuffer || this.#appending || sourceBuffer.updating || this.#closed) {
			return;
		}
		if (this.#appendQueue.length === 0) {
			this.observe(this.initialOffsetSeconds);
			this.finishIfEnded();
			return;
		}
		const next = this.#appendQueue.shift();
		if (!next) return;
		try {
			if (
				next.sourceBufferContentType &&
				next.sourceBufferContentType !== this.#sourceBufferContentType
			) {
				if (!MediaSource.isTypeSupported(next.sourceBufferContentType)) {
					this.fail(`Browser does not support ${next.sourceBufferContentType}.`);
					return;
				}
				if (typeof sourceBuffer.changeType !== 'function') {
					this.fail('Browser cannot switch stored media codecs.');
					return;
				}
				sourceBuffer.changeType(next.sourceBufferContentType);
				this.#sourceBufferContentType = next.sourceBufferContentType;
			}
			this.#appending = next;
			sourceBuffer.appendBuffer(ownedArrayBuffer(next.payload));
		} catch (error) {
			this.#appending = undefined;
			this.fail(error instanceof Error ? error.message : 'Unable to append stored media bytes.');
		}
	}

	private finishIfEnded(): void {
		if (
			!this.#ended ||
			this.#closed ||
			this.#mediaSource.readyState !== 'open' ||
			this.#appending ||
			this.#sourceBuffer?.updating ||
			this.#appendQueue.length > 0 ||
			this.#chunks.size > 0 ||
			this.#completedFragments.size > 0 ||
			this.#completedInits.size > 0 ||
			(this.#endTimeMs !== null && this.#deliveredThroughMs < this.#endTimeMs)
		) {
			return;
		}
		try {
			this.#mediaSource.endOfStream();
		} catch (error) {
			this.fail(error instanceof Error ? error.message : 'Unable to finish stored playback.');
		}
	}
}

function recordedAudioPreview(offsetMs: number | null): RecordedAudioPreview {
	if (offsetMs !== null && (!Number.isInteger(offsetMs) || Math.abs(offsetMs) > 5_000)) {
		throw new Error('Audio offset must be a whole number from -5000 to +5000 ms.');
	}
	return create(RecordedAudioPreviewSchema, {
		selection:
			offsetMs === null
				? { case: 'useConfigured', value: true }
				: { case: 'offsetMs', value: offsetMs }
	});
}

function timelineDates(ranges: StoredTimelineRange[]): string[] {
	const dates = new Set<string>();
	for (const range of ranges) {
		let day = Date.parse(`${new Date(range.startMs).toISOString().slice(0, 10)}T00:00:00Z`);
		const last = Math.max(day, range.endMs - 1);
		while (day <= last) {
			dates.add(new Date(day).toISOString().slice(0, 10));
			day += 86_400_000;
		}
	}
	return [...dates].toSorted().toReversed();
}

function coalesceAvailabilityRanges(
	ranges: readonly StoredTimelineRange[]
): Array<{ startMs: number; endMs: number }> {
	const sorted = ranges
		.filter(
			(range) =>
				Number.isFinite(range.startMs) &&
				Number.isFinite(range.endMs) &&
				range.endMs > range.startMs
		)
		.map((range) => ({ startMs: range.startMs, endMs: range.endMs }))
		.toSorted((left, right) => left.startMs - right.startMs || left.endMs - right.endMs);
	const merged: Array<{ startMs: number; endMs: number }> = [];
	for (const interval of sorted) {
		const previous = merged.at(-1);
		if (previous && interval.startMs <= previous.endMs) {
			previous.endMs = Math.max(previous.endMs, interval.endMs);
		} else {
			merged.push({ ...interval });
		}
	}
	return merged;
}

function recordingsForSources(
	sourceIds: readonly string[],
	date: string,
	ranges: StoredTimelineRange[],
	windowStartMs: number,
	windowEndMs: number
): RecordingsResponse[] {
	return sourceIds.map((cameraId) => {
		const segments = timelineSegments(cameraId, date, ranges, windowStartMs, windowEndMs);
		return {
			camera_id: cameraId,
			date,
			dates: segments.length > 0 ? [date] : [],
			segments
		};
	});
}

function recordingDayWindow(date: string): { startMs: number; endMs: number } {
	const startMs = Date.parse(`${date}T00:00:00Z`);
	if (!Number.isFinite(startMs) || new Date(startMs).toISOString().slice(0, 10) !== date) {
		throw new Error('Recording date is invalid.');
	}
	return { startMs, endMs: startMs + 86_400_000 };
}

function waitForEventSearchSlot(delayMs: number, signal?: AbortSignal): Promise<void> {
	signal?.throwIfAborted();
	return new Promise((resolve, reject) => {
		const abort = () => {
			clearTimeout(timer);
			reject(signal?.reason ?? timelineAbortError());
		};
		const timer = setTimeout(() => {
			signal?.removeEventListener('abort', abort);
			resolve();
		}, delayMs);
		signal?.addEventListener('abort', abort, { once: true });
	});
}

function controlResponseError(command: Request['command'], error: ControlError): Error {
	// The existing recorder uses REJECTED for both an occupied search slot and a duplicate ID.
	if (command.case === 'recordingCoverageCommand' && error.code === ErrorCode.REJECTED) {
		const status = /token|expired|stale|changed|revision/i.test(error.message) ? 409 : 403;
		return new ApiRequestError(status, error.message);
	}
	if (
		command.case === 'eventSearchCommand' &&
		command.value.action.case === 'query' &&
		error.code === ErrorCode.REJECTED &&
		/^event search task limit is reached[.!]?$/i.test(error.message.trim())
	) {
		return new EventSearchCapacityError(error.message);
	}
	const stateStoreError = decodeStateStoreRequestError(error);
	if (stateStoreError) return stateStoreError;
	const configurationError = decodeConfigurationRequestError(error);
	if (configurationError) return configurationError;
	const workflowError = decodeEventWorkflowError(error);
	if (workflowError) return workflowError;
	const conflict = error.details.find(
		(detail) =>
			detail.typeUrl === 'type.googleapis.com/keeppeek.webrtc.v1.NotificationRuleConflictError'
	);
	if (conflict) {
		try {
			const detail = fromBinary(NotificationRuleConflictErrorSchema, conflict.value);
			return new NotificationConflictError(
				error.message,
				detail.activeRevision,
				detail.draftRevision
			);
		} catch {
			// A malformed optional detail falls back to the recorder's error message.
		}
	}
	return new Error(error.message);
}

function timelineAbortError(): DOMException {
	return new DOMException('Stored timeline query was cancelled.', 'AbortError');
}

function timelineSegments(
	cameraId: string,
	date: string,
	ranges: StoredTimelineRange[],
	windowStartMs: number,
	windowEndMs: number
): RecordingSegment[] {
	return ranges
		.filter(
			(range) =>
				range.sourceId === cameraId &&
				(range.streamId === 'main' || range.streamId === 'sub') &&
				range.endMs > range.startMs &&
				range.startMs < windowEndMs &&
				range.endMs > windowStartMs
		)
		.map((range) => {
			const startTimeMs = range.startMs;
			const endTimeMs = range.endMs;
			const hour = new Date(startTimeMs).toISOString().slice(11, 13);
			return {
				stream: range.streamId as 'main' | 'sub',
				date,
				hour,
				filename: `${startTimeMs}-${endTimeMs}.mp4`,
				url: `stored:${cameraId}:${range.streamId}:${startTimeMs}:${endTimeMs}`,
				start_time_ms: startTimeMs,
				end_time_ms: endTimeMs,
				duration_ms: endTimeMs - startTimeMs
			};
		})
		.toSorted((left, right) => right.start_time_ms - left.start_time_ms);
}

function recordingEvent(
	event: ProtoEvent,
	attachments: Map<string, ChunkAccumulator>,
	onObjectUrl: (url: string) => void
): RecordingEvent {
	const eventAttachments = event.attachments.map(recordingEventAttachment);
	const canonicalAttachment = canonicalEventAttachment(
		eventAttachments,
		event.canonicalAttachmentId
	);
	const descriptor = canonicalAttachment
		? event.attachments.find((attachment) => attachment.attachmentId === canonicalAttachment.id)
		: undefined;
	const attachment = descriptor
		? attachments.get(`${event.eventId}:${descriptor.attachmentId}`)
		: undefined;
	const thumbnailBlob = attachment?.chunks.every((chunk) => chunk !== undefined)
		? new Blob([ownedArrayBuffer(concatenateChunks(attachment.chunks))], {
				type: attachment.contentType
			})
		: undefined;
	const thumbnailUrl = thumbnailBlob ? URL.createObjectURL(thumbnailBlob) : null;
	if (thumbnailUrl) onObjectUrl(thumbnailUrl);
	return {
		id: event.eventId,
		source_id: event.sourceId,
		revision: numeric(event.revision),
		source: event.origin === EventOrigin.KEEPPEEK ? 'keeppeek' : 'camera',
		kind: event.eventType,
		start_time_ms: event.startTime ? timestampDate(event.startTime).getTime() : 0,
		end_time_ms: event.endTime ? timestampDate(event.endTime).getTime() : null,
		confidence: event.confidence ?? null,
		bbox: event.boundingBox
			? [
					event.boundingBox.x,
					event.boundingBox.y,
					event.boundingBox.width,
					event.boundingBox.height
				]
			: null,
		bbox_attachment_id: event.boundingBoxAttachmentId ?? null,
		zone: event.zone ?? null,
		text: event.text ?? null,
		operational: operationalEventEvidence(event),
		thumbnail_url: thumbnailUrl,
		thumbnail_blob: thumbnailBlob,
		attachments: eventAttachments,
		canonical_attachment_id: canonicalAttachment?.id ?? null,
		icon_key: eventIconKey(event.iconKey, event.eventType),
		rejected_icon_key: event.rejectedIconKey ?? null,
		image_availability: eventImageAvailability(
			event.imageAvailability,
			canonicalAttachment !== null
		),
		object: event.object ? recordingEventObject(event.object) : null,
		related_objects: event.relatedObjects.map(recordingEventObject),
		scene: event.scene ? recordingEventScene(event.scene) : null,
		visual_questions: recordingEventVisualQuestions(event.payload),
		carrier: eventPayloadString(event, 'carrier') || null,
		carrying_package: eventPayloadBoolean(event, 'carrying_package') === true
	};
}

function recordingEventObject(object: ProtoEventObject): NonNullable<RecordingEvent['object']> {
	const details = object.details;
	return {
		class_name: object.className,
		label: object.label ?? null,
		confidence: object.confidence ?? null,
		bbox: object.boundingBox
			? [
					object.boundingBox.x,
					object.boundingBox.y,
					object.boundingBox.width,
					object.boundingBox.height
				]
			: null,
		person:
			details.case === 'person'
				? {
						identity_status:
							details.value.identityStatus === PersonIdentityStatus.KNOWN
								? 'known'
								: details.value.identityStatus === PersonIdentityStatus.UNKNOWN
									? 'unknown'
									: 'not_evaluated',
						person_id: details.value.personId ?? null,
						name: details.value.name ?? null,
						match_confidence: details.value.matchConfidence ?? null,
						face_bbox: details.value.faceBox
							? [
									details.value.faceBox.x,
									details.value.faceBox.y,
									details.value.faceBox.width,
									details.value.faceBox.height
								]
							: null
					}
				: null,
		vehicle:
			details.case === 'vehicle'
				? {
						license_plate: details.value.licensePlate ?? null,
						color: details.value.color ?? null,
						make: details.value.make ?? null,
						model: details.value.model ?? null
					}
				: null,
		animal:
			details.case === 'animal'
				? {
						species: details.value.species ?? null,
						name: details.value.name ?? null
					}
				: null,
		package:
			details.case === 'package'
				? {
						carrier: details.value.carrier ?? null,
						state: details.value.state ?? null
					}
				: null
	};
}

function recordingEventScene(scene: ProtoSceneDescription): NonNullable<RecordingEvent['scene']> {
	return {
		summary: scene.summary,
		detail: scene.detail ?? null,
		tags: [...new Set(scene.tags)],
		model_id: scene.modelId ?? null,
		generated_at_ms: scene.generatedAt ? timestampDate(scene.generatedAt).getTime() : null
	};
}

function recordingEventVisualQuestions(
	payload: unknown
): NonNullable<RecordingEvent['visual_questions']> {
	if (!payload || typeof payload !== 'object' || Array.isArray(payload)) return [];
	const list = (payload as Record<string, unknown>).visual_questions;
	if (!Array.isArray(list)) return [];
	const seen = new Set<string>();
	const out: Array<NonNullable<RecordingEvent['visual_questions']>[number]> = [];
	for (const entry of list) {
		if (!entry || typeof entry !== 'object' || Array.isArray(entry)) continue;
		const f = entry as Record<string, unknown>;
		const id = typeof f.id === 'string' && f.id.length > 0 ? f.id : null;
		const question = typeof f.question === 'string' && f.question.length > 0 ? f.question : null;
		const answer = typeof f.answer === 'string' && f.answer.length > 0 ? f.answer : null;
		if (!id || !question || !answer || seen.has(id)) continue;
		seen.add(id);
		out.push({
			id,
			question,
			answer,
			confidence:
				typeof f.confidence === 'number' && Number.isFinite(f.confidence) ? f.confidence : null,
			matched: f.matched === true
		});
	}
	return out;
}

function recordingEventAttachment(
	attachment: ProtoEventAttachmentDescriptor
): RecordingEventAttachment {
	return {
		id: attachment.attachmentId,
		type: attachment.attachmentType,
		content_type: attachment.contentType,
		byte_length: attachment.byteLen === undefined ? null : numeric(attachment.byteLen),
		ordinal: attachment.ordinal,
		timestamp_ms: attachment.timestamp ? timestampDate(attachment.timestamp).getTime() : null,
		text: attachment.text ?? null
	};
}

function eventImageAvailability(
	availability: ProtoEventImageAvailability,
	hasCanonicalImage: boolean
): EventImageAvailabilityState {
	if (availability === ProtoEventImageAvailability.AVAILABLE) return 'available';
	if (availability === ProtoEventImageAvailability.UNAVAILABLE) return 'unavailable';
	if (availability === ProtoEventImageAvailability.NONE) return 'none';
	return hasCanonicalImage ? 'available' : 'none';
}

function operationalEventEvidence(event: ProtoEvent): RecordingEvent['operational'] {
	if (
		event.eventType !== 'camera_offline' &&
		event.eventType !== 'stream_stale' &&
		event.eventType !== 'decode_unavailable' &&
		event.eventType !== 'recording_interrupted'
	) {
		return null;
	}
	const severity = eventPayloadString(event, 'severity');
	return {
		kind: event.eventType,
		severity: severity === 'critical' ? 'critical' : 'warning',
		cause: eventPayloadString(event, 'cause') ?? 'evidence_unavailable',
		explanation: event.text ?? '',
		affected_streams: eventPayloadStrings(event, 'affected_streams'),
		recording_interrupted: eventPayloadBoolean(event, 'recording_interrupted') ?? false,
		evidence_source: eventPayloadString(event, 'evidence_source') ?? 'canonical_health',
		stream_id: eventPayloadString(event, 'stream_id'),
		duration_ms: eventPayloadNumber(event, 'duration_ms'),
		recovered: eventPayloadBoolean(event, 'recovered') ?? event.endTime !== undefined
	};
}

function eventPayloadString(event: ProtoEvent, key: string): string | null {
	const value = event.payload?.[key];
	return typeof value === 'string' ? value : null;
}

function eventPayloadBoolean(event: ProtoEvent, key: string): boolean | null {
	const value = event.payload?.[key];
	return typeof value === 'boolean' ? value : null;
}

function eventPayloadNumber(event: ProtoEvent, key: string): number | null {
	const value = event.payload?.[key];
	return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function eventPayloadStrings(event: ProtoEvent, key: string): string[] {
	const value = event.payload?.[key];
	return Array.isArray(value) && value.every((item) => typeof item === 'string') ? value : [];
}

function eventPreviewHit(hit: ProtoEventSearchHit): EventPreviewHit {
	if (!hit.startTime || !hit.previewStartTime || !hit.previewEndTime) {
		throw new Error('Event search result omitted required timestamps.');
	}
	const origin =
		hit.origin === EventOrigin.CAMERA
			? 'camera'
			: hit.origin === EventOrigin.KEEPPEEK
				? 'keeppeek'
				: null;
	if (origin === null) throw new Error('Event search result omitted its origin.');
	const canonicalAttachment = hit.canonicalAttachment
		? recordingEventAttachment(hit.canonicalAttachment)
		: null;
	const attachments = hit.attachments.map(recordingEventAttachment);
	return {
		eventId: hit.eventId,
		...(hit.workflow ? { workflow: eventWorkflowState(hit.workflow) } : {}),
		revision: numeric(hit.revision),
		sourceId: hit.sourceId,
		eventType: hit.eventType,
		origin,
		startMs: timestampDate(hit.startTime).getTime(),
		endMs: hit.endTime ? timestampDate(hit.endTime).getTime() : null,
		confidence: hit.confidence ?? null,
		bbox: hit.boundingBox
			? [hit.boundingBox.x, hit.boundingBox.y, hit.boundingBox.width, hit.boundingBox.height]
			: null,
		zone: hit.zone ?? null,
		text: hit.text ?? null,
		hasImageAttachment: canonicalAttachment !== null || hit.hasImageAttachment,
		canonicalAttachment,
		attachments,
		imageAvailability: eventImageAvailability(
			hit.imageAvailability,
			canonicalAttachment !== null || hit.hasImageAttachment
		),
		iconKey: eventIconKey(hit.iconKey, hit.eventType),
		rejectedIconKey: hit.rejectedIconKey ?? null,
		bboxAttachmentId: hit.boundingBoxAttachmentId ?? null,
		previewStartMs: timestampDate(hit.previewStartTime).getTime(),
		previewEndMs: timestampDate(hit.previewEndTime).getTime(),
		keyframes: hit.keyframes.flatMap((keyframe) =>
			keyframe.eventTime && keyframe.fragmentStartTime
				? [
						{
							sourceId: keyframe.sourceId,
							streamId: keyframe.streamId,
							recordingId: keyframe.recordingId,
							fragmentSequence: keyframe.fragmentSequence,
							eventTimeMs: timestampDate(keyframe.eventTime).getTime(),
							fragmentStartMs: timestampDate(keyframe.fragmentStartTime).getTime(),
							byteLength: numeric(keyframe.byteLen)
						}
					]
				: []
		),
		keyframesTruncated: hit.keyframesTruncated
	};
}

function concatenateChunks(chunks: Array<Uint8Array | undefined>): Uint8Array {
	const complete = chunks.filter((chunk): chunk is Uint8Array => chunk !== undefined);
	const length = complete.reduce((total, chunk) => total + chunk.byteLength, 0);
	const payload = new Uint8Array(length);
	let offset = 0;
	for (const chunk of complete) {
		payload.set(chunk, offset);
		offset += chunk.byteLength;
	}
	return payload;
}

function bytesEqual(left: Uint8Array, right: Uint8Array): boolean {
	return left.byteLength === right.byteLength && left.every((byte, index) => byte === right[index]);
}

function ownedArrayBuffer(payload: Uint8Array): ArrayBuffer {
	return Uint8Array.from(payload).buffer;
}

function hexDigest(payload: ArrayBuffer): string {
	return Array.from(new Uint8Array(payload), (byte) => byte.toString(16).padStart(2, '0')).join('');
}

function protoDurationMs(duration: import('@bufbuild/protobuf/wkt').Duration): number {
	return Number(duration.seconds) * 1_000 + duration.nanos / 1_000_000;
}

function mediaExportJob(job: ProtoExportJob): MediaExportJob {
	if (!job.requestedStartTime || !job.requestedEndTime) {
		throw new Error('Server returned incomplete export range evidence.');
	}
	if (job.streamId !== 'main' && job.streamId !== 'sub') {
		throw new Error(`Server returned an unexpected export stream '${job.streamId}'.`);
	}
	const status: MediaExportJobStatus =
		job.status === ExportJobStatus.RUNNING
			? 'running'
			: job.status === ExportJobStatus.PARTIAL
				? 'partial'
				: job.status === ExportJobStatus.READY
					? 'ready'
					: job.status === ExportJobStatus.FAILED
						? 'failed'
						: job.status === ExportJobStatus.CANCELLED
							? 'cancelled'
							: job.status === ExportJobStatus.EXPIRED
								? 'expired'
								: (() => {
										throw new Error('Server returned an unspecified export status.');
									})();
	return {
		id: job.jobId,
		sourceId: job.sourceId,
		streamId: job.streamId,
		requestedStartMs: timestampDate(job.requestedStartTime).getTime(),
		requestedEndMs: timestampDate(job.requestedEndTime).getTime(),
		alignedStartMs: job.alignedStartTime ? timestampDate(job.alignedStartTime).getTime() : null,
		status,
		progress: Math.min(1, job.progressPerMille / 1_000),
		bytesWritten: numeric(job.bytesWritten),
		estimatedBytes: job.estimatedBytes === undefined ? null : numeric(job.estimatedBytes),
		fileName: job.fileName ?? null,
		sha256: job.sha256 ?? null,
		expiresAtMs: job.expiresAt ? timestampDate(job.expiresAt).getTime() : null,
		missingRanges: job.missingRanges.map((range) => {
			if (!range.startTime || !range.endTime) {
				throw new Error('Server returned an incomplete export gap.');
			}
			return {
				startMs: timestampDate(range.startTime).getTime(),
				endMs: timestampDate(range.endTime).getTime()
			};
		}),
		error: job.error ?? null,
		retryable: job.retryable,
		burnInTimestamp: job.burnInTimestamp,
		recordedAudio: job.recordedAudio,
		...(job.timelapse
			? {
					timelapse: {
						sampleCount: job.timelapse.sampleCount,
						gapCount: job.timelapse.gapCount,
						outputDurationMs: numeric(job.timelapse.outputDurationMs),
						outputWidth: job.timelapse.outputWidth,
						outputHeight: job.timelapse.outputHeight,
						silent: job.timelapse.silent,
						sourceFingerprint: job.timelapse.sourceFingerprint,
						siteTimezone: job.timelapse.siteTimezone,
						manifestSchemaVersion: job.timelapse.manifestSchemaVersion,
						manifestFileName: job.timelapse.manifestFileName ?? null,
						manifestSha256: job.timelapse.manifestSha256 ?? null,
						manifestBytes:
							job.timelapse.manifestBytes === undefined
								? null
								: numeric(job.timelapse.manifestBytes)
					}
				}
			: {}),
		eventSeed: job.eventSeed
			? {
					eventId: job.eventSeed.eventId,
					...(job.eventSeed.bookmarkRevision === undefined
						? {}
						: { bookmarkRevision: job.eventSeed.bookmarkRevision.toString() }),
					revision: numeric(job.eventSeed.revision),
					canonicalAttachment: job.eventSeed.canonicalAttachment
						? recordingEventAttachment(job.eventSeed.canonicalAttachment)
						: null,
					iconKey: job.eventSeed.iconKey ? eventIconKey(job.eventSeed.iconKey, '') : undefined,
					imageAvailability: eventImageAvailability(
						job.eventSeed.imageAvailability,
						job.eventSeed.canonicalAttachment !== undefined
					)
				}
			: null
	};
}

function protoExportEventSeed(
	event: Pick<
		RecordingEvent,
		| 'id'
		| 'revision'
		| 'attachments'
		| 'canonical_attachment_id'
		| 'icon_key'
		| 'image_availability'
		| 'workflow'
	>
) {
	if (!Number.isSafeInteger(event.revision) || (event.revision ?? 0) <= 0) {
		throw new Error('Export event revision is incomplete.');
	}
	const canonical = canonicalEventAttachment(
		event.attachments ?? [],
		event.canonical_attachment_id
	);
	return create(EventExportSeedSchema, {
		eventId: event.id,
		bookmarkRevision: event.workflow?.bookmark?.active
			? BigInt(event.workflow.bookmark.revision)
			: undefined,
		revision: BigInt(event.revision!),
		canonicalAttachment: canonical
			? create(EventAttachmentDescriptorSchema, {
					attachmentId: canonical.id,
					attachmentType: canonical.type,
					contentType: canonical.content_type,
					byteLen: canonical.byte_length === null ? undefined : BigInt(canonical.byte_length),
					ordinal: canonical.ordinal,
					timestamp:
						canonical.timestamp_ms === null
							? undefined
							: timestampFromDate(new Date(canonical.timestamp_ms)),
					text: canonical.text ?? undefined
				})
			: undefined,
		iconKey: event.icon_key,
		imageAvailability:
			event.image_availability === 'available'
				? ProtoEventImageAvailability.AVAILABLE
				: event.image_availability === 'unavailable'
					? ProtoEventImageAvailability.UNAVAILABLE
					: ProtoEventImageAvailability.NONE
	});
}

function motionDetection(result: MotionDetectionResult): MotionDetection {
	const detections = result.detections.map((item) => ({
		detection_type: item.detectionType,
		supported: item.supported,
		controllable: item.controllable,
		enabled: item.enabled ?? null,
		error: item.error ?? null
	}));
	return {
		supported: result.supported,
		controllable: result.controllable,
		enabled: result.enabled ?? null,
		error: result.error ?? null,
		...(detections.length > 0 ? { detections } : {})
	};
}

function stringPatch<T extends CameraSettingsUpdate>(
	update: T,
	key: keyof Pick<
		CameraSettingsUpdate,
		'display_name' | 'manufacturer' | 'main_rtsp_url' | 'sub_rtsp_url' | 'uid'
	>
) {
	if (!Object.hasOwn(update, key)) return undefined;
	const value = update[key];
	return create(OptionalStringUpdateSchema, {
		value: value === null ? { case: 'clear', value: true } : { case: 'set', value: value ?? '' }
	});
}

function numberPatch<T extends CameraSettingsUpdate>(
	update: T,
	key: keyof Pick<CameraSettingsUpdate, 'onvif_port' | 'http_port'>
) {
	if (!Object.hasOwn(update, key)) return undefined;
	const value = update[key];
	return create(OptionalUint32UpdateSchema, {
		value: value === null ? { case: 'clear', value: true } : { case: 'set', value: value ?? 0 }
	});
}

function protoBackend(backend: CameraBackend): ProtoCameraBackend {
	if (backend === 'retina') return ProtoCameraBackend.RETINA;
	if (backend === 'reo-proto') return ProtoCameraBackend.REO_PROTO;
	return ProtoCameraBackend.AUTO;
}

function protoTransport(transport: CameraTransport): ProtoCameraTransport {
	return transport === 'udp' ? ProtoCameraTransport.UDP : ProtoCameraTransport.TCP;
}

function protoCameraRecordingMode(mode: CameraRecordingMode): ProtoCameraRecordingMode {
	if (mode === 'event-only') return ProtoCameraRecordingMode.EVENT_ONLY;
	if (mode === 'off') return ProtoCameraRecordingMode.OFF;
	if (mode === 'sub') return ProtoCameraRecordingMode.SUB;
	if (mode === 'main') return ProtoCameraRecordingMode.MAIN;
	if (mode === 'both') return ProtoCameraRecordingMode.BOTH;
	return ProtoCameraRecordingMode.EVENT_BOOST;
}

function cameraSettings(camera: import('./proto/webrtc_pb').CameraSettings): CameraSettings {
	return {
		id: camera.id,
		ip: camera.ip,
		display_name: camera.displayName ?? null,
		manufacturer_override: camera.manufacturerOverride ?? null,
		username_configured: camera.usernameConfigured,
		password_configured: camera.passwordConfigured,
		onvif_port: camera.onvifPort ?? null,
		http_port: camera.httpPort ?? null,
		main_rtsp_url: camera.mainRtspUrl ?? null,
		sub_rtsp_url: camera.subRtspUrl ?? null,
		uid_configured: camera.uidConfigured,
		backend:
			camera.backend === ProtoCameraBackend.RETINA
				? 'retina'
				: camera.backend === ProtoCameraBackend.REO_PROTO
					? 'reo-proto'
					: 'auto',
		transport: camera.transport === ProtoCameraTransport.UDP ? 'udp' : 'tcp',
		record_generic_motion_events: camera.recordGenericMotionEvents,
		recording_mode:
			camera.recordingMode === ProtoCameraRecordingMode.OFF
				? 'off'
				: camera.recordingMode === ProtoCameraRecordingMode.SUB
					? 'sub'
					: camera.recordingMode === ProtoCameraRecordingMode.MAIN
						? 'main'
						: camera.recordingMode === ProtoCameraRecordingMode.BOTH
							? 'both'
							: camera.recordingMode === ProtoCameraRecordingMode.EVENT_ONLY
								? 'event-only'
								: 'event-boost',
		event_recording_duration_secs: camera.eventRecordingDurationSecs || 60,
		recorded_audio: recordedAudioSettings(camera.recordedAudio),
		live_audio: recordedAudioSettings(camera.liveAudio),
		event_pre_recording_duration_secs: camera.eventPreRecordingDurationSecs,
		event_recording_stream:
			camera.eventRecordingStream === ProtoEventRecordingStream.SUB ? 'sub' : 'main',
		health: (camera.health ?? null) as CameraSettings['health'],
		model: camera.model ?? null
	};
}

function cameraCatalogInfo(
	catalog: import('./proto/webrtc_pb').CameraCatalogInfo
): CameraCatalogInfo {
	return {
		version: catalog.version,
		tag: catalog.tag,
		generated_at: catalog.generatedAt,
		camera_count: catalog.cameraCount,
		website_url: catalog.websiteUrl
	};
}

function discoveredCameras(
	result: import('./proto/webrtc_pb').CameraDiscoveryResult
): DiscoveredCameraSettings[] {
	return result.cameras.map((camera) => ({
		ip: camera.ip,
		brand: camera.brand,
		name: camera.name ?? null,
		model: camera.model ?? null,
		onvif_port: camera.onvifPort ?? null,
		sources: camera.sources,
		configured: camera.configured,
		health: (camera.health ?? null) as DiscoveredCameraSettings['health'],
		catalog: camera.catalog ? cameraCatalogCamera(camera.catalog) : null
	}));
}

function cameraCatalogCamera(
	camera: import('./proto/webrtc_pb').CameraCatalogCamera
): CameraCatalogCamera {
	return {
		id: camera.id,
		brand: camera.brand,
		model: camera.model,
		aliases: [...camera.aliases],
		camera_type: camera.cameraType,
		resolution_label: camera.resolutionLabel ?? null,
		megapixels: camera.megapixels ?? null,
		sensor: camera.sensor ?? null,
		field_of_view: camera.fieldOfView ?? null,
		night_vision: camera.nightVision ?? null,
		ip_rating: camera.ipRating ?? null,
		ik_rating: camera.ikRating ?? null,
		two_way_audio: camera.twoWayAudio ?? null,
		release_year: camera.releaseYear ?? null,
		community_notes_count: camera.communityNotesCount,
		protocols: [...camera.protocols],
		codecs: [...camera.codecs],
		streams: camera.streams.map((stream) => ({
			name: stream.name,
			resolution: stream.resolution ?? null,
			fps: stream.fps ?? null,
			codec: stream.codec ?? null
		})),
		sources: [...camera.sources],
		stream_hints: camera.streamHints
			? {
					main_rtsp_url: camera.streamHints.mainRtspUrl ?? null,
					sub_rtsp_url: camera.streamHints.subRtspUrl ?? null
				}
			: null
	};
}

function camerasFromCapabilities(capabilities: ServerCapabilities): CameraListItem[] {
	return capabilities.cameras.map((camera) => {
		const live = capabilities.sourceSessions.find(
			(session) => session.sourceId === camera.sourceId
		);
		const stored = capabilities.storedMediaSources.find(
			(source) => source.sourceId === camera.sourceId
		);
		const streamIds = new Set<'main' | 'sub'>();
		for (const variant of live?.video?.variants ?? []) {
			if (variant.variantId === 'main' || variant.variantId === 'sub') {
				streamIds.add(variant.variantId);
			}
		}
		for (const stream of stored?.streams ?? []) {
			if (stream.streamId === 'main' || stream.streamId === 'sub') {
				streamIds.add(stream.streamId);
			}
		}
		const profiles = [...streamIds]
			.toSorted((left) => (left === 'main' ? -1 : 1))
			.map((stream) => {
				const variant = live?.video?.variants.find((candidate) => candidate.variantId === stream);
				const storedStream = stored?.streams.find((candidate) => candidate.streamId === stream);
				const video = variant?.format?.format;
				return {
					name: `${stream}Stream`,
					stream,
					encoding: variant?.codec?.name.toLowerCase() ?? null,
					resolution:
						video?.case === 'video' && video.value.width > 0 && video.value.height > 0
							? `${video.value.width}x${video.value.height}`
							: null,
					framerate: null,
					bitrate_kbps:
						variant && variant.nominalBitrateBps > 0n
							? numeric(variant.nominalBitrateBps / 1_000n)
							: null,
					quality_rank: variant && variant.qualityRank > 0 ? variant.qualityRank : null,
					recorded_content_type: storedStream?.contentType ?? null,
					gop: null,
					h264_profile: null,
					audio: null
				};
			});
		const rawDoorbell = camera.deviceCapabilities?.doorbell;
		const doorbell =
			rawDoorbell &&
			(rawDoorbell.autoReply ||
				rawDoorbell.doorbellVolumes ||
				rawDoorbell.buttonSound ||
				rawDoorbell.doorbellLed ||
				rawDoorbell.chimeSettings ||
				rawDoorbell.hardwiredChime)
				? {
						auto_reply: rawDoorbell.autoReply,
						doorbell_volumes: rawDoorbell.doorbellVolumes,
						button_sound: rawDoorbell.buttonSound,
						doorbell_led: rawDoorbell.doorbellLed,
						chime_settings: rawDoorbell.chimeSettings,
						hardwired_chime: rawDoorbell.hardwiredChime
					}
				: undefined;
		const quickReplies = (camera.deviceCapabilities?.quickReplies ?? []).map((asset) => ({
			asset_id: asset.assetId,
			display_name: asset.displayName
		}));
		const chimes = (camera.deviceCapabilities?.chimes ?? []).map((asset) => ({
			asset_id: asset.assetId,
			display_name: asset.displayName
		}));
		const eventTypes = (live?.eventTypes ?? [])
			.map((eventType) => eventType.eventType.trim())
			.filter(Boolean);
		const talkback = talkbackCapabilityFromProto(camera.deviceCapabilities?.talkback);
		const talkbackDuplex = camera.deviceCapabilities
			? talkbackDuplexFromProto(camera.deviceCapabilities.talkbackDuplex)
			: undefined;
		return {
			id: camera.sourceId,
			ip: camera.ip ?? camera.sourceId,
			name: camera.displayName === camera.sourceId ? null : camera.displayName,
			manufacturer: camera.manufacturer ?? null,
			model: camera.model ?? null,
			firmware_version: camera.firmwareVersion ?? null,
			serial_number: camera.serialNumber ?? null,
			hardware_id: camera.hardwareId ?? null,
			hostname: camera.hostname ?? null,
			mac_address: camera.macAddress ?? null,
			is_reolink: camera.isReolink,
			web_url: camera.webUrl,
			ports: {
				http: camera.httpPort ?? null,
				https: camera.httpsPort ?? null,
				rtsp: camera.rtspPort ?? null,
				onvif: camera.onvifPort ?? null
			},
			capabilities: {
				ptz: camera.ptz?.supported ?? false,
				audio: camera.deviceCapabilities?.audio ?? false,
				events: camera.deviceCapabilities?.events ?? false,
				recording: camera.deviceCapabilities?.recording ?? false,
				analytics: camera.deviceCapabilities?.analytics ?? false,
				imaging: camera.deviceCapabilities?.imaging ?? false,
				two_way_audio: camera.deviceCapabilities?.twoWayAudio ?? false,
				...(talkbackDuplex && talkbackDuplex !== 'unknown'
					? { talkback_duplex: talkbackDuplex }
					: {}),
				...(talkback ? { talkback } : {}),
				...(doorbell ? { doorbell } : {})
			},
			...(eventTypes.length > 0 ? { event_types: eventTypes } : {}),
			...(quickReplies.length > 0 ? { quick_replies: quickReplies } : {}),
			...(chimes.length > 0 ? { chimes } : {}),
			...(camera.groupIds.length > 0 ? { group_ids: [...camera.groupIds] } : {}),
			profiles
		};
	});
}

function timelapseGapReasonFromProto(reason: ProtoTimelapseGapReason): TimelapseGapReason {
	switch (reason) {
		case ProtoTimelapseGapReason.RETAINED:
			return 'retained';
		case ProtoTimelapseGapReason.PRIVACY:
			return 'privacy';
		case ProtoTimelapseGapReason.UNSUPPORTED_CODEC:
			return 'unsupported_codec';
		case ProtoTimelapseGapReason.CORRUPT:
			return 'corrupt';
		case ProtoTimelapseGapReason.OPEN_RECORDING:
			return 'open_recording';
		default:
			return 'missing';
	}
}

function timelapsePlanFromProto(plan: ProtoTimelapsePlanResult): TimelapsePlanResponse {
	if (!plan.requestedStartTime || !plan.requestedEndTime || !plan.estimate) {
		throw new Error('Server returned an incomplete timelapse plan.');
	}
	if (plan.streamId !== 'main' && plan.streamId !== 'sub') {
		throw new Error(`Server returned unexpected timelapse stream '${plan.streamId}'.`);
	}
	const items: TimelapsePlanEntry[] = [];
	for (const entry of plan.items) {
		if (entry.entry.case === 'sample') {
			const s = entry.entry.value;
			if (!s.requestedTime || !s.actualTime) continue;
			items.push({
				kind: 'sample',
				index: s.index,
				requestedTimeMs: timestampDate(s.requestedTime).getTime(),
				actualTimeMs: timestampDate(s.actualTime).getTime(),
				sourceTicks: s.sourceTicks,
				sourceTimescale: s.sourceTimescale,
				recordingId: s.recordingId,
				fragmentSequence: s.fragmentSequence,
				sampleOrdinal: s.sampleOrdinal,
				codec: s.codec,
				width: s.width,
				height: s.height,
				encodedBytes: s.encodedBytes,
				sampleToken: s.sampleToken,
				tokenKey: tokenHexKey(s.sampleToken)
			});
		} else if (entry.entry.case === 'gap') {
			const g = entry.entry.value;
			if (!g.startTime || !g.endTime) continue;
			items.push({
				kind: 'gap',
				startMs: timestampDate(g.startTime).getTime(),
				endMs: timestampDate(g.endTime).getTime(),
				reason: timelapseGapReasonFromProto(g.reason)
			});
		}
	}
	return {
		sourceId: plan.sourceId,
		streamId: plan.streamId,
		requestedStartMs: timestampDate(plan.requestedStartTime).getTime(),
		requestedEndMs: timestampDate(plan.requestedEndTime).getTime(),
		sourceFingerprint: plan.sourceFingerprint,
		catalogRevision: plan.catalogRevision,
		estimate: {
			sampleCount: plan.estimate.sampleCount,
			gapCount: plan.estimate.gapCount,
			gapDurationMs: numeric(plan.estimate.gapDurationMs),
			outputDurationMs: numeric(plan.estimate.outputDurationMs),
			estimatedSourceBytes: numeric(plan.estimate.estimatedSourceBytes),
			estimatedOutputBytes: numeric(plan.estimate.estimatedOutputBytes),
			requiresConfirmation: plan.estimate.requiresConfirmation,
			encoderAvailable: plan.estimate.encoderAvailable,
			siteTimezone: plan.estimate.siteTimezone || 'UTC'
		},
		items,
		totalSamples: plan.totalSamples,
		nextPageToken: plan.nextPageToken
	};
}

function encodeBytesToBase64(bytes: Uint8Array): string {
	const chunkSize = 0x8000;
	const parts: string[] = [];
	for (let offset = 0; offset < bytes.length; offset += chunkSize) {
		const slice = bytes.subarray(offset, offset + chunkSize);
		parts.push(String.fromCharCode(...slice));
	}
	return btoa(parts.join(''));
}

function liveEventFromProto(event: ProtoEvent): LiveEventNotification | null {
	if (!event.startTime || !event.sourceId || !event.eventId) return null;
	const subscriptionId = event.subscriptionId?.trim() ?? '';
	return {
		eventId: event.eventId,
		revision: numeric(event.revision),
		sourceId: event.sourceId,
		origin: event.origin === EventOrigin.CAMERA ? 'camera' : 'keeppeek',
		eventType: event.eventType,
		startTimeMs: timestampDate(event.startTime).getTime(),
		endTimeMs: event.endTime ? timestampDate(event.endTime).getTime() : null,
		text: event.text ?? null,
		canonicalAttachmentId: event.canonicalAttachmentId ?? null,
		hasImageAttachment:
			Boolean(event.canonicalAttachmentId) ||
			event.attachments.some((attachment) => attachment.contentType.startsWith('image/')),
		subscriptionId
	};
}

function logEntryFromProto(entry: ProtoLogEntry): ServerLogEntry {
	return {
		sequence: numeric(entry.sequence),
		timestamp_ms: numeric(entry.timestampMs),
		level: (entry.level as LogLevel) || 'info',
		target: entry.target,
		message: entry.message,
		fields: (entry.fields as Record<string, unknown> | undefined) ?? {},
		...(entry.file !== undefined ? { file: entry.file } : {}),
		...(entry.line !== undefined ? { line: entry.line } : {})
	};
}

function logSnapshotFromProto(snapshot: ProtoLogSnapshotResult): LogSnapshot {
	if (!snapshot.stats) {
		throw new Error('Server returned a log snapshot without buffer statistics.');
	}
	return {
		entries: snapshot.entries.map(logEntryFromProto),
		oldest_sequence:
			snapshot.oldestSequence === undefined ? null : numeric(snapshot.oldestSequence),
		newest_sequence:
			snapshot.newestSequence === undefined ? null : numeric(snapshot.newestSequence),
		truncated: snapshot.truncated,
		stats: logBufferStats(snapshot.stats),
		...(snapshot.generation !== undefined ? { generation: snapshot.generation } : {})
	};
}

function mapProtoLogStreamEvent(event: ProtoLogStreamEvent): LogStreamEvent | null {
	switch (event.event.case) {
		case 'entry':
			return { type: 'entry', entry: logEntryFromProto(event.event.value) };
		case 'gap':
			return { type: 'gap', dropped: numeric(event.event.value.dropped) };
		case 'replayTruncated':
			return { type: 'replay-truncated' };
		default:
			return null;
	}
}

function protoReportingAuditEvent(event: ReportingAuditPayload['event']): ReportingAuditEventKind {
	switch (event) {
		case 'start':
			return ReportingAuditEventKind.START;
		case 'cancel':
			return ReportingAuditEventKind.CANCEL;
		case 'local_download':
			return ReportingAuditEventKind.LOCAL_DOWNLOAD;
		case 'complete':
			return ReportingAuditEventKind.COMPLETE;
		case 'failed':
			return ReportingAuditEventKind.FAILED;
	}
}

function protoReportingManifest(raw: unknown): ProtoReportingManifest {
	if (!raw || typeof raw !== 'object') {
		throw new Error('Reporting manifest must be an object.');
	}
	const manifest = raw as {
		version?: number;
		title?: string;
		description?: string;
		reproduction?: string;
		expected?: string;
		actual?: string;
		evidenceWarnings?: string[];
		artifacts?: {
			diagnostics?: { type?: string; bytes?: number };
			screen?: { type?: string; bytes?: number };
		};
	};
	const diagnostics = manifest.artifacts?.diagnostics;
	if (
		!diagnostics ||
		typeof diagnostics.type !== 'string' ||
		typeof diagnostics.bytes !== 'number'
	) {
		throw new Error('Reporting manifest diagnostics descriptor is required.');
	}
	return create(ReportingManifestSchema, {
		version: manifest.version ?? 1,
		title: manifest.title ?? '',
		description: manifest.description ?? '',
		reproduction: manifest.reproduction ?? '',
		expected: manifest.expected ?? '',
		actual: manifest.actual ?? '',
		evidenceWarnings: Array.isArray(manifest.evidenceWarnings) ? manifest.evidenceWarnings : [],
		artifacts: create(ReportingArtifactsSchema, {
			diagnostics: create(ReportingArtifactDescriptorSchema, {
				mimeType: diagnostics.type,
				bytes: BigInt(diagnostics.bytes)
			}),
			...(manifest.artifacts?.screen &&
			typeof manifest.artifacts.screen.type === 'string' &&
			typeof manifest.artifacts.screen.bytes === 'number'
				? {
						screen: create(ReportingArtifactDescriptorSchema, {
							mimeType: manifest.artifacts.screen.type,
							bytes: BigInt(manifest.artifacts.screen.bytes)
						})
					}
				: {})
		})
	});
}

function recordingCoverageFromProto(
	result: ProtoRecordingCoverageResult
): RecordingCoverageResponse {
	if (!result.window || !result.totals || !result.storage) {
		throw new Error('Server returned an incomplete recording coverage snapshot.');
	}
	return {
		generated_at_ms: numeric(result.generatedAtMs),
		catalog_available: result.catalogAvailable,
		catalog_revision: numeric(result.catalogRevision),
		catalog_updated_at_ms:
			result.catalogUpdatedAtMs === undefined ? null : Number(result.catalogUpdatedAtMs),
		window: {
			start_ms: Number(result.window.startMs),
			end_ms: Number(result.window.endMs),
			minimum_gap_ms: numeric(result.window.minimumGapMs)
		},
		totals: {
			cameras: numeric(result.totals.cameras),
			healthy: numeric(result.totals.healthy),
			degraded: numeric(result.totals.degraded),
			paused_by_policy: numeric(result.totals.pausedByPolicy),
			not_configured: numeric(result.totals.notConfigured),
			unknown: numeric(result.totals.unknown),
			recording_bytes: numeric(result.totals.recordingBytes),
			estimated_bytes_per_day: numeric(result.totals.estimatedBytesPerDay)
		},
		storage: {
			pressure: result.storage.pressure,
			recording_state: result.storage.recordingState,
			available_bytes:
				result.storage.availableBytes === undefined ? null : numeric(result.storage.availableBytes),
			effective_limit_bytes:
				result.storage.effectiveLimitBytes === undefined
					? null
					: numeric(result.storage.effectiveLimitBytes),
			recording_bytes: numeric(result.storage.recordingBytes),
			estimated_bytes_per_day: numeric(result.storage.estimatedBytesPerDay),
			projected_retention_days:
				result.storage.projectedRetentionDays === undefined
					? null
					: result.storage.projectedRetentionDays,
			projection_assumption: result.storage.projectionAssumption
		},
		groups: [...result.groups],
		cameras: result.cameras.map((camera) => ({
			camera_id: camera.cameraId,
			camera_name: camera.cameraName,
			groups: [...camera.groups],
			state: camera.state as RecordingCoverageState,
			recording_requested: camera.recordingRequested,
			policy: camera.policy,
			health_href: camera.healthHref,
			streams: camera.streams.map((stream) => ({
				stream_id: stream.streamId,
				recording_stream_id: stream.recordingStreamId,
				recording_requested: stream.recordingRequested,
				writer_state: stream.writerState as RecordingWriterState,
				last_frame_at_ms: stream.lastFrameAtMs === undefined ? null : numeric(stream.lastFrameAtMs),
				last_write_at_ms: stream.lastWriteAtMs === undefined ? null : numeric(stream.lastWriteAtMs),
				last_finalize_at_ms:
					stream.lastFinalizeAtMs === undefined ? null : Number(stream.lastFinalizeAtMs),
				last_catalog_commit_at_ms:
					stream.lastCatalogCommitAtMs === undefined ? null : Number(stream.lastCatalogCommitAtMs),
				oldest_retained_at_ms:
					stream.oldestRetainedAtMs === undefined ? null : Number(stream.oldestRetainedAtMs),
				newest_retained_at_ms:
					stream.newestRetainedAtMs === undefined ? null : Number(stream.newestRetainedAtMs),
				effective_retention_ms:
					stream.effectiveRetentionMs === undefined ? null : numeric(stream.effectiveRetentionMs),
				recording_bytes: numeric(stream.recordingBytes),
				estimated_bytes_per_day: numeric(stream.estimatedBytesPerDay),
				selected_coverage_ms: numeric(stream.selectedCoverageMs),
				coverage_percent: stream.coveragePercent,
				gap_count: numeric(stream.gapCount),
				largest_gap_ms: numeric(stream.largestGapMs),
				playable_fragments: numeric(stream.playableFragments),
				ranges: stream.ranges.map((range) => ({
					start_ms: Number(range.startMs),
					end_ms: Number(range.endMs)
				})),
				range_count: numeric(stream.rangeCount),
				bucket_ms: numeric(stream.bucketMs),
				buckets: stream.buckets.map((bucket) => ({
					start_ms: Number(bucket.startMs),
					end_ms: Number(bucket.endMs),
					coverage_ms: numeric(bucket.coverageMs)
				})),
				detail_truncated: stream.detailTruncated,
				gaps: stream.gaps.map((gap) => ({
					start_ms: Number(gap.startMs),
					end_ms: gap.endMs === undefined ? null : Number(gap.endMs),
					observed_end_ms: Number(gap.observedEndMs),
					duration_ms: numeric(gap.durationMs),
					cause: gap.cause as RecordingGapCause,
					explanation: gap.explanation,
					evidence_source: gap.evidenceSource,
					operational_event_id: gap.operationalEventId ?? null,
					before_href: gap.beforeHref ?? null,
					after_href: gap.afterHref ?? null,
					health_href: gap.healthHref,
					logs_href: gap.logsHref
				}))
			}))
		})),
		findings: result.findings.map((finding) => ({
			severity: finding.severity,
			camera_id: finding.cameraId,
			camera_name: finding.cameraName,
			stream_id: finding.streamId ?? null,
			kind: finding.kind,
			message: finding.message,
			started_at_ms: finding.startedAtMs === undefined ? null : Number(finding.startedAtMs),
			health_href: finding.healthHref,
			playback_href: finding.playbackHref ?? null,
			logs_href: finding.logsHref
		})),
		next_page_token: result.nextPageToken ?? null
	};
}

function cameraLoginProbeMethodText(method: CameraLoginProbeMethod): CameraLoginProbeMethodText {
	switch (method) {
		case CameraLoginProbeMethod.REOLINK:
			return 'reolink';
		case CameraLoginProbeMethod.ONVIF:
			return 'onvif';
		case CameraLoginProbeMethod.RTSP:
			return 'rtsp';
		default:
			return 'unknown';
	}
}

function cameraLoginProbeFailureKindText(
	ok: boolean,
	kind: CameraLoginProbeFailureKind
): CameraLoginProbeFailureKindText | null {
	if (ok) return null;
	switch (kind) {
		case CameraLoginProbeFailureKind.AUTH_FAILED:
			return 'auth_failed';
		case CameraLoginProbeFailureKind.LOCKOUT_OR_RATE_LIMITED:
			return 'lockout_or_rate_limited';
		case CameraLoginProbeFailureKind.TIMEOUT:
			return 'timeout';
		case CameraLoginProbeFailureKind.TLS_ERROR:
			return 'tls_error';
		case CameraLoginProbeFailureKind.UNREACHABLE:
			return 'unreachable';
		case CameraLoginProbeFailureKind.CREDENTIALS_MISSING:
			return 'credentials_missing';
		default:
			return 'unknown';
	}
}
