import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { flushSync } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
	AccessRole,
	CameraInfoSchema,
	CameraUpdatedSchema,
	DeliveryTransport,
	MediaKind,
	type SubscribeMedia,
	ConnectionUpdateSchema,
	ControlEnvelopeSchema,
	LiveQualityDiagnosticsSchema,
	LiveQualitySelectionReason,
	MediaStreamCapabilitySchema,
	MediaVariantCapabilitySchema,
	MessageSchema,
	NotificationSchema,
	OkSchema,
	ResponseSchema,
	RtpDeliverySchema,
	ServerCapabilitiesSchema,
	SourceSessionSchema,
	SubscriptionResultSchema,
	SubscriptionStreamStateSchema,
	TalkbackDuplexMode,
	TalkbackStateSchema,
	type LiveQualityDiagnostics,
	type Notification,
	type Ok,
	type Request
} from './proto/webrtc_pb';

const api = vi.hoisted(() => ({
	createSession: vi.fn(),
	deleteSession: vi.fn()
}));

vi.mock('./api', async (load) => ({ ...(await load<typeof import('./api')>()), ...api }));
import { ApiRequestError } from './api';

import { LivePeer } from './stream-peer.svelte';
import { AacAudioPlayback } from './audio-playback';

class FakeDataChannel {
	static suppressCapabilities = false;
	static audioVariants: string[] = [];
	static audioUsesReliable = false;
	static audioBindingSuffix = '';
	static offlineCamera: string | null = null;
	static rejectedSubscription: string | null = null;
	static rejectUnsubscribe = false;
	holdUnsubscribe = false;
	releaseUnsubscribe: (() => void) | undefined;
	static holdNextSavedAudio = false;
	releaseSavedAudio: (() => void) | undefined;
	holdSavedVideo = false;
	releaseSavedVideo: (() => void) | undefined;
	holdCameraCommand = false;
	static subscriptionQuality: LiveQualityDiagnostics | undefined;
	static selectedVariant: string | null = null;
	static videoMidBySubscription: Record<string, string> = {};

	readyState: RTCDataChannelState = 'connecting';
	binaryType: BinaryType = 'blob';
	onopen: (() => void) | null = null;
	onclose: (() => void) | null = null;
	onerror: (() => void) | null = null;
	onmessage: ((event: MessageEvent) => void) | null = null;
	readonly commands: string[] = [];
	readonly subscriptions: SubscribeMedia[] = [];
	readonly unsubscribed: string[][] = [];
	readonly mediaSubscriptionIds: string[] = [];
	delayTalkbackStart = false;
	replyToTalkbackStart?: () => void;
	onRequest?: (req: Request) => Ok | null;

	constructor(
		readonly label: string,
		readonly options: RTCDataChannelInit
	) {}

	send(data: ArrayBuffer | ArrayBufferView): void {
		if (this.label !== 'control-channel') return;
		const bytes =
			data instanceof ArrayBuffer
				? new Uint8Array(data)
				: new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
		const envelope = fromBinary(ControlEnvelopeSchema, bytes);
		if (envelope.message.case !== 'request') throw new Error('expected control request');
		const request = envelope.message.value;
		const command = request.command;
		this.commands.push(command.case ?? 'unknown');
		if (command.case === 'subscribeMedia') {
			this.subscriptions.push(command.value);
			this.mediaSubscriptionIds.push(command.value.subscriptionId);
		}
		if (command.case === 'unsubscribe') this.unsubscribed.push(command.value.subscriptionIds);

		const result =
			command.case === 'subscribeMedia'
				? {
						case: 'subscriptionResult' as const,
						value: create(SubscriptionResultSchema, {
							subscriptionId: command.value.subscriptionId,
							delivery:
								command.value.kind === MediaKind.AUDIO && FakeDataChannel.audioUsesReliable
									? {
											case: 'mediaData',
											value: {
												streamBindingId:
													command.value.subscriptionId + FakeDataChannel.audioBindingSuffix
											}
										}
									: {
											case: 'rtp',
											value: create(RtpDeliverySchema, {
												mid:
													FakeDataChannel.videoMidBySubscription[command.value.subscriptionId] ??
													command.value.subscriptionId.replace('camera-', '')
											})
										},
							selectedVariantId:
								FakeDataChannel.selectedVariant ?? (command.value.variantId || 'sub'),
							liveAudio: {
								preview: command.value.liveAudioPreviewOffsetMs !== undefined,
								appliedOffsetMs: command.value.liveAudioPreviewOffsetMs ?? 0
							},
							liveQuality:
								FakeDataChannel.subscriptionQuality ??
								(command.value.kind === MediaKind.VIDEO &&
								command.value.liveAudioPreviewOffsetMs !== undefined
									? create(LiveQualityDiagnosticsSchema, {
											activeVariantId: command.value.variantId
										})
									: undefined)
						})
					}
				: undefined;
		const override = this.onRequest?.(request) ?? null;
		const response = create(ControlEnvelopeSchema, {
			message: {
				case: 'response',
				value: create(ResponseSchema, {
					requestId: request.requestId,
					result:
						(command.case === 'subscribeMedia' &&
							command.value.subscriptionId === FakeDataChannel.rejectedSubscription) ||
						(command.case === 'unsubscribe' && FakeDataChannel.rejectUnsubscribe)
							? { case: 'error', value: { message: 'Stream capacity reached' } }
							: {
									case: 'ok',
									value: override ?? create(OkSchema, { result })
								}
				})
			}
		});
		if (this.holdCameraCommand && command.case === 'cameraControlCommand') return;
		const encoded = toBinary(ControlEnvelopeSchema, response);
		const reply = () => this.onmessage?.({ data: encoded.buffer } as MessageEvent);
		const deliver = () => queueMicrotask(reply);
		if (command.case === 'unsubscribe' && this.holdUnsubscribe) {
			this.holdUnsubscribe = false;
			this.releaseUnsubscribe = deliver;
		} else if (
			this.holdSavedVideo &&
			command.case === 'subscribeMedia' &&
			command.value.kind === MediaKind.VIDEO &&
			command.value.liveAudioPreviewOffsetMs === undefined
		) {
			this.holdSavedVideo = false;
			this.releaseSavedVideo = deliver;
		} else if (
			FakeDataChannel.holdNextSavedAudio &&
			command.case === 'subscribeMedia' &&
			command.value.kind === MediaKind.AUDIO &&
			command.value.liveAudioPreviewOffsetMs === undefined
		) {
			FakeDataChannel.holdNextSavedAudio = false;
			this.releaseSavedAudio = deliver;
		} else if (
			this.delayTalkbackStart &&
			command.case === 'talkbackCommand' &&
			command.value.action.case === 'start'
		) {
			this.replyToTalkbackStart = reply;
		} else {
			deliver();
		}
	}

	open(): void {
		this.readyState = 'open';
		this.onopen?.();
		this.publishCapabilities();
	}

	publishCapabilities(): void {
		if (this.label !== 'control-channel' || FakeDataChannel.suppressCapabilities) return;
		const capabilities = create(ControlEnvelopeSchema, {
			message: {
				case: 'notification',
				value: create(NotificationSchema, {
					event: {
						case: 'initialCapabilities',
						value: create(ServerCapabilitiesSchema, {
							revision: 1n,
							cameras: FakeDataChannel.offlineCamera
								? [create(CameraInfoSchema, { sourceId: FakeDataChannel.offlineCamera })]
								: [],
							sourceSessions: ['front-door', 'garage'].map((cameraId) =>
								create(SourceSessionSchema, {
									sourceSessionId: `camera:${cameraId}`,
									sourceId: cameraId,
									displayName: cameraId,
									video: create(MediaStreamCapabilitySchema),
									audio: FakeDataChannel.audioVariants.length
										? create(MediaStreamCapabilitySchema, {
												variants: FakeDataChannel.audioVariants.map((variantId) =>
													create(MediaVariantCapabilitySchema, {
														variantId,
														codec: { name: 'aac' },
														format: {
															format: {
																case: 'audio',
																value: { sampleRateHz: 48000, channelCount: 1 }
															}
														},
														deliveryTransports: [
															FakeDataChannel.audioUsesReliable
																? DeliveryTransport.RELIABLE_DATA
																: DeliveryTransport.RTP
														]
													})
												)
											})
										: undefined
								})
							)
						})
					}
				})
			}
		});
		const encoded = toBinary(ControlEnvelopeSchema, capabilities);
		queueMicrotask(() => this.onmessage?.({ data: encoded.buffer } as MessageEvent));
	}

	close(): void {
		this.readyState = 'closed';
		this.onclose?.();
	}
}

class FakePeerConnection {
	static latest: FakePeerConnection | null = null;
	static failRemoteDescription = false;
	static holdNextControlOpen = false;

	readonly channels: FakeDataChannel[] = [];
	readonly transceivers: RTCRtpTransceiver[] = [];
	localDescription: RTCSessionDescription | null = null;
	connectionState: RTCPeerConnectionState = 'new';
	iceConnectionState: RTCIceConnectionState = 'new';
	iceGatheringState: RTCIceGatheringState = 'complete';
	ontrack: ((event: RTCTrackEvent) => void) | null = null;
	onconnectionstatechange: (() => void) | null = null;
	oniceconnectionstatechange: (() => void) | null = null;

	constructor() {
		FakePeerConnection.latest = this;
	}

	createDataChannel(label: string, options: RTCDataChannelInit): RTCDataChannel {
		const channel = new FakeDataChannel(label, options);
		this.channels.push(channel);
		return channel as unknown as RTCDataChannel;
	}

	addTransceiver(): RTCRtpTransceiver {
		const transceiver = {
			mid: String(this.transceivers.length),
			setCodecPreferences: vi.fn()
		} as unknown as RTCRtpTransceiver;
		this.transceivers.push(transceiver);
		return transceiver;
	}

	async createOffer(): Promise<RTCSessionDescriptionInit> {
		return { type: 'offer', sdp: 'v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel' };
	}

	async setLocalDescription(description: RTCSessionDescriptionInit): Promise<void> {
		this.localDescription = description as RTCSessionDescription;
	}

	async setRemoteDescription(): Promise<void> {
		const holdControl = FakePeerConnection.holdNextControlOpen;
		FakePeerConnection.holdNextControlOpen = false;
		for (const channel of this.channels) {
			if (!holdControl || channel.label !== 'control-channel') channel.open();
		}
		if (FakePeerConnection.failRemoteDescription) {
			throw new Error('remote description rejected');
		}
	}

	addEventListener(): void {}
	removeEventListener(): void {}

	close(): void {
		this.connectionState = 'closed';
	}
}

afterEach(() => {
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
	vi.clearAllMocks();
	FakeDataChannel.suppressCapabilities = false;
	FakeDataChannel.audioVariants = [];
	FakeDataChannel.audioUsesReliable = false;
	FakeDataChannel.audioBindingSuffix = '';
	FakeDataChannel.offlineCamera = null;
	FakeDataChannel.rejectedSubscription = null;
	FakeDataChannel.holdNextSavedAudio = false;
	FakeDataChannel.rejectUnsubscribe = false;
	FakeDataChannel.subscriptionQuality = undefined;
	FakeDataChannel.selectedVariant = null;
	FakeDataChannel.videoMidBySubscription = {};
	FakePeerConnection.failRemoteDescription = false;
	FakePeerConnection.holdNextControlOpen = false;
	FakePeerConnection.latest = null;
});

function notification(event: Notification['event']): MessageEvent {
	const envelope = create(ControlEnvelopeSchema, {
		message: {
			case: 'notification',
			value: create(NotificationSchema, { event })
		}
	});
	return new MessageEvent('message', { data: toBinary(ControlEnvelopeSchema, envelope).buffer });
}

function networkEstimate(bitsPerSecond: bigint): MessageEvent {
	return notification({
		case: 'connectionUpdate',
		value: create(ConnectionUpdateSchema, { availableBitrateBps: bitsPerSecond })
	});
}

function streamState(
	subscriptionId: string,
	activeVariantId: string,
	liveQuality?: LiveQualityDiagnostics
): MessageEvent {
	return notification({
		case: 'subscriptionStreamState',
		value: create(SubscriptionStreamStateSchema, { subscriptionId, activeVariantId, liveQuality })
	});
}

function talkbackRoute(
	ownerSessionId: string,
	groupId: string,
	activeSourceIds: string[],
	failedSourceIds: string[]
) {
	return notification({
		case: 'talkbackState',
		value: create(TalkbackStateSchema, {
			ownerSessionId,
			target: { selection: { case: 'groupId', value: groupId } },
			activeSourceIds,
			failedSourceIds
		})
	});
}

function speakerInventory(role?: AccessRole): MessageEvent {
	return notification({
		case: 'initialCapabilities',
		value: create(ServerCapabilitiesSchema, {
			accessSession: role === undefined ? undefined : { role },
			cameras: [
				{
					sourceId: 'front-door',
					groupIds: ['entrance'],
					deviceCapabilities: {
						twoWayAudio: true,
						quickReplies: [{ assetId: '2', displayName: 'Delivery' }],
						chimes: [{ assetId: 'hall', displayName: 'Hallway' }]
					}
				}
			],
			sourceSessions: [{ sourceId: 'front-door', sourceSessionId: 'camera:front-door', video: {} }]
		})
	});
}

