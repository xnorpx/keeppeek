import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { durationFromMs, timestampFromDate } from '@bufbuild/protobuf/wkt';
import {
	CameraControlCommandSchema,
	CloseStoredMediaSchema,
	ControlEnvelopeSchema,
	DataChannelKind,
	DeliveryTransport,
	GetCameraSnapshotSchema,
	MediaKind,
	MessageSchema,
	OpenStoredMediaSchema,
	PlayChimeSchema,
	PlayQuickReplySchema,
	PtzCommandSchema,
	PtzContinuousSchema,
	PtzPresetGotoSchema,
	PtzPresetListSchema,
	PtzStopSchema,
	QueryStoredMediaTimelineSchema,
	RefillStoredMediaSchema,
	RequestSchema,
	SeekStoredMediaSchema,
	SetStoredMediaPlaybackSchema,
	StartTalkbackSchema,
	StopTalkbackSchema,
	StoredMediaCommandSchema,
	StoredMediaEventQuerySchema,
	StoredMediaMode,
	SubscribeEventsSchema,
	SubscribeMediaSchema,
	TalkbackCommandSchema,
	TalkbackTargetSchema,
	UnsubscribeSchema,
	VideoQuality,
	type CameraSnapshotChunk,
	type CameraUpdated,
	type Event as ProtoEvent,
	type Notification,
	type Ok,
	type Request,
	type ServerCapabilities,
	type StoredMediaMessage,
	type StoredMediaQueryPage,
	type StoredMediaState,
	type SubscriptionStreamState
} from '../proto/webrtc_pb';
import { maxAudioStreams, maxSources, type CardConfig, type VideoQualityChoice } from './config';
import { DirectAudioManager } from './direct-audio';
import { mapProtoEvent, protoTimestampMs } from './direct-events';
import {
	CardConnectionError,
	cardVersion,
	createDirectSession,
	deleteDirectSession,
	evaluateVersionCompatibility,
	requestTimeoutMs,
	type ServerVersionInfo
} from './direct-http';
import {
	mergeCoverageRanges,
	type TimelineCoverageRange,
	type TimelineEventMarker,
	type TimelineQueryData
} from './direct-stored-media';
import { DirectTalkbackController } from './direct-talkback';

const maxSnapshotChunks = 256;
const maxSnapshotBytes = 16 * 1024 * 1024;
const maxSnapshotTransfers = 64;
const maxPendingRequests = 32;
const maxControlMessageBytes = 1_048_576;
const maxTimelineRanges = 2_000;
const maxTimelineEvents = 500;

export type VideoTileStats = {
	width: number;
	height: number;
	fps: number;
	codec: string;
	bitrateKbps: number;
};

export type SnapshotResult = {
	dataUrl: string;
	contentType: string;
	width: number;
	height: number;
};

export type AudioSubscribeResult =
	| { delivery: 'rtp'; mid: string; variantId: string }
	| { delivery: 'mediaData'; streamBindingId: string; variantId: string };

type Callbacks = {
	capabilities: (value: ServerCapabilities) => void;
	cameraUpdated?: (value: CameraUpdated) => void;
	streamState?: (value: SubscriptionStreamState) => void;
	talkbackChanged?: (sourceId: string | null) => void;
	liveEvent?: (value: ProtoEvent) => void;
	storedMediaState?: (value: StoredMediaState) => void;
	storedMediaMessage?: (value: StoredMediaMessage) => void;
	track: (mid: string) => void;
	audioTrack?: (mid: string) => void;
	failure: (error: CardConnectionError) => void;
};

type PendingTimelineQuery = {
	ranges: TimelineCoverageRange[];
	events: TimelineEventMarker[];
	timer: ReturnType<typeof setTimeout>;
	resolve: (value: TimelineQueryData) => void;
	reject: (error: Error) => void;
};

type Pending = {
	resolve: (value: Ok['result']) => void;
	reject: (error: CardConnectionError) => void;
	timer: ReturnType<typeof setTimeout>;
};

type PendingSnapshot = {
	contentType: string;
	width: number;
	height: number;
	chunkCount: number;
	totalBytes: number | null;
	chunks: Map<number, Uint8Array>;
	receivedBytes: number;
	timer: ReturnType<typeof setTimeout>;
	resolve: (value: SnapshotResult) => void;
	reject: (error: Error) => void;
};

type PriorVideoStats = {
	bytesReceived: number;
	timestampMs: number;
};

function protocolError(message: string): CardConnectionError {
	return new CardConnectionError('protocol', message);
}

async function withDeadline<Value>(operation: Promise<Value>, message: string): Promise<Value> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const timeout = new Promise<never>((_resolve, reject) => {
		timer = setTimeout(() => reject(protocolError(message)), requestTimeoutMs);
	});
	try {
		return await Promise.race([operation, timeout]);
	} finally {
		clearTimeout(timer);
	}
}

