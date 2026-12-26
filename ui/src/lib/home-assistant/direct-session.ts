import {
	AccessRole,
	DeliveryTransport,
	TalkbackDuplexMode,
	type CameraInfo,
	type CameraUpdated,
	type ServerCapabilities,
	type SourceSession
} from '../proto/webrtc_pb';

function replaceKnownCamera(
	capabilities: ServerCapabilities | null,
	update: CameraUpdated
): ServerCapabilities | null {
	if (!capabilities || !update.sourceId || update.camera?.sourceId !== update.sourceId) return null;
	const index = capabilities.cameras.findIndex((camera) => camera.sourceId === update.sourceId);
	if (index === -1) return null;
	const cameras = [...capabilities.cameras];
	cameras[index] = update.camera;
	return { ...capabilities, cameras };
}
import type { CardConfig, CardSource } from './config';
import {
	sourceKey,
	type AudioStreamState,
	type CameraCapabilities,
	type PtzMovement,
	type SessionAdapter,
	type SessionSnapshot,
	type SourceChoice,
	type StreamState,
	type TimelinePlaybackHandle
} from './connection-manager';
import { DirectEventBuffer } from './direct-events';
import {
	CardConnectionError,
	cardVersion,
	connectionError,
	evaluateVersionCompatibility
} from './direct-http';
import { CardSubscriptionError, DirectPeer } from './direct-peer';
import { DirectStoredPlayback, type StoredPlaybackStatus } from './direct-stored-media';

type PeerAdapter = Pick<DirectPeer, 'open' | 'close' | 'subscribe' | 'unsubscribe' | 'stream'> &
	Partial<
		Pick<
			DirectPeer,
			| 'serverInfo'
			| 'subscribeAudio'
			| 'audioStream'
			| 'primeAudio'
			| 'setMediaDataMuted'
			| 'releaseMediaDataBinding'
			| 'startTalkback'
			| 'stopTalkback'
			| 'playQuickReply'
			| 'playChime'
			| 'ptzContinuous'
			| 'ptzStop'
			| 'listPtzPresets'
			| 'gotoPtzPreset'
			| 'getSnapshot'
			| 'getVideoStats'
			| 'subscribeEvents'
			| 'queryTimeline'
			| 'openStoredMedia'
			| 'seekStoredMedia'
			| 'setStoredMediaPlayback'
			| 'refillStoredMedia'
			| 'closeStoredMedia'
		>
	>;

type PeerFactory = (callbacks: ConstructorParameters<typeof DirectPeer>[1]) => PeerAdapter;

type Binding = {
	signature: string;
	subscriptionId: string | null;
	mid: string | null;
	state: StreamState;
};

type AudioBinding = {
	signature: string;
	subscriptionId: string | null;
	mid: string | null;
	streamBindingId: string | null;
	state: AudioStreamState;
};

function mapCapabilities(
	camera: CameraInfo,
	session?: SourceSession,
	hasStoredMedia = false
): CameraCapabilities {
	const dev = camera.deviceCapabilities;
	const ptz = camera.ptz;
	const talkbackDuplex =
		dev?.talkbackDuplex === TalkbackDuplexMode.HALF_DUPLEX
			? 'half'
			: dev?.talkbackDuplex === TalkbackDuplexMode.FULL_DUPLEX
				? 'full'
				: 'unspecified';
	return {
		audio: Boolean(dev?.audio || session?.audio?.variants.length),
		twoWayAudio: Boolean(dev?.twoWayAudio),
		talkbackDuplex,
		quickReplies: (dev?.quickReplies ?? []).map((item) => ({
			id: item.assetId,
			label: item.displayName
		})),
		chimes: (dev?.chimes ?? []).map((item) => ({
			id: item.assetId,
			label: item.displayName
		})),
		ptz: {
			supported: Boolean(ptz?.supported),
			continuous: Boolean(ptz?.continuous),
			relative: Boolean(ptz?.relative),
			presets: Boolean(ptz?.presets),
			zoom: Boolean(ptz?.zoom)
		},
		privacyActive: Boolean(camera.privacy?.active),
		hasRecording: Boolean(dev?.recording || hasStoredMedia)
	};
}