async function cameraWithMicrophone(peer: LivePeer, sessionId: string) {
	api.createSession.mockResolvedValue({
		session_id: sessionId,
		answer: { type: 'answer', sdp: 'v=0' }
	});
	api.deleteSession.mockResolvedValue(undefined);
	await peer.configure([{ cameraId: 'front-door', quality: 'auto' }]);
	const connection = FakePeerConnection.latest!;
	connection.channels[0].onmessage?.(speakerInventory(AccessRole.ADMINISTRATOR));
	const sender = {
		replaceTrack: vi.fn(async (track: MediaStreamTrack | null) => {
			if (!track) throw new Error('Sender already closed.');
		})
	};
	Object.defineProperty(connection.transceivers[0], 'sender', { value: sender });
	return { channel: connection.channels[0], sender };
}

describe('LivePeer', () => {
	it('applies and resets the same viewer preview on both admitted tracks of the selected profile', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main', 'sub'];
		const peer = new LivePeer();
		for (const offset of [undefined, -80, 200, 0, undefined]) {
			await peer.configure([
				{
					cameraId: 'front-door',
					variantId: 'sub',
					quality: 'auto',
					audio: true,
					liveAudioPreviewOffsetMs: offset
				}
			]);
			const channel = FakePeerConnection.latest!.channels[0];
			expect(
				channel.subscriptions
					.slice(-2)
					.map((s) => [s.kind, s.variantId, s.liveAudioPreviewOffsetMs])
			).toEqual([
				[MediaKind.VIDEO, 'sub', offset],
				[MediaKind.AUDIO, 'sub', offset]
			]);
			expect(peer.track('front-door')?.liveAudio?.preview).toBe(offset !== undefined);
		}
		expect(api.createSession).toHaveBeenCalledOnce();
		await peer.close();
	});

	it('rejects a preview when the chosen video variant has no matching audio', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main'];
		const peer = new LivePeer();
		await expect(
			peer.configure([
				{
					cameraId: 'front-door',
					variantId: 'sub',
					quality: 'auto',
					audio: true,
					liveAudioPreviewOffsetMs: 25
				}
			])
		).rejects.toThrow('no matching live audio profile');
		expect(api.deleteSession).toHaveBeenCalledOnce();
	});

	it('rolls back the confirmed pair when switching profiles at the same preview offset', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['sub'];
		const peer = new LivePeer();
		const sub = {
			cameraId: 'front-door',
			quality: 'auto',
			variantId: 'sub',
			audio: true,
			liveAudioPreviewOffsetMs: 45
		} as const;
		await peer.configure([sub]);
		await expect(peer.configure([{ ...sub, variantId: 'main' }])).rejects.toThrow(
			'no matching live audio profile'
		);
		expect(peer.track(sub.cameraId)).toMatchObject({
			requestedVariantId: 'sub',
			audioVariantId: 'sub',
			liveAudioPreviewOffsetMs: 45
		});
		await peer.close();
	});

	it('applies a queued deactivation after an older preview rollback completes', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['sub'];
		const peer = new LivePeer();
		const saved = { cameraId: 'front-door', quality: 'auto' as const, audio: true };
		await peer.configure([saved]);
		const channel = FakePeerConnection.latest!.channels[0];
		channel.holdSavedVideo = true;
		const rejected = expect(
			peer.configure([{ ...saved, variantId: 'main', liveAudioPreviewOffsetMs: -80 }])
		).rejects.toThrow('matching live audio');
		await vi.waitFor(() => expect(channel.releaseSavedVideo).toBeDefined());
		const deactivate = peer.configure([{ ...saved, active: false }]);
		channel.releaseSavedVideo!();
		await rejected;
		await deactivate;
		expect(peer.track('front-door')?.subscribed).toBe(false);
		expect(channel.unsubscribed.flat()).toContain('camera-0');
		await peer.close();
	});

	it.each([false, true])(
		'restores saved timing with fallback or removed audio, video only %s',
		async (videoOnly) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			api.createSession.mockResolvedValue({
				session_id: 'timing',
				answer: { type: 'answer', sdp: 'v=0' }
			});
			api.deleteSession.mockResolvedValue(undefined);
			FakeDataChannel.audioVariants = ['sub'];
			const peer = new LivePeer();
			await peer.configure([
				{
					cameraId: 'front-door',
					quality: 'auto',
					variantId: 'sub',
					audio: true,
					liveAudioPreviewOffsetMs: -80
				}
			]);
			const channel = FakePeerConnection.latest!.channels[0];
			if (videoOnly) {
				FakeDataChannel.audioVariants = [];
				channel.publishCapabilities();
			}
			await peer.configure([
				{ cameraId: 'front-door', quality: 'auto', variantId: 'main', audio: true }
			]);
			expect(peer.track('front-door')).toMatchObject({
				subscribed: true,
				liveAudioPreviewOffsetMs: undefined,
				audioVariantId: videoOnly ? undefined : 'sub',
				timingReconciliationNeeded: false
			});
			if (videoOnly) expect(channel.unsubscribed.flat()).toContain('audio-0');
			expect(channel.unsubscribed.flat()).not.toContain('camera-0');
			await peer.close();
		}
	);

	it('restores saved timing or cancels a pending preview when recovering a disconnected peer', async () => {
		for (const cancel of [false, true]) {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			api.createSession
				.mockResolvedValueOnce({ session_id: 'before', answer: { type: 'answer', sdp: 'v=0' } })
				.mockResolvedValueOnce({ session_id: 'after', answer: { type: 'answer', sdp: 'v=0' } });
			api.deleteSession.mockResolvedValue(undefined);
			FakeDataChannel.audioVariants = ['main', 'sub'];
			const peer = new LivePeer();
			await peer.configure([
				{
					cameraId: 'front-door',
					quality: 'auto',
					variantId: 'main',
					audio: true,
					liveAudioPreviewOffsetMs: -80
				}
			]);
			FakeDataChannel.audioVariants = ['sub'];
			FakePeerConnection.latest!.channels[0].close();
			expect(peer.track('front-door')).toBeNull();
			if (cancel) peer.cancelDisconnectedPreview('front-door');
			await vi.waitFor(() =>
				expect(peer.track('front-door')).toMatchObject({
					subscribed: true,
					audioVariantId: 'sub',
					requestedVariantId: null,
					liveAudioPreviewOffsetMs: undefined,
					restoredSavedTiming: !cancel
				})
			);
			expect(peer.sessionId).toBe('after');
			const recoveredChannel = FakePeerConnection.latest!.channels[0];
			expect(recoveredChannel.unsubscribed.flat()).not.toContain('camera-0');
			const requests = recoveredChannel.subscriptions;
			expect(requests.some((request) => request.liveAudioPreviewOffsetMs === -80)).toBe(!cancel);
			await peer.close();
		}
	});

	it('does not confirm a reliable audio preview the browser cannot decode', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main'];
		FakeDataChannel.audioUsesReliable = true;
		vi.spyOn(AacAudioPlayback.prototype, 'configure').mockRejectedValue(
			new Error('decoder unavailable')
		);
		const peer = new LivePeer();
		await expect(
			peer.configure([
				{
					cameraId: 'front-door',
					variantId: 'main',
					quality: 'auto',
					audio: true,
					liveAudioPreviewOffsetMs: -25
				}
			])
		).rejects.toThrow('cannot decode the audio timing preview');
		expect(api.deleteSession).toHaveBeenCalledOnce();
	});

	it('restores saved audio on the active profile after decoder failure, then follows its video handover', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main', 'sub'];
		FakeDataChannel.audioUsesReliable = true;
		vi.spyOn(AacAudioPlayback.prototype, 'configure')
			.mockResolvedValueOnce(undefined)
			.mockRejectedValueOnce(new Error('decoder unavailable'))
			.mockResolvedValue(undefined);
		const peer = new LivePeer();
		const saved = {
			cameraId: 'front-door',
			variantId: 'sub' as const,
			quality: 'auto' as const,
			audio: true
		};
		await peer.configure([saved]);
		const channel = FakePeerConnection.latest!.channels[0];
		await expect(
			peer.configure([{ ...saved, variantId: 'main', liveAudioPreviewOffsetMs: -80 }])
		).rejects.toThrow('cannot decode the audio timing preview');
		const audio = () => channel.subscriptions.filter((s) => s.kind === MediaKind.AUDIO);
		expect(audio().map((s) => [s.variantId, s.liveAudioPreviewOffsetMs])).toEqual([
			['sub', undefined],
			['main', -80],
			['main', undefined]
		]);
		expect(peer.track('front-door')).toMatchObject({
			activeStream: 'main',
			pendingStream: 'sub',
			audioVariantId: 'main'
		});
		channel.onmessage?.(streamState('camera-0', 'sub'));
		await vi.waitFor(() =>
			expect(audio().map((s) => s.variantId)).toEqual(['sub', 'main', 'main', 'sub'])
		);
		expect(channel.unsubscribed.flat()).toEqual(['audio-0', 'audio-0']);
		expect(peer.track('front-door')).toMatchObject({ subscribed: true, audioVariantId: 'sub' });
		await peer.close();
	});

	it.each(['connected', 'recovered'] as const)(
		'follows a handover received before the saved audio response on a %s peer',
		async (mode) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			const answer = { type: 'answer', sdp: 'v=0' };
			api.createSession
				.mockResolvedValueOnce({ session_id: 'before', answer })
				.mockResolvedValue({ session_id: 'after', answer });
			api.deleteSession.mockResolvedValue(undefined);
			FakeDataChannel.audioVariants = ['main', 'sub'];
			FakeDataChannel.audioUsesReliable = true;
			vi.spyOn(AacAudioPlayback.prototype, 'configure')
				.mockResolvedValueOnce(undefined)
				.mockRejectedValueOnce(new Error('preview decoder unavailable'))
				.mockResolvedValue(undefined);
			const peer = new LivePeer();
			const saved = {
				cameraId: 'front-door',
				variantId: 'sub',
				quality: 'auto',
				audio: true
			} as const;
			const preview = { ...saved, variantId: 'main', liveAudioPreviewOffsetMs: -80 } as const;
			await peer.configure([mode === 'connected' ? saved : preview]);
			FakeDataChannel.holdNextSavedAudio = true;
			let rejectedPreview;
			if (mode === 'connected') {
				rejectedPreview = expect(peer.configure([preview])).rejects.toThrow(
					'cannot decode the audio timing preview'
				);
			} else {
				FakePeerConnection.latest!.channels[0].close();
			}
			await vi.waitFor(() =>
				expect(FakePeerConnection.latest!.channels[0].releaseSavedAudio).toBeDefined()
			);
			const channel = FakePeerConnection.latest!.channels[0];
			expect(peer.track(saved.cameraId)).toMatchObject({
				activeStream: 'main',
				pendingStream: 'sub'
			});
			const audio = () =>
				channel.subscriptions.filter((request) => request.kind === MediaKind.AUDIO);
			expect(audio().at(-1)?.variantId).toBe('main');
			expect(audio().at(-1)?.liveAudioPreviewOffsetMs).toBeUndefined();
			channel.onmessage?.(streamState('camera-0', 'sub'));
			channel.releaseSavedAudio!();
			await rejectedPreview;
			await vi.waitFor(() =>
				expect(peer.track(saved.cameraId)).toMatchObject({
					activeStream: 'sub',
					audioVariantId: 'sub',
					liveAudioPreviewOffsetMs: undefined,
					subscribed: true
				})
			);
			expect(audio().at(-1)?.variantId).toBe('sub');
			expect(audio().at(-1)?.liveAudioPreviewOffsetMs).toBeUndefined();
			expect(channel.unsubscribed.flat()).not.toContain('camera-0');
			await peer.close();
		}
	);

	it('reopens only audio when a refreshed capability changes the transport of the same profile', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'transport',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const decoder = vi.spyOn(AacAudioPlayback.prototype, 'configure').mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main'];
		FakeDataChannel.audioUsesReliable = true;
		const saved = {
			cameraId: 'front-door',
			quality: 'auto',
			variantId: 'main',
			audio: true
		} as const;
		const peer = new LivePeer();
		await peer.configure([saved]);
		const channel = FakePeerConnection.latest!.channels[0];
		expect(decoder).toHaveBeenCalledTimes(1);
		FakeDataChannel.audioUsesReliable = false;
		channel.publishCapabilities();
		await peer.configure([{ ...saved, liveAudioPreviewOffsetMs: -50 }]);
		expect(channel.unsubscribed).toEqual([['audio-0']]);
		expect(peer.track(saved.cameraId)?.audioTiming?.appliedOffsetMs).toBe(-50);
		await peer.configure([{ ...saved, liveAudioPreviewOffsetMs: 25 }]);
		expect(channel.unsubscribed).toHaveLength(1);
		FakeDataChannel.audioUsesReliable = true;
		channel.publishCapabilities();
		await peer.configure([saved]);
		expect(channel.unsubscribed).toEqual([['audio-0'], ['audio-0']]);
		expect(decoder).toHaveBeenCalledTimes(2);
		expect(peer.track(saved.cameraId)?.audioTiming?.preview).toBe(false);
		expect(
			channel.subscriptions.filter((s) => s.kind === MediaKind.AUDIO).at(-1)
				?.requestedDeliveryTransport
		).toBe(DeliveryTransport.RELIABLE_DATA);
		await peer.close();
	});

	it('keeps an unlocked audio context through reliable preview and saved binding replacements', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const constructed = vi.fn();
		const closed = vi.fn();
		const resumed = vi.fn();
		vi.stubGlobal(
			'AudioContext',
			class {
				state = 'suspended';
				constructor() {
					constructed();
				}
				async resume() {
					this.state = 'running';
					resumed();
				}
				async close() {
					this.state = 'closed';
					closed();
				}
			}
		);
		api.createSession.mockResolvedValue({
			session_id: 'aac',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main'];
		FakeDataChannel.audioUsesReliable = true;
		const configured = vi
			.spyOn(AacAudioPlayback.prototype, 'configure')
			.mockResolvedValue(undefined);
		const peer = new LivePeer();
		const saved = {
			cameraId: 'front-door',
			quality: 'auto' as const,
			variantId: 'main' as const,
			audio: true
		};
		await peer.configure([saved]);
		await peer.resumeAudioPlayback();
		FakeDataChannel.audioBindingSuffix = '-preview';
		await peer.configure([{ ...saved, liveAudioPreviewOffsetMs: -25 }]);
		FakeDataChannel.audioBindingSuffix = '-reset';
		await peer.configure([saved]);
		await peer.resumeAudioPlayback();
		expect(configured).toHaveBeenCalledTimes(3);
		expect(constructed).toHaveBeenCalledTimes(1);
		expect(resumed).toHaveBeenCalledTimes(1);
		expect(closed).not.toHaveBeenCalled();
		await peer.close();
		expect(closed).toHaveBeenCalledTimes(1);
	});

	it('restores acknowledged saved timing and keeps video usable if this browser loses AAC support', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main'];
		FakeDataChannel.audioUsesReliable = true;
		const decoder = vi.spyOn(AacAudioPlayback.prototype, 'configure').mockResolvedValue(undefined);
		const peer = new LivePeer();
		const saved = {
			cameraId: 'front-door',
			quality: 'auto' as const,
			variantId: 'main' as const,
			audio: true
		};
		await peer.configure([{ ...saved, liveAudioPreviewOffsetMs: 20 }]);
		decoder.mockRejectedValue(new Error('decoder unavailable'));
		// The server retires its reliable binding when returning to saved policy.
		FakeDataChannel.audioBindingSuffix = '-saved';
		await peer.configure([saved]);
		expect(peer.track('front-door')).toMatchObject({
			subscribed: true,
			audioTiming: { preview: false }
		});
		expect(peer.track('front-door')?.liveAudioPreviewOffsetMs).toBeUndefined();
		expect(decoder).toHaveBeenCalledTimes(2);
		await peer.configure([saved]);
		await peer.close();
	});

	it('keeps the video MID while awaiting the actual calibration keyframe handover', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main', 'sub'];
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		const channel = FakePeerConnection.latest!.channels[0];
		FakeDataChannel.subscriptionQuality = create(LiveQualityDiagnosticsSchema, {
			activeVariantId: 'sub',
			pendingVariantId: 'main',
			selectionReason: LiveQualitySelectionReason.WAITING_KEYFRAME
		});
		const preview = peer.configure([
			{
				cameraId: 'front-door',
				quality: 'auto',
				variantId: 'main',
				audio: true,
				liveAudioPreviewOffsetMs: 45
			}
		]);
		await vi.waitFor(() => expect(channel.subscriptions.at(-1)?.liveAudioPreviewOffsetMs).toBe(45));
		expect(channel.subscriptions.at(-1)?.kind).toBe(MediaKind.VIDEO);
		expect(peer.track('front-door')?.liveAudioPreviewOffsetMs).toBeUndefined();
		channel.onmessage?.(
			streamState(
				'camera-0',
				'main',
				create(LiveQualityDiagnosticsSchema, { activeVariantId: 'main' })
			)
		);
		await preview;
		expect(peer.track('front-door')).toMatchObject({
			confirmedVideoVariant: 'main',
			audioVariantId: 'main',
			liveAudioPreviewOffsetMs: 45
		});
		expect(channel.unsubscribed.flat()).not.toContain('camera-0');
		await peer.close();
	});

	it.each(['deactivate', 'close', 'switch camera'] as const)(
		'releases an unconfirmed keyframe preview immediately on %s',
		async (action) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			api.createSession.mockResolvedValue({
				session_id: 'timing',
				answer: { type: 'answer', sdp: 'v=0' }
			});
			api.deleteSession.mockResolvedValue(undefined);
			FakeDataChannel.audioVariants = ['main', 'sub'];
			const peer = new LivePeer();
			const front = { cameraId: 'front-door', quality: 'auto', audio: true } as const;
			const garage = { cameraId: 'garage', quality: 'auto' } as const;
			await peer.configure([front, garage]);
			const channel = FakePeerConnection.latest!.channels[0];
			FakeDataChannel.subscriptionQuality = create(LiveQualityDiagnosticsSchema, {
				activeVariantId: 'sub',
				pendingVariantId: 'main',
				selectionReason: LiveQualitySelectionReason.WAITING_KEYFRAME
			});
			const preview = { ...front, variantId: 'main', liveAudioPreviewOffsetMs: 45 } as const;
			const first = peer.configure([preview, garage]).catch((error: Error) => error.message);
			await vi.waitFor(() => expect(peer.track(front.cameraId)?.pendingStream).toBe('main'));
			const same = peer.configure([preview, garage], 'reconcile');
			await Promise.resolve();
			expect(
				channel.subscriptions.filter((item) => item.liveAudioPreviewOffsetMs === 45)
			).toHaveLength(1);
			const next =
				action === 'close'
					? peer.close()
					: peer.configure(
							action === 'deactivate' ? [{ ...front, active: false }, garage] : [garage]
						);
			const result = await first;
			expect(result).toMatch(/superseded/i);
			await Promise.all([same, next]);
			expect(peer.track(front.cameraId)?.subscribed ?? false).toBe(false);
			if (action !== 'close') expect(peer.track(garage.cameraId)?.subscribed).toBe(true);
			if (action === 'deactivate') expect(api.createSession).toHaveBeenCalledOnce();
			expect(
				channel.subscriptions.some(
					(item) => item.kind === MediaKind.AUDIO && item.liveAudioPreviewOffsetMs === 45
				)
			).toBe(false);
			await peer.close();
		},
		2500
	);

	it('keeps the admitted video and restores the saved plan after an unavailable preview', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main', 'sub'];
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		FakeDataChannel.subscriptionQuality = create(LiveQualityDiagnosticsSchema, {
			activeVariantId: 'sub',
			selectionReason: LiveQualitySelectionReason.VARIANT_UNAVAILABLE
		});
		await expect(
			peer.configure([
				{
					cameraId: 'front-door',
					quality: 'auto',
					variantId: 'main',
					audio: true,
					liveAudioPreviewOffsetMs: -80
				}
			])
		).rejects.toThrow('video profile is unavailable');
		expect(peer.track('front-door')).toMatchObject({
			subscribed: true,
			requestedVariantId: null,
			audioVariantId: 'sub'
		});
		expect(FakePeerConnection.latest!.channels[0].unsubscribed.flat()).not.toContain('camera-0');
		await peer.close();
	});

	it('reconciles an initially rejected audio track when the active profile becomes available', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['sub'];
		FakeDataChannel.rejectedSubscription = 'audio-0';
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		const channel = FakePeerConnection.latest!.channels[0];
		await vi.waitFor(() =>
			expect(
				channel.subscriptions.filter((s) => s.kind === MediaKind.AUDIO).length
			).toBeGreaterThan(1)
		);
		FakeDataChannel.rejectedSubscription = null;
		await vi.waitFor(() => expect(peer.track('front-door')?.audioVariantId).toBe('sub'), {
			timeout: 2000
		});
		expect(channel.subscriptions.filter((s) => s.kind === MediaKind.VIDEO)).toHaveLength(1);
		await peer.close();
	});

	it('reconciles a reversed profile switch while the first audio unsubscribe is pending', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main', 'sub'];
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		const channel = FakePeerConnection.latest!.channels[0];
		channel.holdUnsubscribe = true;
		channel.onmessage?.(streamState('camera-0', 'main'));
		await vi.waitFor(() => expect(channel.releaseUnsubscribe).toBeDefined());
		channel.onmessage?.(streamState('camera-0', 'sub'));
		channel.releaseUnsubscribe!();
		await vi.waitFor(() =>
			expect(
				channel.subscriptions.filter((s) => s.kind === MediaKind.AUDIO).map((s) => s.variantId)
			).toEqual(['sub', 'main', 'sub'])
		);
		expect(peer.track('front-door')?.audioVariantId).toBe('sub');
		await peer.close();
	});

	it.each(['camera-0', 'audio-0'])(
		'keeps preview active when reset admission fails on %s',
		async (id) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			api.createSession.mockResolvedValue({
				session_id: 'timing',
				answer: { type: 'answer', sdp: 'v=0' }
			});
			api.deleteSession.mockResolvedValue(undefined);
			FakeDataChannel.audioVariants = ['sub'];
			const plan = {
				cameraId: 'front-door',
				quality: 'auto',
				variantId: 'sub',
				audio: true
			} as const;
			const peer = new LivePeer();
			await peer.configure([{ ...plan, liveAudioPreviewOffsetMs: -90 }]);
			FakeDataChannel.rejectedSubscription = id;
			await expect(peer.configure([plan])).rejects.toThrow('timing preview was not admitted');
			expect(peer.track('front-door')?.liveAudioPreviewOffsetMs).toBe(-90);
			FakeDataChannel.rejectedSubscription = null;
			await peer.configure([plan]);
			expect(peer.track('front-door')?.liveAudioPreviewOffsetMs).toBeUndefined();
			await peer.close();
		}
	);

	it.each([
		LiveQualitySelectionReason.WAITING_KEYFRAME,
		LiveQualitySelectionReason.VARIANT_UNAVAILABLE
	])(
		'follows the active video when a pinned Main profile is pending or unavailable (%s)',
		async (reason) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			api.createSession.mockResolvedValue({
				session_id: 'pinned',
				answer: { type: 'answer', sdp: 'v=0' }
			});
			api.deleteSession.mockResolvedValue(undefined);
			FakeDataChannel.audioVariants = ['main', 'sub'];
			const retained = create(LiveQualityDiagnosticsSchema, {
				activeVariantId: 'sub',
				pendingVariantId: reason === LiveQualitySelectionReason.WAITING_KEYFRAME ? 'main' : '',
				selectionReason: reason
			});
			FakeDataChannel.subscriptionQuality = retained;
			const peer = new LivePeer();
			try {
				await peer.configure([
					{ cameraId: 'front-door', quality: 'high', variantId: 'main', audio: true }
				]);
				const channel = FakePeerConnection.latest!.channels[0];
				const audio = () =>
					channel.subscriptions.filter((s) => s.kind === MediaKind.AUDIO).map((s) => s.variantId);
				expect(audio()).toEqual(['sub']);
				channel.onmessage?.(
					streamState(
						'camera-0',
						'main',
						create(LiveQualityDiagnosticsSchema, { activeVariantId: 'main' })
					)
				);
				await vi.waitFor(() => expect(audio()).toEqual(['sub', 'main']));
				channel.onmessage?.(streamState('camera-0', 'sub', retained));
				await vi.waitFor(() => expect(audio()).toEqual(['sub', 'main', 'sub']));
				expect(peer.track('front-door')).toMatchObject({
					requestedVariantId: 'main',
					activeStream: 'sub',
					audioVariantId: 'sub'
				});
			} finally {
				await peer.close();
			}
		}
	);

	it('keeps the admitted camera audio when video quality changes and reacquires it after release', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'audio-owner',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		const cameraId = 'front-door';
		await peer.configure([{ cameraId, quality: 'auto', audio: true }]);
		const channel = FakePeerConnection.latest!.channels[0];
		const advertise = (sourceSessionId: string) =>
			channel.onmessage?.(
				notification({
					case: 'initialCapabilities',
					value: create(ServerCapabilitiesSchema, {
						sourceSessions: [
							{
								sourceSessionId,
								sourceId: cameraId,
								video: {},
								audio: { variants: [{ variantId: 'main' }] }
							}
						]
					})
				})
			);
		advertise('camera:front-door');
		peer.markPlaying(cameraId);
		FakeDataChannel.rejectedSubscription = 'audio-0';
		await peer.configure([{ cameraId, quality: 'high', audio: true }]);
		expect(peer.track(cameraId)?.status).toBe('live');
		FakeDataChannel.rejectedSubscription = null;
		await peer.configure([{ cameraId, quality: 'low', audio: true }]);
		FakeDataChannel.rejectedSubscription = 'audio-0';
		await peer.configure([{ cameraId, quality: 'high', audio: true }]);
		await peer.configure([{ cameraId, quality: 'low', audio: true }]);
		expect(peer.track(cameraId)?.status).toBe('live');
		expect(channel.mediaSubscriptionIds.filter((id) => id === 'audio-0')).toHaveLength(2);
		await peer.configure([{ cameraId, quality: 'low', active: false, audio: true }]);
		FakeDataChannel.rejectedSubscription = null;
		await peer.configure([{ cameraId, quality: 'low', audio: true }]);
		expect(channel.mediaSubscriptionIds.filter((id) => id === 'audio-0')).toHaveLength(3);
		advertise('replacement:front-door');
		await peer.configure([{ cameraId, quality: 'high', audio: true }]);
		expect(channel.mediaSubscriptionIds.filter((id) => id === 'audio-0')).toHaveLength(4);
		await peer.close();
	});

	it.each([AccessRole.USER, AccessRole.UNSPECIFIED, undefined])(
		'keeps permitted doorbell actions but never prompts for an unprivileged live role %s',
		async (role) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			const peer = new LivePeer();
			const { channel, sender } = await cameraWithMicrophone(peer, 'viewer');
			channel.onmessage?.(speakerInventory(role));
			const prompt = vi
				.spyOn(navigator.mediaDevices, 'getUserMedia')
				.mockRejectedValue(new Error('microphone requested for an unauthorized viewer'));
			try {
				for (const target of [
					{ sourceId: 'front-door' },
					{ groupId: 'entrance' },
					{ all: true }
				] as const)
					await expect(peer.startTalkback(target)).rejects.toThrow(/administrator/i);
				expect(prompt).not.toHaveBeenCalled();
				expect(sender.replaceTrack).not.toHaveBeenCalled();
				expect(channel.commands).not.toContain('talkbackCommand');
				if (role === AccessRole.USER) {
					await peer.playQuickReply('front-door', '2');
					await peer.playChime('front-door', 'hall');
					expect(channel.commands.slice(-2)).toEqual([
						'cameraControlCommand',
						'cameraControlCommand'
					]);
				}
			} finally {
				await peer.close();
			}
		}
	);

	it('follows the active video profile after an adaptive handover', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main', 'sub'];
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		expect(peer.track('front-door')?.audioVariantId).toBe('sub');
		const channel = FakePeerConnection.latest!.channels[0];
		channel.onmessage?.(streamState('camera-0', 'main'));
		await vi.waitFor(() => expect(peer.track('front-door')?.audioVariantId).toBe('main'));
		expect(channel.commands.slice(-2)).toEqual(['unsubscribe', 'subscribeMedia']);
		await peer.close();
	});

	it('stops a late browser microphone after the live role was withdrawn and restored', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const peer = new LivePeer();
		const { channel, sender } = await cameraWithMicrophone(peer, 'owner');
		const context = new AudioContext();
		const stream = context.createMediaStreamDestination().stream;
		const device = Promise.withResolvers<MediaStream>();
		const prompt = vi.spyOn(navigator.mediaDevices, 'getUserMedia').mockReturnValue(device.promise);
		try {
			const result = peer.startTalkback({ sourceId: 'front-door' }).then(
				() => null,
				(error: unknown) => error
			);
			await vi.waitFor(() => expect(prompt).toHaveBeenCalledOnce());
			channel.onmessage?.(speakerInventory(AccessRole.USER));
			channel.onmessage?.(speakerInventory(AccessRole.ADMINISTRATOR));
			device.resolve(stream);
			expect(await result).toBeInstanceOf(Error);
			expect(stream.getAudioTracks()[0].readyState).toBe('ended');
			expect(sender.replaceTrack).not.toHaveBeenCalled();
			expect(channel.commands).not.toContain('talkbackCommand');
		} finally {
			stream.getTracks().forEach((track) => track.stop());
			await peer.close();
			await context.close();
		}
	});

	it.each([false, true])(
		'releases a withdrawn microphone with pending start=%s and a rejecting sender',
		async (pendingStart) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			const peer = new LivePeer();
			const { channel, sender } = await cameraWithMicrophone(peer, 'owner');
			const context = new AudioContext();
			const stream = context.createMediaStreamDestination().stream;
			const track = stream.getAudioTracks()[0];
			vi.spyOn(navigator.mediaDevices, 'getUserMedia').mockResolvedValue(stream);
			channel.delayTalkbackStart = pendingStart;
			try {
				const start = peer.startTalkback({ groupId: 'entrance' });
				if (pendingStart)
					await vi.waitFor(() => expect(channel.replyToTalkbackStart).toBeDefined());
				else await start;
				channel.onmessage?.(talkbackRoute('other', 'entrance', [], ['front-door']));
				channel.onmessage?.(talkbackRoute('owner', 'unrelated', [], ['elsewhere']));
				channel.onmessage?.(talkbackRoute('owner', 'entrance', ['front-door'], ['side-door']));
				channel.onmessage?.(talkbackRoute('owner', 'entrance', [], []));
				expect(track.readyState).toBe('live');
				expect(peer.talkbackActive).toBe(!pendingStart);
				channel.onmessage?.(talkbackRoute('owner', 'entrance', [], ['front-door']));
				expect(track.readyState).toBe('ended');
				expect(peer.talkbackActive).toBe(false);
				expect(sender.replaceTrack).toHaveBeenLastCalledWith(null);
				if (pendingStart) {
					const rejected = expect(start).rejects.toThrow(/route ended/i);
					channel.replyToTalkbackStart!();
					await rejected;
					expect(peer.talkbackActive).toBe(false);
				}
			} finally {
				await peer.close();
				await context.close();
			}
		}
	);

	it('keeps a source microphone until its own speaker is withdrawn', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const peer = new LivePeer();
		const { channel } = await cameraWithMicrophone(peer, 'owner');
		const context = new AudioContext();
		const stream = context.createMediaStreamDestination().stream;
		vi.spyOn(navigator.mediaDevices, 'getUserMedia').mockResolvedValue(stream);
		try {
			await peer.startTalkback({ sourceId: 'front-door' });
			const withdraw = (id: string) =>
				channel.onmessage?.(
					notification({
						case: 'talkbackState',
						value: create(TalkbackStateSchema, {
							ownerSessionId: 'owner',
							target: { selection: { case: 'sourceId', value: 'front-door' } },
							failedSourceIds: [id]
						})
					})
				);
			withdraw('other-camera');
			expect(stream.getAudioTracks()[0].readyState).toBe('live');
			withdraw('front-door');
			expect(stream.getAudioTracks()[0].readyState).toBe('ended');
			expect(peer.talkbackActive).toBe(false);
		} finally {
			await peer.close();
			await context.close();
		}
	});

	it('ignores a previous connection’s withdrawal for a new microphone on the same target', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const peer = new LivePeer();
		const context = new AudioContext();
		const first = context.createMediaStreamDestination().stream;
		const next = context.createMediaStreamDestination().stream;
		vi.spyOn(navigator.mediaDevices, 'getUserMedia')
			.mockResolvedValueOnce(first)
			.mockResolvedValueOnce(next);
		try {
			const previous = await cameraWithMicrophone(peer, 'first');
			await peer.startTalkback({ groupId: 'entrance' });
			const stale = previous.channel.onmessage!;
			peer.closeOnPageHide();
			expect(first.getAudioTracks()[0].readyState).toBe('ended');
			const current = await cameraWithMicrophone(peer, 'second');
			await peer.startTalkback({ groupId: 'entrance' });
			const event = talkbackRoute('second', 'entrance', [], ['front-door']);
			stale(event);
			expect(next.getAudioTracks()[0].readyState).toBe('live');
			expect(peer.talkbackActive).toBe(true);
			current.channel.onmessage?.(event);
			expect(next.getAudioTracks()[0].readyState).toBe('ended');
			expect(peer.talkbackActive).toBe(false);
		} finally {
			await peer.close();
			await context.close();
		}
	});

	it('updates one known speaker inventory without disturbing unrelated live bindings', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'doorbell',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([
			{ cameraId: 'front-door', quality: 'auto' },
			{ cameraId: 'garage', quality: 'auto' }
		]);
		const channel = FakePeerConnection.latest!.channels[0];
		const receive = channel.onmessage!;
		receive(
			notification({
				case: 'initialCapabilities',
				value: create(ServerCapabilitiesSchema, {
					cameras: ['front-door', 'garage'].map((sourceId) => ({
						sourceId,
						groupIds: ['house'],
						deviceCapabilities: { twoWayAudio: true }
					})),
					sourceSessions: ['front-door', 'garage'].map((sourceId) => ({
						sourceId,
						sourceSessionId: 'camera:' + sourceId,
						video: {}
					}))
				})
			})
		);
		const originalTrack = peer.track('garage');
		const originalAssets = peer.cameraAudioAssets.garage;
		const commands = [...channel.commands];
		const update = (sourceId: string, cameraId: string, reply?: string) =>
			receive(
				notification({
					case: 'cameraUpdated',
					value: create(CameraUpdatedSchema, {
						sourceId,
						camera: {
							sourceId: cameraId,
							deviceCapabilities: reply
								? { quickReplies: [{ assetId: reply, displayName: reply }] }
								: undefined
						}
					})
				})
			);
		update('front-door', 'garage', 'wrong');
		update('unknown', 'unknown', 'unknown');
		expect(Object.keys(peer.cameraAudioAssets).sort()).toEqual(['front-door', 'garage']);
		expect(peer.cameraAudioAssets.garage).toBe(originalAssets);
		update('front-door', 'front-door', 'Delivery');
		expect(peer.cameraAudioAssets['front-door']).toEqual({
			twoWayAudio: false,
			quickReplies: [{ id: 'Delivery', label: 'Delivery' }],
			chimes: []
		});
		expect(peer.talkbackGroups).toEqual([{ id: 'house', label: 'house' }]);
		expect(peer.track('garage')).toBe(originalTrack);
		expect(peer.cameraAudioAssets.garage).toBe(originalAssets);
		expect(channel.commands).toEqual(commands);
		update('front-door', 'front-door');
		expect(peer.cameraAudioAssets['front-door']).toBeUndefined();
		update('garage', 'garage');
		expect(peer.talkbackGroups).toEqual([]);
		await peer.close();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		FakePeerConnection.latest!.channels[0].onmessage?.(
			notification({
				case: 'initialCapabilities',
				value: create(ServerCapabilitiesSchema, { cameras: [{ sourceId: 'front-door' }] })
			})
		);
		update('front-door', 'front-door', 'old');
		expect(peer.cameraAudioAssets['front-door']).toBeUndefined();
		await peer.close();
	});

	it('updates accessory-only capabilities without enabling camera or group microphones', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'doorbell',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		const channel = FakePeerConnection.latest!.channels[0];
		const update = (capabilities: Parameters<typeof create<typeof ServerCapabilitiesSchema>>[1]) =>
			channel.onmessage?.(
				notification({
					case: 'initialCapabilities',
					value: create(ServerCapabilitiesSchema, capabilities)
				})
			);
		update({
			cameras: [
				{
					sourceId: 'front-door',
					groupIds: ['entrance'],
					deviceCapabilities: {
						quickReplies: [{ assetId: '2', displayName: 'Delivery' }],
						chimes: [{ assetId: 'hall', displayName: 'Hallway' }]
					}
				}
			]
		});
		expect(peer.cameraAudioAssets['front-door']).toEqual({
			twoWayAudio: false,
			quickReplies: [{ id: '2', label: 'Delivery' }],
			chimes: [{ id: 'hall', label: 'Hallway' }]
		});
		expect(peer.talkbackGroups).toEqual([]);
		update({ cameras: [{ sourceId: 'front-door' }] });
		expect(peer.cameraAudioAssets['front-door']).toBeUndefined();
		await peer.close();
	});

	it('uses actual active and pending diagnostics instead of treating the selected target as active', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'quality',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const quality = create(LiveQualityDiagnosticsSchema, {
			sessionBandwidthBps: 8_000_000n,
			allocatedBitrateBps: 0n,
			activeVariantId: 'main',
			pendingVariantId: 'sub',
			selectionReason: LiveQualitySelectionReason.WAITING_KEYFRAME
		});
		FakeDataChannel.subscriptionQuality = quality;
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		expect(peer.track('front-door')).toMatchObject({
			activeStream: 'main',
			pendingStream: 'sub',
			requestedQuality: 'auto',
			liveQuality: quality
		});
		expect(peer.estimatedBitrateBps).toBe(8_000_000);
		await peer.close();
	});

	it('scopes rich updates to admitted video subscriptions and retires diagnostics on unsubscribe', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'quality',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		const channel = FakePeerConnection.latest!.channels[0];
		const quality = create(LiveQualityDiagnosticsSchema, {
			sessionBandwidthBps: 4_000_000n,
			allocatedBitrateBps: 900_000n,
			activeVariantId: 'sub',
			pendingVariantId: 'main',
			selectionReason: LiveQualitySelectionReason.UPGRADE_HOLD
		});
		const original = peer.track('front-door');
		channel.onmessage?.(streamState('audio-0', 'main', quality));
		expect(peer.track('front-door')).toBe(original);
		channel.onmessage?.(streamState('camera-0', 'main', quality));
		expect(peer.track('front-door')).toMatchObject({
			activeStream: 'sub',
			pendingStream: 'main',
			liveQuality: quality
		});
		channel.onmessage?.(
			streamState(
				'camera-0',
				'main',
				create(LiveQualityDiagnosticsSchema, {
					...quality,
					activeVariantId: 'main',
					pendingVariantId: '',
					selectionReason: LiveQualitySelectionReason.STABLE
				})
			)
		);
		expect(peer.track('front-door')).toMatchObject({ activeStream: 'main', pendingStream: null });
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', active: false }]);
		expect(peer.track('front-door')?.liveQuality).toBeUndefined();
		const retired = peer.track('front-door');
		channel.onmessage?.(streamState('camera-0', 'sub', quality));
		expect(peer.track('front-door')).toBe(retired);
		await peer.close();
	});

	it('preserves a known stream on unfamiliar variants and clears stale evidence for legacy and removed sources', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'quality',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'high', variantId: 'main' }]);
		const channel = FakePeerConnection.latest!.channels[0];
		channel.onmessage?.(streamState('camera-0', 'main'));
		const future = create(LiveQualityDiagnosticsSchema, {
			activeVariantId: 'future-variant',
			pendingVariantId: '',
			selectionReason: 999 as LiveQualitySelectionReason
		});
		channel.onmessage?.(streamState('camera-0', 'future-variant', future));
		expect(peer.track('front-door')).toMatchObject({
			activeStream: 'main',
			pendingStream: null,
			liveQuality: future
		});
		channel.onmessage?.(streamState('camera-0', 'main'));
		expect(peer.track('front-door')?.liveQuality).toBeUndefined();
		channel.onmessage?.(
			streamState(
				'camera-0',
				'main',
				create(LiveQualityDiagnosticsSchema, { activeVariantId: 'main' })
			)
		);
		await peer.configure([{ cameraId: 'front-door', quality: 'high', active: false }]);
		expect(peer.track('front-door')?.liveQuality).toBeUndefined();
		await peer.close();
	});

	it('rejects an unfamiliar initially selected variant instead of guessing Sub', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'quality',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.selectedVariant = 'future-variant';
		const peer = new LivePeer();
		await expect(peer.configure([{ cameraId: 'front-door', quality: 'auto' }])).rejects.toThrow(
			'unsupported live variant'
		);
		expect(peer.tracks).toEqual({});
		expect(api.deleteSession).toHaveBeenCalledWith('quality', null, undefined);
	});

	it('keeps network estimates session-wide and preserves zero without unsafe conversion', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'network',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([
			{ cameraId: 'front-door', quality: 'auto' },
			{ cameraId: 'garage', quality: 'high', variantId: 'main' }
		]);
		const channel = FakePeerConnection.latest!.channels[0];
		const manualTrack = peer.track('garage');
		expect(peer.estimatedBitrateBps).toBeNull();
		for (const [reported, expected] of [
			[8_000_000n, 8_000_000],
			[0n, 0],
			[BigInt(Number.MAX_SAFE_INTEGER), Number.MAX_SAFE_INTEGER],
			[BigInt(Number.MAX_SAFE_INTEGER) + 1n, null],
			[18_446_744_073_709_551_615n, null]
		] as const) {
			channel.onmessage?.(networkEstimate(reported));
			expect(peer.estimatedBitrateBps).toBe(expected);
		}
		expect(peer.track('front-door')?.estimatedBitrateBps).toBeNull();
		expect(peer.track('garage')).toMatchObject({
			requestedQuality: 'high',
			requestedVariantId: 'main',
			pendingStream: 'main'
		});
		expect(peer.track('garage')).toBe(manualTrack);
		expect(channel.commands).toEqual(['subscribeMedia', 'subscribeMedia']);
		await peer.close();
		expect(peer.estimatedBitrateBps).toBeNull();
	});

	it('resets network estimates on replacement and ignores messages from abandoned peers', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'network',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		const abandoned = FakePeerConnection.latest!.channels[0].onmessage!;
		abandoned(networkEstimate(8_000_000n));
		expect(peer.estimatedBitrateBps).toBe(8_000_000);
		await peer.configure([{ cameraId: 'garage', quality: 'high' }]);
		expect(peer.estimatedBitrateBps).toBeNull();
		abandoned(networkEstimate(9_000_000n));
		expect(peer.estimatedBitrateBps).toBeNull();
		const current = FakePeerConnection.latest!.channels[0].onmessage!;
		current(networkEstimate(3_000_000n));
		expect(peer.estimatedBitrateBps).toBe(3_000_000);
		peer.closeOnPageHide();
		expect(peer.estimatedBitrateBps).toBeNull();
		current(networkEstimate(4_000_000n));
		expect(peer.estimatedBitrateBps).toBeNull();
	});

	it('renegotiates current camera capabilities after losing a shared peer without replaying a command', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession
			.mockResolvedValueOnce({ session_id: 'first', answer: { type: 'answer', sdp: 'v=0' } })
			.mockResolvedValueOnce({ session_id: 'replacement', answer: { type: 'answer', sdp: 'v=0' } });
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main', 'sub'];
		const peer = new LivePeer();
		const plans = [
			{
				cameraId: 'front-door',
				quality: 'auto',
				variantId: 'sub',
				audio: true,
				liveAudioPreviewOffsetMs: -80
			},
			{ cameraId: 'garage', quality: 'low' }
		] as const;
		await peer.configure([...plans]);
		const old = FakePeerConnection.latest!;
		old.channels[0].holdCameraCommand = true;
		const pending = peer.playChime('front-door', 'bell');
		const rejected = expect(pending).rejects.toThrow(/closed|changed/);
		await vi.waitFor(() => expect(old.channels[0].commands).toContain('cameraControlCommand'));
		FakeDataChannel.rejectedSubscription = 'camera-1';
		old.connectionState = 'failed';
		old.onconnectionstatechange?.();
		await rejected;
		await vi.waitFor(() => expect(peer.sessionId).toBe('replacement'));
		expect(api.createSession).toHaveBeenLastCalledWith(
			expect.objectContaining({ type: 'offer' }),
			null,
			'first'
		);
		expect(peer.track('front-door')?.subscribed).toBe(true);
		expect(peer.track('garage')?.subscribed).toBe(false);
		const fresh = FakePeerConnection.latest!;
		expect(peer.talkbackError).toMatch(/check whether it ran/i);
		expect(fresh).not.toBe(old);
		expect(
			fresh.channels[0].subscriptions
				.filter((subscription) => subscription.liveAudioPreviewOffsetMs === -80)
				.map((subscription) => [subscription.kind, subscription.variantId])
		).toEqual([
			[MediaKind.VIDEO, 'sub'],
			[MediaKind.AUDIO, 'sub']
		]);
		expect(fresh.channels[0].commands).not.toContain('cameraControlCommand');
		await peer.playChime('front-door', 'bell');
		expect(fresh.channels[0].commands.filter((c) => c === 'cameraControlCommand')).toHaveLength(1);
		await peer.close();
	});

	it.each(['connection', 'ice'] as const)(
		'clears the session estimate immediately on %s disconnect before asynchronous teardown',
		async (kind) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			api.createSession.mockResolvedValue({
				session_id: 'network',
				answer: { type: 'answer', sdp: 'v=0' }
			});
			api.deleteSession.mockResolvedValue(undefined);
			const peer = new LivePeer();
			await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
			const connection = FakePeerConnection.latest!;
			connection.channels[0].onmessage?.(networkEstimate(8_000_000n));
			expect(peer.estimatedBitrateBps).toBe(8_000_000);
			if (kind === 'connection') {
				connection.connectionState = 'disconnected';
				connection.onconnectionstatechange?.();
			} else {
				connection.iceConnectionState = 'disconnected';
				connection.oniceconnectionstatechange?.();
			}
			expect(peer.estimatedBitrateBps).toBeNull();
			connection.channels[0].onmessage?.(networkEstimate(9_000_000n));
			expect(peer.estimatedBitrateBps).toBeNull();
			await peer.close();
		}
	);

	it('retries the latest plan when its replacement signaling attempt fails during recovery', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const response = { session_id: 'first', answer: { type: 'answer', sdp: 'v=0' } };
		api.createSession
			.mockResolvedValueOnce(response)
			.mockRejectedValueOnce(new ApiRequestError(503, 'temporarily unavailable'))
			.mockRejectedValueOnce(new ApiRequestError(503, 'still unavailable'))
			.mockResolvedValueOnce({ ...response, session_id: 'restored' });
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'low' }]);
		vi.useFakeTimers();
		try {
			FakePeerConnection.latest!.channels[0].close();
			await vi.advanceTimersByTimeAsync(1);
			await expect(peer.configure([{ cameraId: 'front-door', quality: 'high' }])).rejects.toThrow(
				'still unavailable'
			);
			await vi.runAllTimersAsync();
			expect(peer.sessionId).toBe('restored');
			expect(peer.track('front-door')?.requestedQuality).toBe('high');
		} finally {
			vi.useRealTimers();
			await peer.close();
		}
	});

	it('recovers while the old microphone prompt is open and stops a late microphone stream', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		let answer!: (stream: MediaStream) => void;
		const microphone = vi.spyOn(navigator.mediaDevices, 'getUserMedia').mockImplementation(
			() =>
				new Promise((resolve) => {
					answer = resolve;
				})
		);
		const response = { session_id: 'first', answer: { type: 'answer', sdp: 'v=0' } };
		api.createSession
			.mockResolvedValueOnce(response)
			.mockResolvedValueOnce({ ...response, session_id: 'restored' });
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'low' }]);
		FakePeerConnection.latest!.channels[0].onmessage?.(speakerInventory(AccessRole.ADMINISTRATOR));
		const command = peer.startTalkback({ all: true }).catch((error: Error) => error);
		await vi.waitFor(() => expect(microphone).toHaveBeenCalledOnce());
		FakePeerConnection.latest!.channels[0].close();
		expect(await command).toMatchObject({ message: expect.stringMatching(/connection changed/i) });
		await vi.waitFor(() => expect(peer.sessionId).toBe('restored'));
		const stop = vi.fn();
		answer({ getTracks: () => [{ stop }] } as unknown as MediaStream);
		await vi.waitFor(() => expect(stop).toHaveBeenCalledOnce());
		expect(peer.talkbackActive).toBe(false);
		await peer.close();
	});

	it('publishes live command errors before connecting', async () => {
		const peer = new LivePeer();
		await expect(peer.playChime('front-door', 'bell')).rejects.toThrow(/connect to live view/i);
		expect(peer.error).toBeNull();
		expect(peer.talkbackError).toMatch(/connect to live view/i);
	});

	it('releases an intentionally closed peer before remote delete and opens the next viewer without a continuation', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const response = { session_id: 'intentional', answer: { type: 'answer', sdp: 'v=0' } };
		api.createSession.mockResolvedValue(response);
		const peer = new LivePeer();
		const plan = { cameraId: 'front-door', quality: 'auto' } as const;
		await peer.configure([plan]);
		const old = FakePeerConnection.latest!;
		api.deleteSession.mockImplementationOnce(async () => {
			expect(peer.sessionId).toBeNull();
			old.channels[0].close();
		});
		await peer.configure([plan, { cameraId: 'garage', quality: 'low' }]);
		expect(api.createSession).toHaveBeenLastCalledWith(expect.anything(), null, undefined);
		await peer.close();
	});

	it('forgets a refused privacy continuation and waits for a new authorized configure', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const response = { session_id: 'initial', answer: { type: 'answer', sdp: 'v=0' } };
		api.createSession
			.mockResolvedValueOnce(response)
			.mockRejectedValueOnce(new ApiRequestError(401, 'ordinary disconnect'))
			.mockResolvedValueOnce({ ...response, session_id: 'authorized' });
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		const plans = [{ cameraId: 'front-door', quality: 'auto' }] as const;
		await peer.configure([...plans]);
		FakePeerConnection.latest!.channels[0].close();
		await vi.waitFor(() =>
			expect(api.deleteSession).toHaveBeenCalledWith('initial', null, undefined)
		);
		expect(api.createSession).toHaveBeenCalledTimes(2);
		expect(peer.sessionId).toBeNull();
		await peer.configure([...plans]);
		expect(api.createSession).toHaveBeenLastCalledWith(expect.anything(), null, undefined);
		expect(peer.sessionId).toBe('authorized');
		await peer.close();
	});

	it('forgets an unresumable 409 continuation and recovers automatically with a fresh session', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const response = { session_id: 'initial', answer: { type: 'answer', sdp: 'v=0' } };
		api.createSession
			.mockResolvedValueOnce(response)
			.mockRejectedValueOnce(new ApiRequestError(409, 'the previous session cannot be resumed'))
			.mockResolvedValueOnce({ ...response, session_id: 'recovered' });
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto' }]);
		FakePeerConnection.latest!.channels[0].close();
		await vi.waitFor(() => expect(peer.sessionId).toBe('recovered'));
		expect(api.deleteSession).toHaveBeenCalledWith('initial', null, undefined);
		expect(api.createSession).toHaveBeenCalledTimes(3);
		expect(api.createSession).toHaveBeenLastCalledWith(expect.anything(), null, undefined);
		await peer.close();
	});

	it('consumes an acknowledged continuation even if its opening media peer was displaced', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const response = { session_id: 'original', answer: { type: 'answer', sdp: 'v=0' } };
		const accepted = Promise.withResolvers<typeof response>();
		api.createSession
			.mockResolvedValueOnce(response)
			.mockReturnValueOnce(accepted.promise)
			.mockResolvedValueOnce({ ...response, session_id: 'fresh' });
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		FakePeerConnection.latest!.channels[0].close();
		await vi.waitFor(() => expect(api.createSession).toHaveBeenCalledTimes(2));
		FakePeerConnection.latest!.channels[0].close();
		accepted.resolve({ ...response, session_id: 'unused' });
		await vi.waitFor(() => expect(peer.sessionId).toBe('fresh'));
		expect(api.deleteSession).toHaveBeenCalledWith('unused', null, undefined);
		expect(api.createSession).toHaveBeenLastCalledWith(expect.anything(), null, undefined);
		await peer.close();
	});

	it.each(['main', 'sub'] as const)(
		'reconciles a refused pinned %s audio track without replacing admitted video',
		async (variant) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			api.createSession.mockResolvedValue({
				session_id: 'partial',
				answer: { type: 'answer', sdp: 'v=0' }
			});
			api.deleteSession.mockResolvedValue(undefined);
			FakeDataChannel.audioVariants = ['main', 'sub'];
			FakeDataChannel.subscriptionQuality = create(LiveQualityDiagnosticsSchema, {
				activeVariantId: variant
			});
			FakeDataChannel.rejectedSubscription = 'audio-0';
			const peer = new LivePeer();
			const plans = [
				{ cameraId: 'front-door', quality: 'auto', variantId: variant, audio: true }
			] as const;
			await peer.configure([...plans]);
			expect(peer.track('front-door')?.subscribed).toBe(true);
			expect(peer.needsAdmission('front-door')).toBe(true);
			FakeDataChannel.rejectedSubscription = null;
			await peer.configure([...plans]);
			await vi.waitFor(() => expect(peer.needsAdmission('front-door')).toBe(false));
			expect(
				FakePeerConnection.latest!.channels[0].subscriptions.map((s) => s.subscriptionId)
			).toEqual(['camera-0', 'audio-0', 'audio-0']);
			expect(FakePeerConnection.latest!.channels[0].subscriptions.at(-1)?.variantId).toBe(variant);
			await peer.close();
		}
	);

	it('recovers immediately if the signaled control channel is retired before opening', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		FakePeerConnection.holdNextControlOpen = true;
		const response = { session_id: 'opening', answer: { type: 'answer', sdp: 'v=0' } };
		api.createSession
			.mockResolvedValueOnce(response)
			.mockResolvedValueOnce({ ...response, session_id: 'restored' });
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		const opening = expect(
			peer.configure([{ cameraId: 'front-door', quality: 'low' }])
		).rejects.toThrow(/closed before opening/);
		await vi.waitFor(() => expect(peer.sessionId).toBe('opening'));
		FakePeerConnection.latest!.channels[0].close();
		await opening;
		await vi.waitFor(() => expect(peer.track('front-door')?.subscribed).toBe(true));
		expect(peer.sessionId).toBe('restored');
		await peer.close();
	});

	it('backs off up to 15s and keeps recovering when replacements flap immediately', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'flapping',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		const plans = [{ cameraId: 'front-door', quality: 'low' as const }];
		await peer.configure(plans);
		vi.useFakeTimers();
		try {
			for (const [index, delay] of [0, 750, 2000, 5000, 10000, 15000, 15000].entries()) {
				FakePeerConnection.latest!.channels[0].close();
				if (index >= 3) expect(peer.error).toMatch(/reconnecting/i);
				const before = api.createSession.mock.calls.length;
				for (let pulse = 0; pulse < 4; pulse++) await peer.configure(plans, 'reconcile');
				expect(api.createSession).toHaveBeenCalledTimes(before);
				await vi.advanceTimersByTimeAsync(delay);
				expect(peer.sessionId).toBe('flapping');
				expect(peer.error).toBeNull();
			}
			FakePeerConnection.latest!.channels[0].close();
			peer.resumeRecovery();
			await vi.advanceTimersByTimeAsync(0);
			expect(api.createSession).toHaveBeenCalledTimes(9);
			expect(peer.error).toBeNull();
		} finally {
			vi.useRealTimers();
			await peer.close();
		}
	});

	it('stops recovery on 403 access denial and keeps bounded 15s retries on 503 outage', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession
			.mockResolvedValueOnce({ session_id: 'first', answer: { type: 'answer', sdp: 'v=0' } })
			.mockRejectedValue(new ApiRequestError(403, 'signaling refused'));
		api.deleteSession.mockResolvedValue(undefined);
		const deniedPeer = new LivePeer();
		await deniedPeer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		vi.useFakeTimers();
		try {
			FakePeerConnection.latest!.channels[0].close();
			await vi.runAllTimersAsync();
			expect(api.createSession).toHaveBeenCalledTimes(2);
			expect(deniedPeer.sessionId).toBeNull();
			expect(vi.getTimerCount()).toBe(0);
		} finally {
			vi.useRealTimers();
			await deniedPeer.close();
		}

		api.createSession.mockReset();
		api.createSession
			.mockResolvedValueOnce({ session_id: 'first', answer: { type: 'answer', sdp: 'v=0' } })
			.mockRejectedValueOnce(new ApiRequestError(503, 'restarting'))
			.mockRejectedValueOnce(new ApiRequestError(503, 'restarting'))
			.mockRejectedValueOnce(new ApiRequestError(503, 'restarting'))
			.mockRejectedValueOnce(new ApiRequestError(503, 'restarting'))
			.mockRejectedValueOnce(new ApiRequestError(503, 'restarting'))
			.mockRejectedValueOnce(new ApiRequestError(503, 'restarting'))
			.mockResolvedValue({ session_id: 'recovered', answer: { type: 'answer', sdp: 'v=0' } });
		const outagePeer = new LivePeer();
		await outagePeer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		vi.useFakeTimers();
		try {
			FakePeerConnection.latest!.channels[0].close();
			await vi.advanceTimersByTimeAsync(0);
			for (const delay of [750, 2000, 5000, 10000, 15000]) {
				await vi.advanceTimersByTimeAsync(delay);
			}
			expect(outagePeer.error).toMatch(/reconnecting/i);
			await vi.advanceTimersByTimeAsync(15000);
			expect(api.createSession).toHaveBeenCalledTimes(8);
			expect(outagePeer.sessionId).toBe('recovered');
			expect(outagePeer.error).toBeNull();
			expect(vi.getTimerCount()).toBe(0);
		} finally {
			vi.useRealTimers();
			await outagePeer.close();
		}
	});

	it('keeps automatic plan refreshes stopped after initial denial until authorization is confirmed', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession
			.mockRejectedValueOnce(new ApiRequestError(403, 'denied'))
			.mockResolvedValue({ session_id: 'authorized', answer: { type: 'answer', sdp: 'v=0' } });
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		const plans = [{ cameraId: 'front-door', quality: 'auto' as const }];
		await expect(peer.configure(plans, 'reconcile')).rejects.toThrow('denied');
		for (let pulse = 0; pulse < 4; pulse++) await peer.configure(plans, 'reconcile');
		expect(api.createSession).toHaveBeenCalledOnce();
		peer.resumeRecovery();
		await vi.waitFor(() => expect(peer.sessionId).toBe('authorized'));
		expect(api.createSession).toHaveBeenCalledTimes(2);
		await peer.close();
	});

	it('leaves no channel-opening timer when signaling rejects revoked access', async () => {
		vi.useFakeTimers();
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockRejectedValue(new Error('Access was revoked'));
		const peer = new LivePeer();
		try {
			await expect(peer.configure([{ cameraId: 'front-door', quality: 'low' }])).rejects.toThrow(
				'Access was revoked'
			);
			expect(peer.connectionState).toBe('closed');
			expect(peer.error).toBe('Access was revoked');
			expect(vi.getTimerCount()).toBe(0);
		} finally {
			vi.clearAllTimers();
			vi.useRealTimers();
		}
	});

	it('leaves no channel-opening timer when an offer is abandoned', async () => {
		vi.useFakeTimers();
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const peer = new LivePeer();
		vi.spyOn(FakePeerConnection.prototype, 'createOffer').mockImplementation(async () => {
			peer.closeOnPageHide();
			return { type: 'offer', sdp: 'v=0' };
		});
		try {
			await peer.configure([{ cameraId: 'front-door', quality: 'low' }]);
			expect(api.createSession).not.toHaveBeenCalled();
			expect(peer.connectionState).toBe('closed');
			expect(vi.getTimerCount()).toBe(0);
		} finally {
			vi.clearAllTimers();
			vi.useRealTimers();
		}
	});

	it('still rejects and cleans up when a signaled control channel never opens', async () => {
		vi.useFakeTimers();
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		vi.spyOn(FakePeerConnection.prototype, 'setRemoteDescription').mockResolvedValue(undefined);
		api.createSession.mockResolvedValue({
			session_id: 'never-opened',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		try {
			const rejected = expect(
				peer.configure([{ cameraId: 'front-door', quality: 'low' }])
			).rejects.toThrow('WebRTC control-channel channel did not open.');
			await vi.advanceTimersByTimeAsync(10_000);
			await rejected;
			expect(api.deleteSession).toHaveBeenCalledWith('never-opened', null, undefined);
			expect(peer.connectionState).toBe('closed');
			expect(vi.getTimerCount()).toBe(0);
		} finally {
			vi.clearAllTimers();
			vi.useRealTimers();
		}
	});

	it('retains recovery errors for an authorized camera with no live source yet', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		FakeDataChannel.offlineCamera = 'offline-camera';
		api.createSession.mockResolvedValue({
			session_id: 'offline',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await expect(peer.configure([{ cameraId: 'offline-camera', quality: 'low' }])).rejects.toThrow(
			'no live source'
		);
		expect(api.deleteSession).toHaveBeenCalledWith('offline', null, undefined);
	});

	it('keeps an unadvertised camera unavailable without subscribing or failing other tracks', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'restricted',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await expect(
			peer.configure([
				{ cameraId: 'front-door', quality: 'low' },
				{ cameraId: 'hidden-camera', quality: 'low' }
			])
		).resolves.toBeUndefined();
		expect(peer.track('front-door')?.subscribed).toBe(true);
		expect(peer.track('hidden-camera')).toMatchObject({ status: 'unavailable', subscribed: false });
		expect(peer.error).toBeNull();
		expect(FakePeerConnection.latest?.channels[0].commands).toEqual(['subscribeMedia']);
		await peer.close();
	});

	it('shares one negotiated session and tears it down after unsubscribe', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: '42',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();

		await peer.configure([
			{ cameraId: 'front-door', quality: 'low' },
			{ cameraId: 'garage', quality: 'high', variantId: 'main' }
		]);

		expect(peer.sessionId).toBe('42');
		expect(Object.keys(peer.tracks)).toEqual(['front-door', 'garage']);
		expect(peer.track('front-door')).toMatchObject({
			status: 'connecting',
			requestedQuality: 'low',
			requestedVariantId: null,
			subscribed: true
		});
		expect(peer.track('garage')).toMatchObject({
			requestedQuality: 'high',
			requestedVariantId: 'main',
			subscribed: true
		});
		expect(
			FakePeerConnection.latest?.channels.map(({ label, options }) => [label, options])
		).toEqual([
			['control-channel', { negotiated: true, id: 0, ordered: true }],
			['reliable-data', { negotiated: true, id: 1, ordered: true }],
			['unreliable-data', { negotiated: true, id: 2, ordered: false, maxRetransmits: 0 }]
		]);

		await peer.close();

		expect(api.deleteSession).toHaveBeenCalledWith('42', null, undefined);
		expect(peer.sessionId).toBeNull();
		expect(peer.tracks).toEqual({});
		expect(peer.connectionState).toBe('closed');
	});

	it('keeps an unattached session alive while held and closes after release', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'held-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		const detach = peer.attach('front-door');
		const release = peer.hold();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);

		detach();
		await Promise.resolve();
		expect(api.deleteSession).not.toHaveBeenCalled();

		release();
		await vi.waitFor(() =>
			expect(api.deleteSession).toHaveBeenCalledWith('held-session', null, undefined)
		);
		expect(peer.tracks).toEqual({});
	});

	it('preserves the negotiated receiver while delivery is pulsed', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'pulse-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const peer = new LivePeer();
		const plan = { cameraId: 'front-door', quality: 'low' as const, variantId: 'sub' as const };

		await peer.configure([plan]);
		const connection = FakePeerConnection.latest;
		const receiver = {} as RTCRtpReceiver;
		const stream = new MediaStream();
		connection?.ontrack?.({
			transceiver: connection.transceivers[0],
			receiver,
			track: null,
			streams: [stream]
		} as unknown as RTCTrackEvent);
		expect(peer.track('front-door')).toMatchObject({ receiver, stream, subscribed: true });

		await peer.configure([{ ...plan, active: false }]);
		expect(peer.track('front-door')).toMatchObject({
			receiver,
			stream,
			status: 'queued',
			subscribed: false
		});

		await peer.configure([plan]);
		expect(peer.track('front-door')).toMatchObject({ receiver, stream, subscribed: true });
	});

	it('clears video MID routing on unsubscribe so a late track event does not leak onto an unsubscribed camera when a MID is reused', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'mid-reuse',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();

		await peer.configure([
			{ cameraId: 'front-door', quality: 'low', active: true },
			{ cameraId: 'garage', quality: 'low', active: false }
		]);
		const connection = FakePeerConnection.latest!;
		const sharedReceiver = {} as RTCRtpReceiver;
		const sharedStream = new MediaStream();
		connection.ontrack?.({
			transceiver: connection.transceivers[0],
			receiver: sharedReceiver,
			track: null,
			streams: [sharedStream]
		} as unknown as RTCTrackEvent);
		expect(peer.track('front-door')).toMatchObject({
			receiver: sharedReceiver,
			stream: sharedStream,
			status: 'live',
			subscribed: true
		});

		await peer.configure([
			{ cameraId: 'front-door', quality: 'low', active: false },
			{ cameraId: 'garage', quality: 'low', active: false }
		]);
		expect(peer.track('front-door')).toMatchObject({ status: 'queued', subscribed: false });

		const canvas = document.createElement('canvas');
		canvas.width = 16;
		canvas.height = 16;
		const reusedStream = canvas.captureStream(1);
		const reusedTrack = reusedStream.getVideoTracks()[0]!;
		const refreshedReceiver = { track: reusedTrack } as unknown as RTCRtpReceiver;
		FakeDataChannel.videoMidBySubscription['camera-1'] = '0';
		try {
			connection.ontrack?.({
				transceiver: connection.transceivers[0],
				receiver: refreshedReceiver,
				track: reusedTrack,
				streams: []
			} as unknown as RTCTrackEvent);
			expect(peer.track('front-door')).toMatchObject({ status: 'queued', subscribed: false });

			await peer.configure([
				{ cameraId: 'front-door', quality: 'low', active: false },
				{ cameraId: 'garage', quality: 'low', active: true }
			]);
			expect(peer.track('front-door')).toMatchObject({ status: 'queued', subscribed: false });
			expect(peer.track('garage')).toMatchObject({
				receiver: refreshedReceiver,
				status: 'live',
				subscribed: true
			});
			expect(peer.track('garage')?.stream?.getVideoTracks()).toEqual([reusedTrack]);
		} finally {
			for (const track of reusedStream.getTracks()) track.stop();
			await peer.close();
		}
	});

	it('releases an old subscription before admitting its replacement', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'bounded-handoff',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([
			{ cameraId: 'front-door', quality: 'low', active: false },
			{ cameraId: 'garage', quality: 'low', active: true }
		]);
		await peer.configure([
			{ cameraId: 'front-door', quality: 'low', active: true },
			{ cameraId: 'garage', quality: 'low', active: false }
		]);
		expect(FakePeerConnection.latest?.channels[0].commands).toEqual([
			'subscribeMedia',
			'unsubscribe',
			'subscribeMedia'
		]);
		expect(peer.track('front-door')?.subscribed).toBe(true);
		expect(peer.track('garage')?.subscribed).toBe(false);
		expect(peer.sessionId).toBe('bounded-handoff');
		await peer.close();
	});

	it('reports a refused stream without closing the other admitted streams', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		FakeDataChannel.rejectedSubscription = 'camera-1';
		api.createSession.mockResolvedValue({
			session_id: 'limited-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([
			{ cameraId: 'front-door', quality: 'low' },
			{ cameraId: 'garage', quality: 'low' }
		]);
		expect(peer.track('front-door')?.subscribed).toBe(true);
		expect(peer.track('garage')).toMatchObject({
			status: 'unavailable',
			subscribed: false,
			admissionError: 'Server did not admit this stream'
		});
		expect(peer.sessionId).toBe('limited-session');
		expect(api.deleteSession).not.toHaveBeenCalled();
		await peer.close();
	});

	it('stops local media when an eviction cannot be confirmed', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'failed-eviction',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'low' }]);
		FakeDataChannel.rejectUnsubscribe = true;
		await expect(
			peer.configure([{ cameraId: 'front-door', quality: 'low', active: false }])
		).rejects.toThrow();
		expect(peer.tracks).toEqual({});
		expect(peer.sessionId).toBeNull();
		expect(peer.error).toBe('Unable to release live streams');
		expect(api.deleteSession).toHaveBeenCalledWith('failed-eviction', null, undefined);
	});

	it('deletes a created server session when remote setup fails', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		FakeDataChannel.suppressCapabilities = true;
		FakePeerConnection.failRemoteDescription = true;
		api.createSession.mockResolvedValue({
			session_id: 'failed-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();

		await expect(peer.configure([{ cameraId: 'front-door', quality: 'low' }])).rejects.toThrow(
			'remote description rejected'
		);

		expect(api.deleteSession).toHaveBeenCalledWith('failed-session', null, undefined);
		expect(peer.error).toBe('remote description rejected');
		expect(peer.sessionId).toBeNull();
		expect(peer.tracks).toEqual({});
	});

	it.each(['connection', 'ice'] as const)(
		'recovers from transient %s disconnected state within the grace period without reconnecting',
		async (kind) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			api.createSession.mockResolvedValue({
				session_id: 'grace-session',
				answer: { type: 'answer', sdp: 'v=0' }
			});
			api.deleteSession.mockResolvedValue(undefined);
			const peer = new LivePeer();
			await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
			const connection = FakePeerConnection.latest!;
			connection.connectionState = 'connected';
			connection.iceConnectionState = 'connected';
			connection.channels[0].onmessage?.(networkEstimate(8_000_000n));
			expect(peer.estimatedBitrateBps).toBe(8_000_000);

			vi.useFakeTimers();
			try {
				if (kind === 'connection') {
					connection.connectionState = 'disconnected';
					connection.onconnectionstatechange?.();
				} else {
					connection.iceConnectionState = 'disconnected';
					connection.oniceconnectionstatechange?.();
				}
				await vi.advanceTimersByTimeAsync(3_999);
				expect(peer.sessionId).toBe('grace-session');
				expect(api.createSession).toHaveBeenCalledTimes(1);

				if (kind === 'connection') {
					connection.connectionState = 'connected';
					connection.onconnectionstatechange?.();
				} else {
					connection.iceConnectionState = 'connected';
					connection.oniceconnectionstatechange?.();
				}
				await vi.advanceTimersByTimeAsync(10_000);
				expect(peer.sessionId).toBe('grace-session');
				expect(api.createSession).toHaveBeenCalledTimes(1);
				expect(vi.getTimerCount()).toBe(0);
			} finally {
				vi.useRealTimers();
				await peer.close();
			}
		}
	);

	it('escalates a sustained disconnected live peer after the bounded grace timeout without resetting on repeated events', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession
			.mockResolvedValueOnce({ session_id: 'first', answer: { type: 'answer', sdp: 'v=0' } })
			.mockResolvedValueOnce({ session_id: 'restored', answer: { type: 'answer', sdp: 'v=0' } });
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto', audio: true }]);
		const connection = FakePeerConnection.latest!;
		connection.connectionState = 'connected';
		connection.iceConnectionState = 'connected';

		vi.useFakeTimers();
		try {
			connection.connectionState = 'disconnected';
			connection.onconnectionstatechange?.();
			await vi.advanceTimersByTimeAsync(2_000);
			connection.connectionState = 'connecting';
			connection.onconnectionstatechange?.();
			await vi.advanceTimersByTimeAsync(1_999);
			expect(peer.sessionId).toBe('first');
			expect(api.createSession).toHaveBeenCalledTimes(1);

			await vi.advanceTimersByTimeAsync(1);
			await vi.waitFor(() => expect(peer.sessionId).toBe('restored'));
			expect(api.createSession).toHaveBeenCalledTimes(2);
			expect(api.createSession).toHaveBeenLastCalledWith(
				expect.objectContaining({ type: 'offer' }),
				null,
				'first'
			);
		} finally {
			vi.useRealTimers();
			await peer.close();
		}
	});

	it('skips H.265 codec prioritization on Edge on Windows while keeping it on Chrome on Windows', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const capabilitiesSpy = vi.spyOn(RTCRtpReceiver, 'getCapabilities').mockReturnValue({
			codecs: [
				{ mimeType: 'video/H264', clockRate: 90_000, sdpFmtpLine: '' },
				{ mimeType: 'video/H265', clockRate: 90_000, sdpFmtpLine: '' }
			],
			headerExtensions: []
		});
		api.createSession.mockResolvedValue({
			session_id: 'codec-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);

		const edgeUa =
			'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36 Edg/158.0.0.0';
		const chromeUa =
			'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36';
		const userAgentSpy = vi.spyOn(Navigator.prototype, 'userAgent', 'get');

		userAgentSpy.mockReturnValue(edgeUa);
		const edgePeer = new LivePeer();
		await edgePeer.configure([{ cameraId: 'front-door', quality: 'auto' }]);
		const edgeVideoTransceiver = FakePeerConnection.latest!.transceivers[1];
		expect(edgeVideoTransceiver.setCodecPreferences).not.toHaveBeenCalled();
		expect(capabilitiesSpy).not.toHaveBeenCalled();
		await edgePeer.close();

		userAgentSpy.mockReturnValue(chromeUa);
		const chromePeer = new LivePeer();
		await chromePeer.configure([{ cameraId: 'front-door', quality: 'auto' }]);
		const chromeVideoTransceiver = FakePeerConnection.latest!.transceivers[1];
		expect(capabilitiesSpy).toHaveBeenCalledWith('video');
		expect(chromeVideoTransceiver.setCodecPreferences).toHaveBeenCalledWith([
			expect.objectContaining({ mimeType: 'video/H265' }),
			expect.objectContaining({ mimeType: 'video/H264' })
		]);
		await chromePeer.close();
	});

	it('prefers G.711 codecs on the sendonly talkback transceiver without restricting recvonly audio', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const senderCapabilities = vi.fn().mockReturnValue({
			codecs: [
				{ mimeType: 'audio/opus', clockRate: 48000, channels: 2 },
				{ mimeType: 'audio/PCMU', clockRate: 8000, channels: 1 },
				{ mimeType: 'audio/PCMA', clockRate: 8000, channels: 1 }
			],
			headerExtensions: []
		});
		vi.stubGlobal('RTCRtpSender', { getCapabilities: senderCapabilities });
		api.createSession.mockResolvedValue({
			session_id: 'talkback-codec-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);

		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto' }]);
		const [talkbackTransceiver, _videoTransceiver, recvAudioTransceiver] =
			FakePeerConnection.latest!.transceivers;
		expect(senderCapabilities).toHaveBeenCalledWith('audio');
		expect(talkbackTransceiver.setCodecPreferences).toHaveBeenCalledWith([
			expect.objectContaining({ mimeType: 'audio/PCMA' }),
			expect.objectContaining({ mimeType: 'audio/PCMU' }),
			expect.objectContaining({ mimeType: 'audio/opus' })
		]);
		expect(recvAudioTransceiver.setCodecPreferences).not.toHaveBeenCalled();
		await peer.close();
	});

	it('suppresses unhighlighted overview audio, rejects multi-camera audio plans, and drops stray audio frames or tracks', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'single-audio',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		FakeDataChannel.audioVariants = ['main', 'sub'];

		const peer = new LivePeer();
		await peer.configure([
			{ cameraId: 'front-door', quality: 'low', audio: false },
			{ cameraId: 'garage', quality: 'low', audio: false }
		]);
		const connection = FakePeerConnection.latest!;
		const channel = connection.channels[0];
		expect(channel.subscriptions.filter((s) => s.kind === MediaKind.AUDIO)).toHaveLength(0);
		expect(peer.track('front-door')).toMatchObject({ audioEnabled: false, audioStream: null });
		expect(peer.track('garage')).toMatchObject({ audioEnabled: false, audioStream: null });

		// Even if two plans ever try to enable audio simultaneously, configure fails closed.
		await expect(
			peer.configure([
				{ cameraId: 'front-door', quality: 'low', audio: true },
				{ cameraId: 'garage', quality: 'low', audio: true }
			])
		).rejects.toThrow(/at most one camera/i);

		// Highlighting front-door enables audio only for front-door and never garage.
		await peer.configure([
			{ cameraId: 'front-door', quality: 'low', audio: true },
			{ cameraId: 'garage', quality: 'low', audio: false }
		]);
		expect(
			channel.subscriptions.filter((s) => s.kind === MediaKind.AUDIO).map((s) => s.subscriptionId)
		).toEqual(['audio-0']);
		expect(peer.track('front-door')?.audioEnabled).toBe(true);
		expect(peer.track('garage')?.audioEnabled).toBe(false);

		// Switching focus to garage unsubscribes front-door audio and mutes/clears any stray audio track.
		await peer.configure([
			{ cameraId: 'front-door', quality: 'low', audio: false },
			{ cameraId: 'garage', quality: 'low', audio: true }
		]);
		expect(channel.unsubscribed.flat()).toContain('audio-0');
		expect(peer.track('front-door')).toMatchObject({
			audioEnabled: false,
			audioStream: null,
			audioReceiver: null
		});
		expect(peer.track('garage')?.audioEnabled).toBe(true);
		expect(
			channel.subscriptions.filter((s) => s.kind === MediaKind.AUDIO).map((s) => s.subscriptionId)
		).toEqual(['audio-0', 'audio-1']);

		// Disable and discard stray RTP audio on an unhighlighted camera transceiver.
		const strayTrack = { kind: 'audio', enabled: true } as unknown as MediaStreamTrack;
		const strayStream = { getAudioTracks: () => [strayTrack] } as unknown as MediaStream;
		connection.ontrack?.({
			transceiver: { mid: 'audio-0' } as unknown as RTCRtpTransceiver,
			receiver: { track: strayTrack } as unknown as RTCRtpReceiver,
			track: strayTrack,
			streams: [strayStream]
		} as unknown as RTCTrackEvent);
		expect(strayTrack.enabled).toBe(false);
		expect(peer.track('front-door')).toMatchObject({
			audioEnabled: false,
			audioStream: null,
			audioReceiver: null
		});

		// Mute and ignore stray reliable AAC frames for an unhighlighted camera binding.
		FakeDataChannel.audioUsesReliable = true;
		const mutedSpy = vi.spyOn(AacAudioPlayback.prototype, 'setMuted');
		const pushSpy = vi.spyOn(AacAudioPlayback.prototype, 'push');
		const configurePlaybackSpy = vi
			.spyOn(AacAudioPlayback.prototype, 'configure')
			.mockResolvedValue(undefined);
		await peer.configure([
			{ cameraId: 'front-door', quality: 'auto', audio: true },
			{ cameraId: 'garage', quality: 'low', audio: false }
		]);
		expect(configurePlaybackSpy).toHaveBeenCalledTimes(1);
		const reliableChannel = connection.channels.find((c) => c.label === 'reliable-data')!;
		const staleFrame = toBinary(
			MessageSchema,
			create(MessageSchema, {
				message: {
					case: 'audio',
					value: {
						message: {
							case: 'frame',
							value: {
								frameId: 1n,
								streamBindingId: 'audio-1',
								payload: new Uint8Array([1, 2, 3])
							}
						}
					}
				}
			})
		);
		reliableChannel.onmessage?.({ data: staleFrame.buffer } as MessageEvent);
		expect(pushSpy).not.toHaveBeenCalled();

		// Unhighlighting all tiles leaves zero active audio subscriptions and mutes active decoders.
		await peer.configure([
			{ cameraId: 'front-door', quality: 'low', audio: false },
			{ cameraId: 'garage', quality: 'low', audio: false }
		]);
		expect(mutedSpy).toHaveBeenCalledWith(true);
		expect(peer.track('front-door')?.audioEnabled).toBe(false);
		expect(peer.track('garage')?.audioEnabled).toBe(false);
		await peer.close();
	});

	it('keeps track object identity stable on repeated no-op configure calls inside a reactive effect', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'effect-loop-guard',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);

		const peer = new LivePeer();
		const plans = [{ cameraId: 'front-door', quality: 'low' as const, audio: false }];
		let effectRuns = 0;
		const stop = $effect.root(() => {
			$effect(() => {
				effectRuns += 1;
				void peer.configure(plans, 'reconcile');
			});
		});

		try {
			flushSync();
			await vi.waitFor(() => {
				expect(peer.track('front-door')?.subscribed).toBe(true);
			});
			const stableTracks = peer.tracks;
			await peer.configure(plans, 'reconcile');
			flushSync();
			expect(effectRuns).toBe(1);
			expect(peer.tracks).toBe(stableTracks);
		} finally {
			stop();
			await peer.close();
		}
	});

	it('scopes isTalkbackActiveFor per target and reports partial talkback route failures', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'talkback-scope',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto' }]);
		const connection = FakePeerConnection.latest!;
		connection.channels[0].onmessage?.(
			notification({
				case: 'initialCapabilities',
				value: create(ServerCapabilitiesSchema, {
					accessSession: { role: AccessRole.ADMINISTRATOR },
					cameras: [
						{
							sourceId: 'front-door',
							groupIds: ['entrance'],
							deviceCapabilities: { twoWayAudio: true, quickReplies: [], chimes: [] }
						},
						{
							sourceId: 'side-door',
							groupIds: ['yard'],
							deviceCapabilities: { twoWayAudio: true, quickReplies: [], chimes: [] }
						}
					],
					sourceSessions: [
						{ sourceId: 'front-door', sourceSessionId: 'camera:front-door', video: {} }
					]
				})
			})
		);
		const sender = { replaceTrack: vi.fn(async () => undefined) };
		Object.defineProperty(connection.transceivers[0], 'sender', { value: sender });
		const track = { kind: 'audio', stop: vi.fn() } as unknown as MediaStreamTrack;
		vi.stubGlobal('navigator', {
			mediaDevices: {
				getUserMedia: vi.fn(async () => ({
					getTracks: () => [track],
					getAudioTracks: () => [track]
				}))
			}
		});

		await peer.startTalkback({ sourceId: 'front-door' });
		expect(peer.isTalkbackActiveFor('front-door')).toBe(true);
		expect(peer.isTalkbackActiveFor('side-door')).toBe(false);
		await peer.stopTalkback();
		expect(peer.isTalkbackActiveFor('front-door')).toBe(false);

		await peer.startTalkback({ groupId: 'entrance' });
		expect(peer.isTalkbackActiveFor('front-door')).toBe(true);
		expect(peer.isTalkbackActiveFor('side-door')).toBe(false);

		connection.channels[0].onmessage?.(
			talkbackRoute('talkback-scope', 'entrance', ['front-door'], ['side-door'])
		);
		expect(peer.talkbackActive).toBe(true);
		expect(peer.talkbackError).toContain('1 talkback route failed');
		peer.clearTalkbackError();
		expect(peer.talkbackError).toBeNull();

		await peer.startTalkback({ all: true });
		await peer.stopTalkback();
		await peer.startTalkback({ all: true });
		expect(peer.isTalkbackActiveFor('front-door')).toBe(true);
		expect(peer.isTalkbackActiveFor('side-door')).toBe(true);
		await peer.close();
	});

	it('maps duplex & doorbell flags, evicts on force-stop notification, and invokes doorbell/chime settings RPCs', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'doorbell-ctrl',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'auto' }]);
		const connection = FakePeerConnection.latest!;
		connection.channels[0].onmessage?.(
			notification({
				case: 'initialCapabilities',
				value: create(ServerCapabilitiesSchema, {
					accessSession: { role: AccessRole.ADMINISTRATOR },
					cameras: [
						{
							sourceId: 'front-door',
							deviceCapabilities: {
								twoWayAudio: true,
								talkbackDuplex: TalkbackDuplexMode.HALF_DUPLEX,
								quickReplies: [{ assetId: '1', displayName: 'Leave package' }],
								chimes: [{ assetId: 'c1', displayName: 'Hallway' }],
								doorbell: {
									autoReply: true,
									doorbellVolumes: true,
									buttonSound: true,
									doorbellLed: true,
									chimeSettings: true,
									hardwiredChime: true
								}
							}
						}
					]
				})
			})
		);

		expect(peer.cameraAudioAssets['front-door']?.talkbackDuplex).toBe('half');
		expect(peer.cameraAudioAssets['front-door']?.doorbell).toEqual({
			autoReply: true,
			doorbellVolumes: true,
			buttonSound: true,
			doorbellLed: true,
			chimeSettings: true,
			hardwiredChime: true
		});

		const sender = { replaceTrack: vi.fn(async () => undefined) };
		Object.defineProperty(connection.transceivers[0], 'sender', { value: sender });
		const track = { kind: 'audio', stop: vi.fn() } as unknown as MediaStreamTrack;
		vi.stubGlobal('navigator', {
			mediaDevices: {
				getUserMedia: vi.fn(async () => ({
					getTracks: () => [track],
					getAudioTracks: () => [track]
				}))
			}
		});

		await peer.startTalkback({ sourceId: 'front-door' });
		expect(peer.talkbackActive).toBe(true);
		connection.channels[0].onmessage?.(
			notification({
				case: 'talkbackState',
				value: create(TalkbackStateSchema, {
					ownerSessionId: 'doorbell-ctrl',
					target: { selection: { case: 'sourceId', value: 'front-door' } },
					activeSourceIds: [],
					failedSourceIds: ['front-door']
				})
			})
		);
		expect(peer.talkbackActive).toBe(false);
		expect(peer.talkbackError).toContain('released');

		connection.channels[0].onRequest = (req) => {
			if (req.command.case === 'talkbackCommand' && req.command.value.action.case === 'forceStop') {
				return create(OkSchema, { result: { case: undefined, value: undefined } });
			}
			return null;
		};

		await peer.forceStopTalkback();
		await peer.close();
	});

	it('pauses recovery while tab is hidden and retries immediately on visible or online wake', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		let visibility: DocumentVisibilityState = 'hidden';
		const visibilitySpy = vi
			.spyOn(document, 'visibilityState', 'get')
			.mockImplementation(() => visibility);
		const docRemoveSpy = vi.spyOn(document, 'removeEventListener');
		const winRemoveSpy = vi.spyOn(window, 'removeEventListener');

		api.createSession
			.mockResolvedValueOnce({ session_id: 'initial', answer: { type: 'answer', sdp: 'v=0' } })
			.mockRejectedValueOnce(new ApiRequestError(503, 'offline'))
			.mockResolvedValue({ session_id: 'woken', answer: { type: 'answer', sdp: 'v=0' } });
		api.deleteSession.mockResolvedValue(undefined);

		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'low' }]);
		vi.useFakeTimers();
		try {
			// Hidden tab defers recovery timer without burning attempts.
			FakePeerConnection.latest!.channels[0].close();
			await vi.advanceTimersByTimeAsync(60_000);
			expect(api.createSession).toHaveBeenCalledTimes(1);
			expect(vi.getTimerCount()).toBe(0);

			// Returning visible retries immediately at 0ms (503 schedules next backoff timer).
			visibility = 'visible';
			document.dispatchEvent(new Event('visibilitychange'));
			await vi.advanceTimersByTimeAsync(0);
			expect(api.createSession).toHaveBeenCalledTimes(2);
			expect(vi.getTimerCount()).toBe(1);

			// Browser 'online' event cancels the pending backoff timer and retries immediately.
			window.dispatchEvent(new Event('online'));
			await vi.advanceTimersByTimeAsync(0);
			expect(api.createSession).toHaveBeenCalledTimes(3);
			expect(peer.sessionId).toBe('woken');
		} finally {
			vi.useRealTimers();
			await peer.close();
			expect(docRemoveSpy).toHaveBeenCalledWith('visibilitychange', expect.any(Function));
			expect(winRemoveSpy).toHaveBeenCalledWith('online', expect.any(Function));
			visibilitySpy.mockRestore();
			docRemoveSpy.mockRestore();
			winRemoveSpy.mockRestore();
		}
	});

	it('restarts a single stalled track in place first and recycles the peer on repeated stalls', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession
			.mockResolvedValueOnce({ session_id: 's1', answer: { type: 'answer', sdp: 'v=0' } })
			.mockResolvedValue({ session_id: 's2', answer: { type: 'answer', sdp: 'v=0' } });
		api.deleteSession.mockResolvedValue(undefined);

		const peer = new LivePeer();
		await peer.configure([
			{ cameraId: 'front-door', quality: 'low' },
			{ cameraId: 'garage', quality: 'low' }
		]);
		const firstConn = FakePeerConnection.latest!;
		const channel = firstConn.channels[0];
		expect(peer.track('front-door')?.subscribed).toBe(true);
		expect(peer.track('garage')?.subscribed).toBe(true);

		vi.useFakeTimers();
		try {
			// Inactive/unknown camera is a safe no-op.
			await peer.recoverStalledTrack('sleeping-cam');
			expect(channel.unsubscribed).toHaveLength(0);

			// Attempt 1 restarts only 'front-door' in place without closing session 's1'.
			await peer.recoverStalledTrack('front-door');
			expect(channel.unsubscribed).toEqual([['camera-0', 'audio-0']]);
			expect(peer.sessionId).toBe('s1');
			expect(peer.track('front-door')?.subscribed).toBe(true);
			expect(peer.track('garage')?.subscribed).toBe(true);

			// Cooldown suppresses immediate repeat within 15s.
			await vi.advanceTimersByTimeAsync(5_000);
			await peer.recoverStalledTrack('front-door');
			expect(channel.unsubscribed).toHaveLength(1);
			expect(peer.sessionId).toBe('s1');

			// Recent frame activity suppresses stall recovery from duplicate or hidden video sinks.
			peer.noteTrackActivity('front-door');
			await vi.advanceTimersByTimeAsync(2_000);
			await peer.recoverStalledTrack('front-door');
			expect(channel.unsubscribed).toHaveLength(1);
			expect(peer.sessionId).toBe('s1');

			// Receiving frames resets consecutive stall count so next stall >=15s later stays soft.
			peer.noteTrackActivity('front-door');
			await vi.advanceTimersByTimeAsync(11_000);
			await peer.recoverStalledTrack('front-door');
			expect(channel.unsubscribed).toHaveLength(2);
			expect(peer.sessionId).toBe('s1');

			// Consecutive second stall after >=15s without noteTrackActivity escalates to peer recycle.
			await vi.advanceTimersByTimeAsync(15_000);
			await peer.recoverStalledTrack('front-door');
			await vi.advanceTimersByTimeAsync(0);
			expect(peer.sessionId).toBe('s2');
			expect(api.createSession).toHaveBeenCalledTimes(2);
		} finally {
			vi.useRealTimers();
			await peer.close();
		}
	});

	it('ignores queued recoverStalledTrack once a peer replacement supersedes currentPeer', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		let resolveReplacement!: (value: {
			session_id: string;
			answer: { type: 'answer'; sdp: string };
		}) => void;
		api.createSession
			.mockResolvedValueOnce({ session_id: 's1', answer: { type: 'answer', sdp: 'v=0' } })
			.mockImplementationOnce(
				() =>
					new Promise((resolve) => {
						resolveReplacement = resolve;
					})
			);
		api.deleteSession.mockResolvedValue(undefined);

		const peer = new LivePeer();
		await peer.configure([{ cameraId: 'front-door', quality: 'low' }]);
		expect(peer.sessionId).toBe('s1');

		// Enqueue a peer replacement (topology change: add second camera) that suspends while creating s2,
		// then enqueue recoverStalledTrack from the old peer before s2 finishes opening.
		const reconfigure = peer.configure([
			{ cameraId: 'front-door', quality: 'high' },
			{ cameraId: 'garage', quality: 'low' }
		]);
		const staleRecovery = peer.recoverStalledTrack('front-door');
		await vi.waitFor(() => expect(resolveReplacement).toBeTypeOf('function'));
		resolveReplacement({ session_id: 's2', answer: { type: 'answer', sdp: 'v=0' } });
		await reconfigure;
		await staleRecovery;

		const newChannel = FakePeerConnection.latest!.channels[0];
		expect(peer.sessionId).toBe('s2');
		expect(newChannel.unsubscribed).toHaveLength(0);
		await peer.close();
	});

	it('detaches wake listeners when reconcile disables all plans while waiting for wake', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		let visibility: DocumentVisibilityState = 'hidden';
		const visibilitySpy = vi
			.spyOn(document, 'visibilityState', 'get')
			.mockImplementation(() => visibility);
		const docRemoveSpy = vi.spyOn(document, 'removeEventListener');
		const winRemoveSpy = vi.spyOn(window, 'removeEventListener');
		api.createSession.mockResolvedValueOnce({
			session_id: 's1',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);

		const peer = new LivePeer();
		try {
			await peer.configure([{ cameraId: 'front-door', quality: 'low' }]);
			FakePeerConnection.latest!.channels[0].close();
			expect(peer.sessionId).toBeNull();

			await peer.configure(
				[{ cameraId: 'front-door', quality: 'low', active: false }],
				'reconcile'
			);
			expect(docRemoveSpy).toHaveBeenCalledWith('visibilitychange', expect.any(Function));
			expect(winRemoveSpy).toHaveBeenCalledWith('online', expect.any(Function));
		} finally {
			visibility = 'visible';
			await peer.close();
			visibilitySpy.mockRestore();
			docRemoveSpy.mockRestore();
			winRemoveSpy.mockRestore();
		}
	});
});