function preferH265(transceiver: RTCRtpTransceiver): void {
	const userAgent = typeof navigator === 'undefined' ? '' : navigator.userAgent;
	// Edge on Windows lacks stable WebRTC SRTP H.265 receive support.
	if (/Windows/i.test(userAgent) && /\bEdg\//.test(userAgent)) return;
	const codecs = globalThis.RTCRtpReceiver?.getCapabilities?.('video')?.codecs;
	if (!codecs || !transceiver.setCodecPreferences) return;
	const isHevc = (mimeType: string) => {
		const lower = mimeType.toLowerCase();
		return lower === 'video/h265' || lower === 'video/hevc';
	};
	const h265 = codecs.filter((codec) => isHevc(codec.mimeType));
	if (h265.length === 0) return;
	try {
		transceiver.setCodecPreferences([
			...h265,
			...codecs.filter((codec) => !isHevc(codec.mimeType))
		]);
	} catch {
		// Fall back to default browser codec ordering if preferences are rejected.
	}
}

function preferG711(transceiver: RTCRtpTransceiver): void {
	const codecs = globalThis.RTCRtpSender?.getCapabilities?.('audio')?.codecs;
	if (!codecs || !transceiver.setCodecPreferences) return;
	const isPcma = (mimeType: string) => mimeType.toLowerCase() === 'audio/pcma';
	const isPcmu = (mimeType: string) => mimeType.toLowerCase() === 'audio/pcmu';
	const pcma = codecs.filter((codec) => isPcma(codec.mimeType));
	const pcmu = codecs.filter((codec) => isPcmu(codec.mimeType));
	if (pcma.length === 0 && pcmu.length === 0) return;
	try {
		transceiver.setCodecPreferences([
			...pcma,
			...pcmu,
			...codecs.filter((codec) => !isPcma(codec.mimeType) && !isPcmu(codec.mimeType))
		]);
	} catch {
		// Fall back to default browser codec ordering if preferences are rejected.
	}
}

function encodeBase64(bytes: Uint8Array): string {
	const chunkSize = 0x8000;
	const parts: string[] = [];
	for (let offset = 0; offset < bytes.length; offset += chunkSize) {
		parts.push(String.fromCharCode(...bytes.subarray(offset, offset + chunkSize)));
	}
	return btoa(parts.join(''));
}

function concatChunks(chunks: Map<number, Uint8Array>, count: number, total: number): Uint8Array {
	const merged = new Uint8Array(total);
	let offset = 0;
	for (let index = 0; index < count; index += 1) {
		const part = chunks.get(index);
		if (!part) throw protocolError('Camera snapshot transfer was incomplete.');
		merged.set(part, offset);
		offset += part.byteLength;
	}
	return merged;
}

export class CardSubscriptionError extends CardConnectionError {
	constructor() {
		super('protocol', 'Camera request rejected. Check source availability, codec, and access.');
	}
}

export class DirectPeer {
	#config: Pick<CardConfig, 'endpoint' | 'token'>;
	#callbacks: Callbacks;
	#peer: RTCPeerConnection | null = null;
	#control: RTCDataChannel | null = null;
	#mids = new Map<string, RTCRtpTransceiver>();
	#audioMids = new Map<string, RTCRtpTransceiver>();
	#streams = new Map<string, MediaStream>();
	#audioStreams = new Map<string, MediaStream>();
	#subscriptions = new Map<string, string>();
	#audioSubscriptions = new Map<string, string>();
	#audioCodecs = new Map<string, { codec: string; sampleRateHz: number; channelCount: number }>();
	#pending = new Map<bigint, Pending>();
	#snapshots = new Map<string, PendingSnapshot>();
	#timelineQueries = new Map<string, PendingTimelineQuery>();
	#timelineSeq = 0;
	#statsPrev = new Map<string, PriorVideoStats>();
	#audio = new DirectAudioManager();
	#talkback: DirectTalkbackController;
	#requestId = 1n;
	#closed = false;
	#creation: ReturnType<typeof createDirectSession> | null = null;
	#sessionId: string | null = null;
	#serverInfo: ServerVersionInfo | null = null;
	#closing: Promise<void> | null = null;
	#capabilityWaiter: ((value: ServerCapabilities | CardConnectionError) => void) | null = null;

	constructor(config: Pick<CardConfig, 'endpoint' | 'token'>, callbacks: Callbacks) {
		this.#config = config;
		this.#callbacks = callbacks;
		this.#talkback = new DirectTalkbackController({
			startRpc: (sourceId) => this.#sendStartTalkback(sourceId),
			stopRpc: () => this.#sendStopTalkback(),
			onStateChange: (sourceId) => this.#callbacks.talkbackChanged?.(sourceId)
		});
	}

	serverInfo(): ServerVersionInfo | null {
		return this.#serverInfo;
	}

	async open(): Promise<ServerCapabilities> {
		if (this.#closed || this.#peer) {
			throw protocolError('WebRTC session is closed or already open.');
		}
		const peer = new RTCPeerConnection({ iceServers: [] });
		this.#peer = peer;
		this.createChannels(peer);
		const videoTransceivers = Array.from({ length: maxSources }, () => {
			const transceiver = peer.addTransceiver('video', { direction: 'recvonly' });
			preferH265(transceiver);
			return transceiver;
		});
		const audioTransceivers = Array.from({ length: maxAudioStreams }, () =>
			peer.addTransceiver('audio', { direction: 'recvonly' })
		);
		const talkbackTransceiver = peer.addTransceiver('audio', { direction: 'sendonly' });
		preferG711(talkbackTransceiver);
		this.#talkback.attachTransceiver(talkbackTransceiver);
		this.bindPeerEvents(peer);
		const offer = await withDeadline(peer.createOffer(), 'WebRTC offer timed out.');
		await withDeadline(peer.setLocalDescription(offer), 'Local WebRTC description timed out.');
		if (this.#closed) throw protocolError('WebRTC session is closed.');
		this.recordTransceiverMids(videoTransceivers, this.#mids);
		this.recordTransceiverMids(audioTransceivers, this.#audioMids);
		if (!peer.localDescription) throw protocolError('The browser did not create a WebRTC offer.');
		this.#creation = createDirectSession(this.#config, peer.localDescription);
		const session = await this.#creation;
		this.#sessionId = session.session_id;
		this.#serverInfo = session.serverInfo ?? null;
		const compatibility = evaluateVersionCompatibility(cardVersion, this.#serverInfo);
		if (compatibility.status === 'incompatible' && compatibility.message) {
			throw new CardConnectionError('version', compatibility.message);
		}
		if (this.#closed) throw protocolError('WebRTC session is closed.');
		return await this.completeHandshake(peer, session.answer);
	}

	private recordTransceiverMids(
		transceivers: RTCRtpTransceiver[],
		target: Map<string, RTCRtpTransceiver>
	): void {
		for (const transceiver of transceivers) {
			if (transceiver.mid === null || target.has(transceiver.mid)) {
				throw protocolError('The browser returned an invalid MID.');
			}
			target.set(transceiver.mid, transceiver);
		}
	}

	private bindPeerEvents(peer: RTCPeerConnection): void {
		peer.ontrack = (event) => {
			const mid = event.transceiver.mid;
			if (this.#closed || mid === null) return;
			if (this.#audioMids.has(mid)) this.#callbacks.audioTrack?.(mid);
			else this.#callbacks.track(mid);
		};
		peer.onconnectionstatechange = () => {
			if (!this.#closed && ['failed', 'disconnected', 'closed'].includes(peer.connectionState)) {
				this.#callbacks.failure(
					new CardConnectionError('network', 'The live connection was interrupted.')
				);
			}
		};
	}

	private async completeHandshake(
		peer: RTCPeerConnection,
		answer: RTCSessionDescriptionInit
	): Promise<ServerCapabilities> {
		let timer: ReturnType<typeof setTimeout> | undefined;
		const capabilities = new Promise<ServerCapabilities | CardConnectionError>((resolve) => {
			this.#capabilityWaiter = resolve;
			timer = setTimeout(
				() => resolve(protocolError('KeepPeek capabilities timed out.')),
				requestTimeoutMs
			);
		});
		try {
			await withDeadline(peer.setRemoteDescription(answer), 'Remote WebRTC description timed out.');
			const result = await capabilities;
			if (result instanceof CardConnectionError) throw result;
			return result;
		} finally {
			clearTimeout(timer);
			this.#capabilityWaiter = null;
		}
	}

	private createChannels(peer: RTCPeerConnection): void {
		const control = peer.createDataChannel('control-channel', {
			id: 0,
			negotiated: true,
			ordered: true
		});
		const reliable = peer.createDataChannel('reliable-data', {
			id: 1,
			negotiated: true,
			ordered: true
		});
		const unreliable = peer.createDataChannel('unreliable-data', {
			id: 2,
			negotiated: true,
			ordered: false,
			maxRetransmits: 0
		});
		const storedMedia = peer.createDataChannel('stored-media', {
			id: 3,
			negotiated: true,
			ordered: false
		});
		const storedMediaScrub = peer.createDataChannel('stored-media-scrub', {
			id: 4,
			negotiated: true,
			ordered: false,
			maxRetransmits: 2
		});
		for (const channel of [control, reliable, unreliable, storedMedia, storedMediaScrub]) {
			channel.binaryType = 'arraybuffer';
		}
		this.#control = control;
		control.onmessage = (event) => this.receiveControl(event.data);
		reliable.onmessage = (event) => this.receiveDataMessage(event.data);
		unreliable.onmessage = (event) => this.receiveDataMessage(event.data);
		storedMedia.onmessage = (event) => this.receiveDataMessage(event.data);
		storedMediaScrub.onmessage = (event) => this.receiveDataMessage(event.data);
		control.onclose = () => {
			if (!this.#closed) {
				this.#callbacks.failure(new CardConnectionError('network', 'The control channel closed.'));
			}
		};
		control.onerror = () => {
			if (!this.#closed) {
				this.#callbacks.failure(new CardConnectionError('network', 'The control channel failed.'));
			}
		};
	}

	async subscribe(options: {
		sourceSessionId: string;
		subscriptionId: string;
		quality: VideoQualityChoice;
	}) {
		const result = await this.request({
			case: 'subscribeMedia',
			value: create(SubscribeMediaSchema, {
				subscriptionId: options.subscriptionId,
				sourceSessionId: options.sourceSessionId,
				kind: MediaKind.VIDEO,
				requestedDeliveryTransport: DeliveryTransport.RTP,
				videoQuality:
					options.quality === 'high'
						? VideoQuality.HIGH
						: options.quality === 'low'
							? VideoQuality.LOW
							: VideoQuality.AUTO
			})
		});
		if (
			result.case !== 'subscriptionResult' ||
			result.value.subscriptionId !== options.subscriptionId ||
			result.value.delivery.case !== 'rtp'
		) {
			throw protocolError('KeepPeek returned an invalid live subscription response.');
		}
		const mid = result.value.delivery.value.mid;
		if (
			!this.#mids.has(mid) ||
			[...this.#subscriptions].some(
				([subscription, boundMid]) => boundMid === mid && subscription !== options.subscriptionId
			)
		) {
			throw protocolError('KeepPeek returned an unknown or occupied MID.');
		}
		this.#subscriptions.set(options.subscriptionId, mid);
		return { mid, variantId: result.value.selectedVariantId };
	}

	async subscribeAudio(options: {
		sourceSessionId: string;
		subscriptionId: string;
		variantId: string;
		transport: 'rtp' | 'mediaData';
	}): Promise<AudioSubscribeResult> {
		const requestedDeliveryTransport =
			options.transport === 'mediaData' ? DeliveryTransport.RELIABLE_DATA : DeliveryTransport.RTP;
		const result = await this.request({
			case: 'subscribeMedia',
			value: create(SubscribeMediaSchema, {
				subscriptionId: options.subscriptionId,
				sourceSessionId: options.sourceSessionId,
				kind: MediaKind.AUDIO,
				requestedDeliveryTransport,
				videoQuality: VideoQuality.AUTO,
				variantId: options.variantId
			})
		});
		if (
			result.case !== 'subscriptionResult' ||
			result.value.subscriptionId !== options.subscriptionId
		) {
			throw protocolError('KeepPeek returned an invalid audio subscription response.');
		}
		const delivery = result.value.delivery;
		if (delivery.case === 'rtp') {
			const mid = delivery.value.mid;
			if (!this.#audioMids.has(mid)) {
				throw protocolError('KeepPeek returned an unknown audio MID.');
			}
			this.#audioSubscriptions.set(options.subscriptionId, mid);
			return { delivery: 'rtp', mid, variantId: result.value.selectedVariantId };
		}
		if (delivery.case === 'mediaData' && delivery.value.format?.format.case === 'audio') {
			const format = delivery.value.format.format.value;
			const bindingId = delivery.value.streamBindingId;
			this.#audioCodecs.set(bindingId, {
				codec: delivery.value.codec?.name ?? 'aac',
				sampleRateHz: format.sampleRateHz,
				channelCount: format.channelCount
			});
			const ok = await this.#audio.configureMediaData({
				bindingId,
				codec: delivery.value.codec?.name ?? 'aac',
				decoderConfig: format.decoderConfig,
				sampleRateHz: format.sampleRateHz,
				channelCount: format.channelCount
			});
			if (!ok) {
				await this.unsubscribe(options.subscriptionId).catch(() => undefined);
				throw new CardSubscriptionError();
			}
			return {
				delivery: 'mediaData',
				streamBindingId: bindingId,
				variantId: result.value.selectedVariantId
			};
		}
		throw protocolError('KeepPeek returned an unsupported audio delivery mode.');
	}

	async subscribeEvents(subscriptionId: string, sourceIds: readonly string[]): Promise<void> {
		await this.request({
			case: 'subscribeEvents',
			value: create(SubscribeEventsSchema, {
				subscriptionId,
				sourceIds: [...sourceIds],
				eventTypes: [],
				attachmentRoutes: [],
				mediaKinds: []
			})
		});
	}

	async queryTimeline(options: {
		sourceId: string;
		startMs: number;
		endMs: number;
		bucketMs?: number;
	}): Promise<TimelineQueryData> {
		const queryId = `ha-tl-${++this.#timelineSeq}`;
		const completed = new Promise<TimelineQueryData>((resolve, reject) => {
			const timer = setTimeout(() => {
				this.#timelineQueries.delete(queryId);
				reject(protocolError('Timeline query timed out.'));
			}, requestTimeoutMs);
			this.#timelineQueries.set(queryId, { ranges: [], events: [], timer, resolve, reject });
		});
		void completed.catch(() => undefined);
		try {
			const result = await this.request({
				case: 'storedMediaCommand',
				value: create(StoredMediaCommandSchema, {
					action: {
						case: 'queryTimeline',
						value: create(QueryStoredMediaTimelineSchema, {
							queryId,
							sourceIds: [options.sourceId],
							startTime: timestampFromDate(new Date(options.startMs)),
							endTime: timestampFromDate(new Date(options.endMs)),
							payloadTypes: [],
							availabilityBucket:
								options.bucketMs && options.bucketMs > 0
									? durationFromMs(options.bucketMs)
									: undefined,
							channel: DataChannelKind.RELIABLE_DATA,
							omitAvailability: false,
							events: create(StoredMediaEventQuerySchema, {
								eventTypes: [],
								includeAttachments: false
							})
						})
					}
				})
			});
			if (result.case !== 'storedMediaQueryDelivery') {
				throw protocolError('KeepPeek returned an unexpected timeline query response.');
			}
			return await completed;
		} catch (error) {
			const pending = this.#timelineQueries.get(queryId);
			if (pending) {
				clearTimeout(pending.timer);
				this.#timelineQueries.delete(queryId);
			}
			throw error;
		}
	}

	async openStoredMedia(options: {
		storedMediaId: string;
		sourceId: string;
		streamId: string;
		timestampMs: number;
		endTimeMs: number;
		mode: 'playback' | 'scrub';
		playing: boolean;
		playbackRate: number;
		dedicatedChannels?: boolean;
	}): Promise<StoredMediaState | null> {
		const mode = options.mode === 'scrub' ? StoredMediaMode.SCRUB : StoredMediaMode.PLAYBACK;
		const mediaChannel = options.dedicatedChannels
			? mode === StoredMediaMode.SCRUB
				? DataChannelKind.STORED_MEDIA_SCRUB
				: DataChannelKind.STORED_MEDIA
			: DataChannelKind.RELIABLE_DATA;
		const result = await this.request({
			case: 'storedMediaCommand',
			value: create(StoredMediaCommandSchema, {
				action: {
					case: 'open',
					value: create(OpenStoredMediaSchema, {
						storedMediaId: options.storedMediaId,
						sourceId: options.sourceId,
						streamId: options.streamId,
						timestamp: timestampFromDate(new Date(options.timestampMs)),
						endTime: timestampFromDate(new Date(options.endTimeMs)),
						mode,
						playing: mode === StoredMediaMode.SCRUB ? false : options.playing,
						playbackRate: options.playbackRate,
						mediaChannel,
						dataPayloadRoutes: [],
						maxBufferDuration: durationFromMs(10_000)
					})
				}
			})
		});
		return result.case === 'storedMediaState' ? result.value : null;
	}

	async seekStoredMedia(
		storedMediaId: string,
		timestampMs: number
	): Promise<StoredMediaState | null> {
		const result = await this.request({
			case: 'storedMediaCommand',
			value: create(StoredMediaCommandSchema, {
				action: {
					case: 'seek',
					value: create(SeekStoredMediaSchema, {
						storedMediaId,
						timestamp: timestampFromDate(new Date(timestampMs))
					})
				}
			})
		});
		return result.case === 'storedMediaState' ? result.value : null;
	}

	async setStoredMediaPlayback(
		storedMediaId: string,
		options: { playing?: boolean; playbackRate?: number; mode?: 'playback' | 'scrub' }
	): Promise<StoredMediaState | null> {
		const result = await this.request({
			case: 'storedMediaCommand',
			value: create(StoredMediaCommandSchema, {
				action: {
					case: 'setPlayback',
					value: create(SetStoredMediaPlaybackSchema, {
						storedMediaId,
						playing: options.playing,
						playbackRate: options.playbackRate,
						mode:
							options.mode === undefined
								? undefined
								: options.mode === 'scrub'
									? StoredMediaMode.SCRUB
									: StoredMediaMode.PLAYBACK
					})
				}
			})
		});
		return result.case === 'storedMediaState' ? result.value : null;
	}

	async refillStoredMedia(
		storedMediaId: string,
		playbackTimeMs: number
	): Promise<StoredMediaState | null> {
		const result = await this.request({
			case: 'storedMediaCommand',
			value: create(StoredMediaCommandSchema, {
				action: {
					case: 'refill',
					value: create(RefillStoredMediaSchema, {
						storedMediaId,
						playbackTime: timestampFromDate(new Date(playbackTimeMs))
					})
				}
			})
		});
		return result.case === 'storedMediaState' ? result.value : null;
	}

	async closeStoredMedia(storedMediaId: string): Promise<void> {
		await this.request({
			case: 'storedMediaCommand',
			value: create(StoredMediaCommandSchema, {
				action: { case: 'close', value: create(CloseStoredMediaSchema, { storedMediaId }) }
			})
		});
	}

	async unsubscribe(subscriptionId: string): Promise<void> {
		await this.request({
			case: 'unsubscribe',
			value: create(UnsubscribeSchema, { subscriptionIds: [subscriptionId] })
		});
		this.#subscriptions.delete(subscriptionId);
		this.#audioSubscriptions.delete(subscriptionId);
	}

	primeAudio(): void {
		this.#audio.prime();
	}

	setMediaDataMuted(bindingId: string, muted: boolean): void {
		this.#audio.setMuted(bindingId, muted);
	}

	releaseMediaDataBinding(bindingId: string): void {
		this.#audio.releaseBinding(bindingId);
		this.#audioCodecs.delete(bindingId);
	}

	startTalkback(sourceId: string, signal?: AbortSignal): Promise<void> {
		return this.#talkback.start(sourceId, signal);
	}

	stopTalkback(): Promise<void> {
		return this.#talkback.stop();
	}

	async playQuickReply(sourceId: string, assetId: string): Promise<void> {
		await this.request({
			case: 'cameraControlCommand',
			value: create(CameraControlCommandSchema, {
				action: {
					case: 'playQuickReply',
					value: create(PlayQuickReplySchema, { sourceId, assetId })
				}
			})
		});
	}

	async playChime(sourceId: string, assetId: string): Promise<void> {
		await this.request({
			case: 'cameraControlCommand',
			value: create(CameraControlCommandSchema, {
				action: { case: 'playChime', value: create(PlayChimeSchema, { sourceId, assetId }) }
			})
		});
	}

	async ptzContinuous(
		sourceId: string,
		movement: { pan: number; tilt: number; zoom: number }
	): Promise<void> {
		await this.request({
			case: 'cameraControlCommand',
			value: create(CameraControlCommandSchema, {
				action: {
					case: 'ptz',
					value: create(PtzCommandSchema, {
						sourceId,
						action: { case: 'continuous', value: create(PtzContinuousSchema, movement) }
					})
				}
			})
		});
	}

	async ptzStop(sourceId: string): Promise<void> {
		await this.request({
			case: 'cameraControlCommand',
			value: create(CameraControlCommandSchema, {
				action: {
					case: 'ptz',
					value: create(PtzCommandSchema, {
						sourceId,
						action: { case: 'stop', value: create(PtzStopSchema) }
					})
				}
			})
		});
	}

	async listPtzPresets(sourceId: string): Promise<Array<{ id: number; name: string }>> {
		const result = await this.request({
			case: 'cameraControlCommand',
			value: create(CameraControlCommandSchema, {
				action: {
					case: 'ptz',
					value: create(PtzCommandSchema, {
						sourceId,
						action: { case: 'listPresets', value: create(PtzPresetListSchema) }
					})
				}
			})
		});
		if (result.case !== 'ptzResult') return [];
		return result.value.presets.map((preset) => ({ id: preset.presetId, name: preset.name }));
	}

	async gotoPtzPreset(sourceId: string, presetId: number): Promise<void> {
		await this.request({
			case: 'cameraControlCommand',
			value: create(CameraControlCommandSchema, {
				action: {
					case: 'ptz',
					value: create(PtzCommandSchema, {
						sourceId,
						action: { case: 'gotoPreset', value: create(PtzPresetGotoSchema, { presetId }) }
					})
				}
			})
		});
	}

	async getSnapshot(sourceId: string, maxDimension = 1280): Promise<SnapshotResult> {
		const result = await this.request({
			case: 'cameraControlCommand',
			value: create(CameraControlCommandSchema, {
				action: {
					case: 'getSnapshot',
					value: create(GetCameraSnapshotSchema, {
						sourceId,
						maxDimension,
						allowDataChannelChunking: true
					})
				}
			})
		});
		if (result.case !== 'cameraSnapshotResult') {
			throw protocolError('KeepPeek returned an unexpected snapshot response.');
		}
		const contentType = result.value.contentType?.trim().toLowerCase() || 'image/jpeg';
		if (
			contentType !== 'image/jpeg' &&
			contentType !== 'image/png' &&
			contentType !== 'image/webp'
		) {
			throw protocolError('Unsupported camera snapshot format.');
		}
		const transferId = result.value.transferId?.trim();
		if (!transferId) {
			if (result.value.payload.byteLength > maxSnapshotBytes) {
				throw protocolError('Camera snapshot exceeded maximum allowed size.');
			}
			return {
				dataUrl: `data:${contentType};base64,${encodeBase64(result.value.payload)}`,
				contentType,
				width: result.value.width,
				height: result.value.height
			};
		}
		const chunkCount = result.value.chunkCount ?? 0;
		const totalBytes =
			result.value.totalBytes === undefined ? null : Number(result.value.totalBytes);
		if (
			chunkCount <= 0 ||
			chunkCount > maxSnapshotChunks ||
			(totalBytes !== null && totalBytes > maxSnapshotBytes) ||
			this.#snapshots.size >= maxSnapshotTransfers
		) {
			throw protocolError('Camera snapshot transfer bounds exceeded.');
		}
		return await new Promise<SnapshotResult>((resolve, reject) => {
			const timer = setTimeout(() => {
				this.#snapshots.delete(transferId);
				reject(protocolError('Camera snapshot transfer timed out.'));
			}, requestTimeoutMs);
			this.#snapshots.set(transferId, {
				contentType,
				width: result.value.width,
				height: result.value.height,
				chunkCount,
				totalBytes,
				chunks: new Map(),
				receivedBytes: 0,
				timer,
				resolve,
				reject
			});
		});
	}

	async getVideoStats(mid: string): Promise<VideoTileStats | null> {
		const transceiver = this.#mids.get(mid);
		if (!transceiver || this.#closed || !transceiver.receiver.getStats) return null;
		const report = await transceiver.receiver.getStats();
		let width = 0;
		let height = 0;
		let fps = 0;
		let codecId = '';
		let bytesReceived = 0;
		let timestampMs = 0;
		const codecs = new Map<string, string>();
		for (const stat of report.values()) {
			if (stat.type === 'codec' && typeof stat.mimeType === 'string') {
				codecs.set(stat.id, stat.mimeType.replace(/^video\//i, '').toUpperCase());
			} else if (stat.type === 'inbound-rtp' && stat.kind === 'video') {
				width = Number(stat.frameWidth ?? 0);
				height = Number(stat.frameHeight ?? 0);
				fps = Math.round(Number(stat.framesPerSecond ?? 0));
				codecId = typeof stat.codecId === 'string' ? stat.codecId : '';
				bytesReceived = Number(stat.bytesReceived ?? 0);
				timestampMs = Number(stat.timestamp ?? 0);
			}
		}
		const prev = this.#statsPrev.get(mid);
		let bitrateKbps = 0;
		if (prev && timestampMs > prev.timestampMs && bytesReceived >= prev.bytesReceived) {
			const deltaSeconds = (timestampMs - prev.timestampMs) / 1000;
			bitrateKbps = Math.round(((bytesReceived - prev.bytesReceived) * 8) / deltaSeconds / 1000);
		}
		if (timestampMs > 0) this.#statsPrev.set(mid, { bytesReceived, timestampMs });
		return {
			width,
			height,
			fps,
			codec: codecs.get(codecId) ?? '',
			bitrateKbps
		};
	}

	stream(mid: string): MediaStream | null {
		return this.mediaStream(mid, this.#mids, this.#streams);
	}

	audioStream(mid: string): MediaStream | null {
		return this.mediaStream(mid, this.#audioMids, this.#audioStreams);
	}

	private mediaStream(
		mid: string,
		mids: Map<string, RTCRtpTransceiver>,
		cache: Map<string, MediaStream>
	): MediaStream | null {
		const transceiver = mids.get(mid);
		if (!transceiver || this.#closed) return null;
		let stream = cache.get(mid);
		if (!stream) {
			stream = new MediaStream([transceiver.receiver.track]);
			cache.set(mid, stream);
		}
		return stream;
	}

	async #sendStartTalkback(sourceId: string): Promise<void> {
		await this.request({
			case: 'talkbackCommand',
			value: create(TalkbackCommandSchema, {
				action: {
					case: 'start',
					value: create(StartTalkbackSchema, {
						target: create(TalkbackTargetSchema, {
							selection: { case: 'sourceId', value: sourceId }
						})
					})
				}
			})
		});
	}

	async #sendStopTalkback(): Promise<void> {
		await this.request({
			case: 'talkbackCommand',
			value: create(TalkbackCommandSchema, {
				action: { case: 'stop', value: create(StopTalkbackSchema) }
			})
		});
	}

	private request(command: Request['command']): Promise<Ok['result']> {
		const channel = this.#control;
		if (this.#closed || channel?.readyState !== 'open') {
			return Promise.reject(protocolError('The live session is closed.'));
		}
		if (
			this.#pending.size >= maxPendingRequests ||
			channel.bufferedAmount > maxControlMessageBytes
		) {
			return Promise.reject(protocolError('Too many live requests are pending.'));
		}
		const requestId = this.#requestId;
		this.#requestId += 2n;
		return new Promise((resolve, reject) => {
			const timer = setTimeout(() => {
				this.#pending.delete(requestId);
				reject(protocolError('The live request timed out.'));
			}, requestTimeoutMs);
			this.#pending.set(requestId, { resolve, reject, timer });
			try {
				channel.send(
					toBinary(
						ControlEnvelopeSchema,
						create(ControlEnvelopeSchema, {
							message: { case: 'request', value: create(RequestSchema, { requestId, command }) }
						})
					)
				);
			} catch {
				clearTimeout(timer);
				this.#pending.delete(requestId);
				reject(protocolError('The live request could not be sent.'));
			}
		});
	}

	private receiveControl(data: unknown): void {
		if (this.#closed) return;
		if (!(data instanceof ArrayBuffer) || data.byteLength > maxControlMessageBytes) {
			this.#callbacks.failure(protocolError('KeepPeek sent an invalid control message.'));
			return;
		}
		try {
			const { message } = fromBinary(ControlEnvelopeSchema, new Uint8Array(data));
			if (message.case === 'notification') {
				this.handleNotification(message.value.event);
			} else if (message.case === 'response') {
				const pending = this.#pending.get(message.value.requestId);
				if (!pending) return;
				this.#pending.delete(message.value.requestId);
				clearTimeout(pending.timer);
				if (message.value.result.case === 'ok') pending.resolve(message.value.result.value.result);
				else pending.reject(new CardSubscriptionError());
			}
		} catch {
			this.#callbacks.failure(protocolError('KeepPeek sent an invalid control message.'));
		}
	}

	private handleNotification(event: Notification['event']): void {
		if (event.case === 'initialCapabilities') {
			const capabilities = event.value;
			if (capabilities.cameras.length > 4096 || capabilities.sourceSessions.length > 4096) {
				throw protocolError('Too many camera sources.');
			}
			this.#capabilityWaiter?.(capabilities);
			this.#callbacks.capabilities(capabilities);
		} else if (event.case === 'cameraUpdated') {
			this.#callbacks.cameraUpdated?.(event.value);
		} else if (event.case === 'subscriptionStreamState') {
			this.#callbacks.streamState?.(event.value);
		} else if (event.case === 'liveEvent') {
			this.#callbacks.liveEvent?.(event.value);
		} else if (event.case === 'storedMediaState') {
			this.#callbacks.storedMediaState?.(event.value);
		} else if (event.case === 'talkbackState') {
			if (!event.value.microphoneActive) this.#talkback.handleServerStopped();
		} else if (event.case === 'mediaDataConfiguration') {
			const cfg = event.value;
			if (cfg.format?.format.case === 'audio') {
				const audio = cfg.format.format.value;
				void this.#audio.configureMediaData({
					bindingId: cfg.streamBindingId,
					codec: cfg.codec?.name ?? 'aac',
					decoderConfig: audio.decoderConfig,
					sampleRateHz: audio.sampleRateHz,
					channelCount: audio.channelCount
				});
			}
		}
	}

	private receiveDataMessage(data: unknown): void {
		if (
			this.#closed ||
			!(data instanceof ArrayBuffer) ||
			data.byteLength > maxControlMessageBytes
		) {
			return;
		}
		try {
			const envelope = fromBinary(MessageSchema, new Uint8Array(data));
			if (envelope.message.case === 'audio' && envelope.message.value.message.case === 'frame') {
				this.#audio.pushAudioFrame(envelope.message.value.message.value);
			} else if (
				envelope.message.case === 'cameraSnapshot' &&
				envelope.message.value.message.case === 'chunk'
			) {
				this.handleSnapshotChunk(envelope.message.value.message.value);
			} else if (envelope.message.case === 'storedMedia') {
				this.#callbacks.storedMediaMessage?.(envelope.message.value);
			} else if (envelope.message.case === 'storedMediaQuery') {
				const msg = envelope.message.value.message;
				if (msg.case === 'page') this.handleTimelinePage(msg.value);
				else if (msg.case === 'end') this.finishTimelineQuery(msg.value.queryId);
			}
		} catch {
			// Ignore malformed optional media/data frames without tearing down live video.
		}
	}

	private handleTimelinePage(page: StoredMediaQueryPage): void {
		const pending = this.#timelineQueries.get(page.queryId);
		if (!pending) return;
		for (const item of page.availability) {
			if (pending.ranges.length >= maxTimelineRanges) break;
			const startMs = protoTimestampMs(item.startTime);
			const endMs = protoTimestampMs(item.endTime);
			if (startMs !== null && endMs !== null && endMs > startMs) {
				pending.ranges.push({ startMs, endMs });
			}
		}
		for (const raw of page.events) {
			if (pending.events.length >= maxTimelineEvents) break;
			const mapped = mapProtoEvent(raw);
			if (mapped) {
				pending.events.push({
					eventId: mapped.eventId,
					sourceId: mapped.sourceId,
					eventType: mapped.eventType,
					startMs: mapped.startMs,
					endMs: mapped.endMs,
					confidence: mapped.confidence,
					zone: mapped.zone
				});
			}
		}
	}

	private finishTimelineQuery(queryId: string): void {
		const pending = this.#timelineQueries.get(queryId);
		if (!pending) return;
		clearTimeout(pending.timer);
		this.#timelineQueries.delete(queryId);
		pending.events.sort((left, right) => left.startMs - right.startMs);
		pending.resolve({ ranges: mergeCoverageRanges(pending.ranges), events: pending.events });
	}

	private handleSnapshotChunk(chunk: CameraSnapshotChunk): void {
		const pending = this.#snapshots.get(chunk.transferId);
		if (!pending) return;
		if (
			chunk.chunkCount !== pending.chunkCount ||
			chunk.chunkIndex >= pending.chunkCount ||
			pending.chunks.has(chunk.chunkIndex)
		) {
			return;
		}
		const nextBytes = pending.receivedBytes + chunk.payload.byteLength;
		if (
			nextBytes > maxSnapshotBytes ||
			(pending.totalBytes !== null && nextBytes > pending.totalBytes)
		) {
			clearTimeout(pending.timer);
			this.#snapshots.delete(chunk.transferId);
			pending.reject(protocolError('Camera snapshot exceeded maximum allowed size.'));
			return;
		}
		pending.chunks.set(chunk.chunkIndex, chunk.payload);
		pending.receivedBytes = nextBytes;
		if (pending.chunks.size !== pending.chunkCount) return;
		clearTimeout(pending.timer);
		this.#snapshots.delete(chunk.transferId);
		try {
			const merged = concatChunks(pending.chunks, pending.chunkCount, pending.receivedBytes);
			pending.resolve({
				dataUrl: `data:${pending.contentType};base64,${encodeBase64(merged)}`,
				contentType: pending.contentType,
				width: pending.width,
				height: pending.height
			});
		} catch (error) {
			pending.reject(error instanceof Error ? error : protocolError('Invalid camera snapshot.'));
		}
	}

	close(): Promise<void> {
		if (this.#closing) return this.#closing;
		this.#closed = true;
		const error = protocolError('The live session is closed.');
		this.#capabilityWaiter?.(error);
		for (const pending of this.#pending.values()) {
			clearTimeout(pending.timer);
			pending.reject(error);
		}
		this.#pending.clear();
		for (const snapshot of this.#snapshots.values()) {
			clearTimeout(snapshot.timer);
			snapshot.reject(error);
		}
		this.#snapshots.clear();
		for (const query of this.#timelineQueries.values()) {
			clearTimeout(query.timer);
			query.reject(error);
		}
		this.#timelineQueries.clear();
		this.#talkback.close();
		this.#audio.closeAll();
		for (const transceiver of this.#mids.values()) transceiver.receiver.track.stop();
		for (const transceiver of this.#audioMids.values()) transceiver.receiver.track.stop();
		this.#peer?.close();
		this.#mids.clear();
		this.#audioMids.clear();
		this.#streams.clear();
		this.#audioStreams.clear();
		this.#subscriptions.clear();
		this.#audioSubscriptions.clear();
		this.#audioCodecs.clear();
		this.#statsPrev.clear();
		this.#closing = this.finishClose();
		return this.#closing;
	}

	private finishClose(): Promise<void> {
		if (this.#sessionId) {
			return deleteDirectSession(this.#config, this.#sessionId);
		}
		if (!this.#creation) return Promise.resolve();
		return this.#creation.then(
			(session) => deleteDirectSession(this.#config, session.session_id),
			() => undefined
		);
	}
}