function chooseAudioVariant(
	session: SourceSession
): { variantId: string; transport: 'rtp' | 'mediaData' } | null {
	const variants = session.audio?.variants ?? [];
	for (const variant of variants) {
		if (variant.deliveryTransports.includes(DeliveryTransport.RTP)) {
			return { variantId: variant.variantId, transport: 'rtp' };
		}
	}
	for (const variant of variants) {
		if (variant.deliveryTransports.includes(DeliveryTransport.RELIABLE_DATA)) {
			return { variantId: variant.variantId, transport: 'mediaData' };
		}
	}
	return variants[0] ? { variantId: variants[0].variantId, transport: 'rtp' } : null;
}

export class DirectSession implements SessionAdapter {
	#factory: PeerFactory;
	#notify: (snapshot: SessionSnapshot) => void;
	#peer: PeerAdapter | null = null;
	#capabilities: ServerCapabilities | null = null;
	#sources: readonly CardSource[] = [];
	#audioSources: readonly string[] = [];
	#eventSources: readonly string[] = [];
	#eventSubscriptionId: string | null = null;
	#eventSignature = '';
	#eventBuffer = new DirectEventBuffer();
	#playbacks = new Map<string, DirectStoredPlayback>();
	#bindings = new Map<string, Binding>();
	#audioBindings = new Map<string, AudioBinding>();
	#talkbackSourceId: string | null = null;
	#sequence = 0;
	#status: SessionSnapshot['status'] = 'connecting';
	#message: string | null = null;
	#dirty = false;
	#working: Promise<void> | null = null;
	#recovering: Promise<void> | null = null;
	#timer: ReturnType<typeof setTimeout> | undefined;
	#attempts = 0;
	#retryImmediately = false;
	#terminal = false;
	#closed = false;

	constructor(
		config: Pick<CardConfig, 'endpoint' | 'token'>,
		notify: (snapshot: SessionSnapshot) => void,
		factory?: PeerFactory
	) {
		this.#factory = factory ?? ((callbacks) => new DirectPeer(config, callbacks));
		this.#notify = notify;
	}

	configure(sources: readonly CardSource[]): void {
		this.#sources = [...sources];
		this.schedule();
	}

	setAudioSources(sourceIds: readonly string[]): void {
		this.#audioSources = [...sourceIds];
		this.schedule();
	}

	setEventSources(sourceIds: readonly string[]): void {
		this.#eventSources = [...new Set(sourceIds)].sort();
		this.schedule();
	}

	queryTimeline(sourceId: string, startMs: number, endMs: number) {
		if (!this.#peer?.queryTimeline) return Promise.resolve({ ranges: [], events: [] });
		const bucketMs = Math.max(10_000, Math.round((endMs - startMs) / 240));
		return this.#peer.queryTimeline({ sourceId, startMs, endMs, bucketMs });
	}

	async openTimelinePlayback(
		sourceId: string,
		timestampMs: number,
		endTimeMs: number,
		playbackRate: number,
		onstatus: (status: StoredPlaybackStatus) => void
	): Promise<TimelinePlaybackHandle | null> {
		const peer = this.#peer;
		if (!peer?.openStoredMedia || !peer.closeStoredMedia) return null;
		const streamId = this.preferredStoredStreamId(sourceId);
		const dedicatedChannels = Boolean(
			this.#capabilities?.capabilityIds.includes('keeppeek.stored-media-channels.v1')
		);
		await this.evictOldestPlayback();
		const storedMediaId = `ha-tlp-${++this.#sequence}`;
		let refilling = false;
		const player = new DirectStoredPlayback(storedMediaId, timestampMs, {
			onStatus: onstatus,
			onRefill: (playbackTimeMs) => {
				if (refilling) return;
				refilling = true;
				void peer
					.refillStoredMedia?.(storedMediaId, playbackTimeMs)
					.then((state) => {
						if (state) player.applyState(state);
					})
					.catch(() => undefined)
					.finally(() => {
						refilling = false;
					});
			},
			onCloseRpc: async () => {
				this.#playbacks.delete(storedMediaId);
				await peer.closeStoredMedia?.(storedMediaId);
			}
		});
		this.#playbacks.set(storedMediaId, player);
		try {
			const initial = await peer.openStoredMedia({
				storedMediaId,
				sourceId,
				streamId,
				timestampMs,
				endTimeMs,
				mode: 'playback',
				playing: true,
				playbackRate,
				dedicatedChannels
			});
			if (initial) player.applyState(initial);
		} catch {
			player.setError('Could not open recorded playback for this camera.');
		}
		return this.buildTimelineHandle(peer, storedMediaId, player);
	}

	private preferredStoredStreamId(sourceId: string): string {
		const storedCap = this.#capabilities?.storedMediaSources.find(
			(item) => item.sourceId === sourceId
		);
		return (
			storedCap?.streams.find((stream) => stream.streamId === 'main')?.streamId ??
			storedCap?.streams[0]?.streamId ??
			'main'
		);
	}

	private async evictOldestPlayback(): Promise<void> {
		if (this.#playbacks.size < 2) return;
		const oldest = this.#playbacks.values().next().value;
		if (!oldest) return;
		this.#playbacks.delete(oldest.storedMediaId);
		await oldest.close();
	}

	private buildTimelineHandle(
		peer: PeerAdapter,
		storedMediaId: string,
		player: DirectStoredPlayback
	): TimelinePlaybackHandle {
		const apply = (
			state: Awaited<ReturnType<NonNullable<PeerAdapter['seekStoredMedia']>>> | undefined
		) => {
			if (state) player.applyState(state);
		};
		return {
			seek: async (nextMs: number) => {
				apply(
					await peer.setStoredMediaPlayback?.(storedMediaId, { mode: 'playback', playing: true })
				);
				apply(await peer.seekStoredMedia?.(storedMediaId, nextMs));
			},
			scrub: async (nextMs: number) => {
				// Keep scrub in playback mode paused so MSE renders preview frames directly.
				apply(
					await peer.setStoredMediaPlayback?.(storedMediaId, { mode: 'playback', playing: false })
				);
				apply(await peer.seekStoredMedia?.(storedMediaId, nextMs));
			},
			setPlaying: async (playing: boolean) => {
				apply(await peer.setStoredMediaPlayback?.(storedMediaId, { playing, mode: 'playback' }));
			},
			setRate: async (rate: number) => {
				apply(await peer.setStoredMediaPlayback?.(storedMediaId, { playbackRate: rate }));
			},
			refill: async (playbackTimeMs: number) => {
				apply(await peer.refillStoredMedia?.(storedMediaId, playbackTimeMs));
			},
			updateMediaTime: (seconds: number) => player.updateMediaTime(seconds),
			close: () => player.close()
		};
	}

	setAudioMuted(sourceId: string, muted: boolean): void {
		if (!muted) this.#peer?.primeAudio?.();
		const binding = this.#audioBindings.get(sourceId);
		if (binding?.streamBindingId) {
			this.#peer?.setMediaDataMuted?.(binding.streamBindingId, muted);
		}
	}

	startTalkback(sourceId: string, signal?: AbortSignal): Promise<void> {
		return this.#peer?.startTalkback?.(sourceId, signal) ?? Promise.resolve();
	}

	stopTalkback(): Promise<void> {
		return this.#peer?.stopTalkback?.() ?? Promise.resolve();
	}

	playQuickReply(sourceId: string, assetId: string): Promise<void> {
		return this.#peer?.playQuickReply?.(sourceId, assetId) ?? Promise.resolve();
	}

	playChime(sourceId: string, assetId: string): Promise<void> {
		return this.#peer?.playChime?.(sourceId, assetId) ?? Promise.resolve();
	}

	ptzContinuous(sourceId: string, movement: PtzMovement): Promise<void> {
		return this.#peer?.ptzContinuous?.(sourceId, movement) ?? Promise.resolve();
	}

	ptzStop(sourceId: string): Promise<void> {
		return this.#peer?.ptzStop?.(sourceId) ?? Promise.resolve();
	}

	listPtzPresets(sourceId: string) {
		return this.#peer?.listPtzPresets?.(sourceId) ?? Promise.resolve([]);
	}

	gotoPtzPreset(sourceId: string, presetId: number): Promise<void> {
		return this.#peer?.gotoPtzPreset?.(sourceId, presetId) ?? Promise.resolve();
	}

	captureSnapshot(sourceId: string, maxDimension?: number) {
		return this.#peer?.getSnapshot?.(sourceId, maxDimension) ?? Promise.resolve(null);
	}

	getVideoStats(key: string) {
		const mid = this.#bindings.get(key)?.mid;
		if (!mid || !this.#peer?.getVideoStats) return Promise.resolve(null);
		return this.#peer.getVideoStats(mid);
	}

	private schedule(): void {
		this.#dirty = true;
		if (this.#working || this.#recovering || this.#timer || this.#terminal || this.#closed) return;
		this.#working = Promise.resolve()
			.then(() => this.synchronize())
			.catch((error: unknown) => this.recover(error))
			.finally(() => {
				this.#working = null;
				if (this.#dirty) this.schedule();
			});
	}

	private async synchronize(): Promise<void> {
		this.#dirty = false;
		if (this.#closed) return;
		if (!this.#peer) await this.open();
		const peer = this.#peer;
		if (!peer || this.#closed) return;
		await this.reconcileVideo(peer);
		if (peer !== this.#peer || this.#closed) return;
		await this.reconcileAudio(peer);
		if (peer !== this.#peer || this.#closed) return;
		await this.reconcileEvents(peer);
		if (peer === this.#peer) this.emit();
	}

	private async reconcileEvents(peer: PeerAdapter): Promise<void> {
		if (!peer.subscribeEvents) return;
		const signature = JSON.stringify(this.#eventSources);
		if (signature === this.#eventSignature) return;
		if (this.#eventSubscriptionId) {
			const prevId = this.#eventSubscriptionId;
			this.#eventSubscriptionId = null;
			await peer.unsubscribe(prevId);
			if (peer !== this.#peer) return;
		}
		this.#eventSignature = signature;
		if (this.#eventSources.length === 0) return;
		const subscriptionId = `ha-ev-${++this.#sequence}`;
		this.#eventSubscriptionId = subscriptionId;
		try {
			await peer.subscribeEvents(subscriptionId, this.#eventSources);
		} catch (error) {
			if (peer !== this.#peer) return;
			if (error instanceof CardSubscriptionError) this.#eventSubscriptionId = null;
			else throw error;
		}
	}

	private async reconcileVideo(peer: PeerAdapter): Promise<void> {
		const desired = new Set(this.#sources.map(sourceKey));
		for (const [key, binding] of this.#bindings) {
			if (desired.has(key)) continue;
			this.#bindings.delete(key);
			if (binding.subscriptionId) await peer.unsubscribe(binding.subscriptionId);
			if (peer !== this.#peer) return;
		}
		await Promise.all(this.#sources.map((source) => this.synchronizeSource(peer, source)));
	}

	private async reconcileAudio(peer: PeerAdapter): Promise<void> {
		if (!peer.subscribeAudio) return;
		const desired = new Set(this.#audioSources);
		for (const [sourceId, binding] of this.#audioBindings) {
			if (desired.has(sourceId)) continue;
			this.#audioBindings.delete(sourceId);
			if (binding.streamBindingId) peer.releaseMediaDataBinding?.(binding.streamBindingId);
			if (binding.subscriptionId) await peer.unsubscribe(binding.subscriptionId);
			if (peer !== this.#peer) return;
		}
		await Promise.all(
			this.#audioSources.map((sourceId) => this.synchronizeAudioSource(peer, sourceId))
		);
	}

	private createPeerCallbacks(): ConstructorParameters<typeof DirectPeer>[1] {
		let peerRef: PeerAdapter | null = null;
		const isActive = () => peerRef !== null && peerRef === this.#peer;
		const callbacks: ConstructorParameters<typeof DirectPeer>[1] = {
			capabilities: (capabilities) => {
				if (!isActive()) return;
				this.#capabilities = capabilities;
				this.schedule();
			},
			cameraUpdated: (update) => {
				if (!isActive()) return;
				const next = replaceKnownCamera(this.#capabilities, update);
				if (next) {
					this.#capabilities = next;
					this.emit();
				}
			},
			streamState: (update) => {
				if (!isActive()) return;
				for (const binding of this.#bindings.values()) {
					if (binding.subscriptionId === update.subscriptionId && update.activeVariantId) {
						binding.state = { ...binding.state, activeVariant: update.activeVariantId };
						this.emit();
					}
				}
			},
			talkbackChanged: (sourceId) => {
				if (!isActive()) return;
				this.#talkbackSourceId = sourceId;
				this.emit();
			},
			liveEvent: (event) => {
				if (isActive() && this.#eventBuffer.push(event)) this.emit();
			},
			storedMediaState: (state) => {
				if (isActive()) this.#playbacks.get(state.storedMediaId)?.applyState(state);
			},
			storedMediaMessage: (message) => {
				if (!isActive()) return;
				const inner = message.message;
				if (inner.case === 'initialization' || inner.case === 'fragment') {
					this.#playbacks.get(inner.value.storedMediaId)?.handleMessage(message);
				}
			},
			track: (mid) => {
				if (!isActive() || !peerRef) return;
				this.handleVideoTrack(peerRef, mid);
			},
			audioTrack: (mid) => {
				if (!isActive() || !peerRef) return;
				this.handleAudioTrack(peerRef, mid);
			},
			failure: (error) => {
				if (isActive()) void this.recover(error);
			}
		};
		return Object.assign(callbacks, {
			bindPeer: (peer: PeerAdapter) => {
				peerRef = peer;
			}
		});
	}

	private handleVideoTrack(peer: PeerAdapter, mid: string): void {
		for (const binding of this.#bindings.values()) {
			if (binding.mid === mid) {
				binding.state = {
					...binding.state,
					status: 'live',
					stream: peer.stream(mid),
					message: null
				};
			}
		}
		this.emit();
	}

	private handleAudioTrack(peer: PeerAdapter, mid: string): void {
		for (const binding of this.#audioBindings.values()) {
			if (binding.mid === mid) {
				binding.state = {
					...binding.state,
					status: 'live',
					stream: peer.audioStream?.(mid) ?? null
				};
			}
		}
		this.emit();
	}

	private async open(): Promise<void> {
		const callbacks = this.createPeerCallbacks();
		const peer: PeerAdapter = this.#factory(callbacks);
		(callbacks as { bindPeer?: (peer: PeerAdapter) => void }).bindPeer?.(peer);
		this.#peer = peer;
		this.#capabilities = await peer.open();
		if (peer !== this.#peer || this.#closed) return;
		this.#status = 'ready';
		this.#message = null;
	}

	private async synchronizeSource(peer: PeerAdapter, source: CardSource): Promise<void> {
		const key = sourceKey(source);
		const live = this.#capabilities?.sourceSessions.find(
			(session) => session.sourceId === source.source_id && session.video
		);
		const signature = JSON.stringify([
			live?.sourceSessionId,
			live?.video?.variants.map((variant) => variant.variantId)
		]);
		const previous = this.#bindings.get(key);
		if (previous?.signature === signature) return;
		if (previous?.subscriptionId) await peer.unsubscribe(previous.subscriptionId);
		if (peer !== this.#peer) return;
		const known = this.#capabilities?.cameras.some(
			(camera) => camera.sourceId === source.source_id
		);
		const binding: Binding = {
			signature,
			subscriptionId: null,
			mid: null,
			state: {
				status: 'unavailable',
				stream: null,
				message: known
					? 'Camera offline. Check its device connection.'
					: 'Unknown source ID. Choose a source listed by this server.'
			}
		};
		this.#bindings.set(key, binding);
		if (!live) return;
		binding.subscriptionId = `ha-${++this.#sequence}`;
		binding.state = { status: 'connecting', stream: null, message: null };
		try {
			const result = await peer.subscribe({
				subscriptionId: binding.subscriptionId,
				sourceSessionId: live.sourceSessionId,
				quality: source.quality
			});
			if (peer !== this.#peer) return;
			binding.mid = result.mid;
			binding.state = {
				status: 'live',
				stream: peer.stream(result.mid),
				message: null,
				mid: result.mid,
				activeVariant: result.variantId || null
			};
		} catch (error) {
			if (peer !== this.#peer) return;
			if (!(error instanceof CardSubscriptionError)) throw error;
			binding.subscriptionId = null;
			binding.state = { status: 'unavailable', stream: null, message: error.message };
		}
	}

	private async synchronizeAudioSource(peer: PeerAdapter, sourceId: string): Promise<void> {
		if (!peer.subscribeAudio) return;
		const live = this.#capabilities?.sourceSessions.find(
			(session) => session.sourceId === sourceId && session.audio?.variants.length
		);
		const choice = live ? chooseAudioVariant(live) : null;
		const signature = JSON.stringify([live?.sourceSessionId, choice?.variantId, choice?.transport]);
		const previous = this.#audioBindings.get(sourceId);
		if (previous?.signature === signature) return;
		if (previous?.streamBindingId) peer.releaseMediaDataBinding?.(previous.streamBindingId);
		if (previous?.subscriptionId) await peer.unsubscribe(previous.subscriptionId);
		if (peer !== this.#peer) return;
		const binding: AudioBinding = {
			signature,
			subscriptionId: null,
			mid: null,
			streamBindingId: null,
			state: { status: 'unavailable', stream: null, delivery: null }
		};
		this.#audioBindings.set(sourceId, binding);
		if (!live || !choice) return;
		binding.subscriptionId = `ha-audio-${++this.#sequence}`;
		binding.state = { status: 'connecting', stream: null, delivery: choice.transport };
		try {
			const result = await peer.subscribeAudio({
				sourceSessionId: live.sourceSessionId,
				subscriptionId: binding.subscriptionId,
				variantId: choice.variantId,
				transport: choice.transport
			});
			if (peer !== this.#peer) return;
			if (result.delivery === 'rtp') {
				binding.mid = result.mid;
				binding.state = {
					status: 'live',
					stream: peer.audioStream?.(result.mid) ?? null,
					delivery: 'rtp'
				};
			} else {
				binding.streamBindingId = result.streamBindingId;
				binding.state = {
					status: 'live',
					stream: null,
					delivery: 'mediaData',
					bindingId: result.streamBindingId
				};
			}
		} catch (error) {
			if (peer !== this.#peer) return;
			if (!(error instanceof CardSubscriptionError)) throw error;
			binding.subscriptionId = null;
			binding.state = { status: 'unavailable', stream: null, delivery: null };
		}
	}

	private recover(error: unknown): Promise<void> {
		if (this.#closed) return Promise.resolve();
		if (this.#recovering) return this.#recovering;
		clearTimeout(this.#timer);
		this.#timer = undefined;
		const failure = connectionError(error);
		this.#terminal =
			failure.kind === 'authentication' || failure.kind === 'version' || this.#attempts >= 8;
		this.#status = this.#terminal ? 'error' : 'reconnecting';
		this.#message = failure.message;
		const peer = this.#peer;
		this.#peer = null;
		this.#bindings.clear();
		this.#audioBindings.clear();
		this.#eventSubscriptionId = null;
		this.#eventSignature = '';
		for (const player of this.#playbacks.values()) void player.close();
		this.#playbacks.clear();
		this.#talkbackSourceId = null;
		this.#capabilities = null;
		this.emit();
		const delayMs = this.#retryImmediately ? 0 : Math.min(1000 * 2 ** this.#attempts++, 30_000);
		this.#recovering = (peer?.close() ?? Promise.resolve())
			.catch((closeError: unknown) => {
				this.#terminal = true;
				this.#status = 'error';
				this.#message = connectionError(closeError).message;
				this.emit();
			})
			.then(() => {
				if (this.#closed || this.#terminal) return;
				const retryDelayMs = this.#retryImmediately ? 0 : delayMs;
				this.#retryImmediately = false;
				this.#timer = setTimeout(() => {
					this.#timer = undefined;
					this.schedule();
				}, retryDelayMs);
			})
			.finally(() => {
				this.#recovering = null;
			});
		return this.#recovering;
	}

	retry(): void {
		this.#attempts = 0;
		this.#terminal = false;
		this.#retryImmediately = true;
		void this.recover(new CardConnectionError('network', 'Reconnecting to KeepPeek.'));
	}

	async close(): Promise<void> {
		if (this.#closed) return;
		this.#closed = true;
		clearTimeout(this.#timer);
		const peer = this.#peer;
		this.#peer = null;
		this.#bindings.clear();
		this.#audioBindings.clear();
		this.#eventSubscriptionId = null;
		this.#eventSignature = '';
		const activePlaybacks = [...this.#playbacks.values()];
		this.#playbacks.clear();
		this.#talkbackSourceId = null;
		this.#status = 'closed';
		await Promise.all([
			peer?.close(),
			this.#recovering,
			...activePlaybacks.map((player) => player.close())
		]);
	}

	private emit(): void {
		if (this.#closed) return;
		const advertisedCaps = this.#capabilities?.capabilityIds ?? [];
		const storedMediaCapable =
			advertisedCaps.length === 0 || advertisedCaps.includes('keeppeek.stored-media-channels.v1');
		const storedIds = new Set(
			storedMediaCapable
				? (this.#capabilities?.storedMediaSources ?? []).map((item) => item.sourceId)
				: []
		);
		const sessionsBySource = new Map<string, SourceSession>();
		for (const session of this.#capabilities?.sourceSessions ?? []) {
			if (session.sourceId) sessionsBySource.set(session.sourceId, session);
		}
		const cameras = new Map<string, SourceChoice>();
		for (const camera of this.#capabilities?.cameras ?? []) {
			const session = sessionsBySource.get(camera.sourceId);
			const caps = mapCapabilities(camera, session, storedIds.has(camera.sourceId));
			if (!storedMediaCapable) caps.hasRecording = false;
			cameras.set(camera.sourceId, {
				source_id: camera.sourceId,
				title: camera.displayName || camera.sourceId,
				available: Boolean(session?.video),
				capabilities: caps
			});
		}
		for (const session of this.#capabilities?.sourceSessions ?? []) {
			if (!session.sourceId || !session.video || cameras.has(session.sourceId)) continue;
			cameras.set(session.sourceId, {
				source_id: session.sourceId,
				title: session.displayName || session.sourceId,
				available: true
			});
		}
		const serverInfo = this.#peer?.serverInfo?.() ?? null;
		const compatibility = evaluateVersionCompatibility(cardVersion, serverInfo);
		this.#notify({
			status: this.#status,
			message: this.#message,
			cameras: [...cameras.values()],
			streams: new Map([...this.#bindings].map(([key, binding]) => [key, binding.state])),
			audioStreams: new Map(
				[...this.#audioBindings].map(([sourceId, binding]) => [sourceId, binding.state])
			),
			events: this.#eventBuffer.list(),
			isAdmin: this.#capabilities?.accessSession?.role === AccessRole.ADMINISTRATOR,
			talkbackSourceId: this.#talkbackSourceId,
			serverVersion: serverInfo?.serverVersion ?? null,
			compatibilityNotice: compatibility.status === 'notice' ? compatibility.message : null
		});
	}
}
