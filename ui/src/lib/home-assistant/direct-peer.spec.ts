import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
	CameraSnapshotChunkSchema,
	CameraSnapshotResultSchema,
	ControlEnvelopeSchema,
	MessageSchema,
	NotificationSchema,
	OkSchema,
	PtzResultSchema,
	ResponseSchema,
	ServerCapabilitiesSchema,
	type Request
} from '../proto/webrtc_pb';
import { DirectPeer } from './direct-peer';

const http = vi.hoisted(() => ({ createDirectSession: vi.fn(), deleteDirectSession: vi.fn() }));
vi.mock('./direct-http', async (importOriginal) => ({
	...(await importOriginal<typeof import('./direct-http')>()),
	...http
}));

class FakeChannel {
	readyState = 'open';
	binaryType = 'blob';
	onmessage: ((event: MessageEvent) => void) | null = null;
	onclose: (() => void) | null = null;
	onerror: (() => void) | null = null;
	commands: Request[] = [];
	responseMid = 'opaque-7';
	holdResponses = false;
	peerRef: FakePeer | null = null;

	constructor(
		readonly label: string,
		readonly options: RTCDataChannelInit
	) {}

	send(bytes: Uint8Array): void {
		const envelope = fromBinary(ControlEnvelopeSchema, bytes);
		if (envelope.message.case !== 'request') throw new Error('Expected a request.');
		const request = envelope.message.value;
		this.commands.push(request);
		if (this.holdResponses) return;
		let result: Record<string, unknown> | undefined;
		if (request.command.case === 'subscribeMedia') {
			result = {
				case: 'subscriptionResult',
				value: {
					subscriptionId: request.command.value.subscriptionId,
					selectedVariantId: 'main',
					delivery: { case: 'rtp', value: { mid: this.responseMid } }
				}
			};
		} else if (
			request.command.case === 'cameraControlCommand' &&
			request.command.value.action.case === 'ptz' &&
			request.command.value.action.value.action.case === 'listPresets'
		) {
			result = {
				case: 'ptzResult',
				value: create(PtzResultSchema, {
					sourceId: request.command.value.action.value.sourceId,
					presets: [{ presetId: 1, name: 'Gate' }]
				})
			};
		} else if (
			request.command.case === 'cameraControlCommand' &&
			request.command.value.action.case === 'getSnapshot'
		) {
			result = {
				case: 'cameraSnapshotResult',
				value: create(CameraSnapshotResultSchema, {
					sourceId: request.command.value.action.value.sourceId,
					contentType: 'image/jpeg',
					width: 640,
					height: 360,
					transferId: 'snap-1',
					chunkCount: 2,
					totalBytes: 4n
				})
			};
			setTimeout(() => {
				const reliable = this.peerRef?.channels[1];
				if (!reliable) return;
				for (const [idx, part] of [new Uint8Array([1, 2]), new Uint8Array([3, 4])].entries()) {
					reliable.deliver(
						toBinary(
							MessageSchema,
							create(MessageSchema, {
								message: {
									case: 'cameraSnapshot',
									value: {
										message: {
											case: 'chunk',
											value: create(CameraSnapshotChunkSchema, {
												transferId: 'snap-1',
												chunkIndex: idx,
												chunkCount: 2,
												payload: part
											})
										}
									}
								}
							})
						)
					);
				}
			}, 0);
		}
		const response = create(ControlEnvelopeSchema, {
			message: {
				case: 'response',
				value: create(ResponseSchema, {
					requestId: request.requestId,
					result: {
						case: 'ok',
						value: create(OkSchema, { result: result as never })
					}
				})
			}
		});
		queueMicrotask(() => this.deliver(toBinary(ControlEnvelopeSchema, response)));
	}

	deliver(bytes: Uint8Array): void {
		this.onmessage?.(new MessageEvent('message', { data: bytes.slice().buffer }));
	}
}

class FakePeer {
	static instances: FakePeer[] = [];
	static sendCapabilities = true;
	channels: FakeChannel[] = [];
	transceivers: RTCRtpTransceiver[] = [];
	localDescription: RTCSessionDescriptionInit | null = null;
	connectionState = 'new';
	iceGatheringState = 'gathering';
	ontrack: ((event: RTCTrackEvent) => void) | null = null;
	onconnectionstatechange: (() => void) | null = null;
	close = vi.fn(() => {
		this.connectionState = 'closed';
	});

	constructor() {
		FakePeer.instances.push(this);
	}
	createDataChannel(label: string, options: RTCDataChannelInit) {
		const channel = new FakeChannel(label, options);
		channel.peerRef = this;
		this.channels.push(channel);
		return channel;
	}
	addTransceiver(kind: string, options: RTCRtpTransceiverInit) {
		const valid =
			(kind === 'video' && options.direction === 'recvonly') ||
			(kind === 'audio' && (options.direction === 'recvonly' || options.direction === 'sendonly'));
		if (!valid) throw new Error('Invalid capacity.');
		const transceiver = {
			mid: `opaque-${this.transceivers.length}`,
			direction: options.direction,
			receiver: { track: { kind, stop: vi.fn() } },
			sender: { replaceTrack: vi.fn(async () => undefined) },
			setCodecPreferences: vi.fn()
		} as unknown as RTCRtpTransceiver;
		this.transceivers.push(transceiver);
		return transceiver;
	}
	async createOffer() {
		if (this.transceivers.length !== 21) {
			throw new Error('Capacity was not established before the offer.');
		}
		return { type: 'offer', sdp: 'v=0\r\na=mid:opaque-7' };
	}
	async setLocalDescription(offer: RTCSessionDescriptionInit) {
		this.localDescription = offer;
	}
	async setRemoteDescription() {
		if (!FakePeer.sendCapabilities) return;
		const envelope = create(ControlEnvelopeSchema, {
			message: {
				case: 'notification',
				value: create(NotificationSchema, {
					event: {
						case: 'initialCapabilities',
						value: create(ServerCapabilitiesSchema, { revision: 1n })
					}
				})
			}
		});
		this.channels[0]!.deliver(toBinary(ControlEnvelopeSchema, envelope));
	}
}

function peer() {
	return new DirectPeer(
		{ endpoint: 'https://keeppeek.example.net', token: 'test-credential' },
		{ capabilities: vi.fn(), track: vi.fn(), failure: vi.fn() }
	);
}

beforeEach(() => {
	vi.stubGlobal('RTCPeerConnection', FakePeer);
	vi.stubGlobal(
		'MediaStream',
		class {
			constructor(readonly tracks: MediaStreamTrack[]) {}
		}
	);
	http.createDirectSession.mockResolvedValue({
		session_id: 'session',
		answer: { type: 'answer', sdp: 'v=0' }
	});
	http.deleteDirectSession.mockResolvedValue(undefined);
});

afterEach(() => {
	vi.unstubAllGlobals();
	vi.useRealTimers();
	vi.clearAllMocks();
	vi.restoreAllMocks();
	FakePeer.instances = [];
	FakePeer.sendCapabilities = true;
});

describe('Home Assistant direct WebRTC contract', () => {
	it('bounds a browser offer that never settles', async () => {
		vi.useFakeTimers();
		const offer = vi
			.spyOn(FakePeer.prototype, 'createOffer')
			.mockImplementation(() => new Promise(() => {}));
		const connection = peer();
		const rejected = expect(connection.open()).rejects.toThrow(/offer.*timed out/i);
		await vi.advanceTimersByTimeAsync(10_001);
		await rejected;
		await connection.close();
		expect(http.createDirectSession).not.toHaveBeenCalled();
		offer.mockRestore();
	});

	it('accepts exactly 32 pending requests and rejects the 33rd', async () => {
		const connection = peer();
		await connection.open();
		const channel = FakePeer.instances[0]!.channels[0]!;
		channel.holdResponses = true;
		const pending = Promise.allSettled(
			Array.from({ length: 32 }, () => connection.unsubscribe('pending'))
		);
		await expect(connection.unsubscribe('overflow')).rejects.toThrow('Too many live requests');
		expect(channel.commands).toHaveLength(32);
		await connection.close();
		expect(await pending).toHaveLength(32);
	});

	it('creates the 5-channel topology with 16 video, 4 audio, and 1 talkback transceiver', async () => {
		const connection = peer();
		expect((await connection.open()).revision).toBe(1n);
		const browser = FakePeer.instances[0]!;
		expect(browser.channels.map(({ label, options }) => ({ label, options }))).toEqual([
			{ label: 'control-channel', options: { id: 0, negotiated: true, ordered: true } },
			{ label: 'reliable-data', options: { id: 1, negotiated: true, ordered: true } },
			{
				label: 'unreliable-data',
				options: { id: 2, negotiated: true, ordered: false, maxRetransmits: 0 }
			},
			{ label: 'stored-media', options: { id: 3, negotiated: true, ordered: false } },
			{
				label: 'stored-media-scrub',
				options: { id: 4, negotiated: true, ordered: false, maxRetransmits: 2 }
			}
		]);
		expect(browser.transceivers).toHaveLength(21);
		await connection.close();
	});

	it('maps a subscription to the exact opaque MID returned by the server', async () => {
		const connection = peer();
		await connection.open();
		expect(
			await connection.subscribe({
				subscriptionId: 'card-source',
				sourceSessionId: 'live-source',
				quality: 'auto'
			})
		).toMatchObject({ mid: 'opaque-7', variantId: 'main' });
		expect(connection.stream('opaque-7')).not.toBeNull();
		await connection.unsubscribe('card-source');
		expect(
			FakePeer.instances[0]!.channels[0]!.commands.map((request) => request.command.case)
		).toEqual(['subscribeMedia', 'unsubscribe']);
		await connection.close();
	});

	it('supports PTZ commands, presets, doorbell actions, and chunked snapshots', async () => {
		const connection = peer();
		await connection.open();
		await connection.ptzContinuous('cam-1', { pan: 0.5, tilt: 0, zoom: 0 });
		await connection.ptzStop('cam-1');
		expect(await connection.listPtzPresets('cam-1')).toEqual([{ id: 1, name: 'Gate' }]);
		await connection.gotoPtzPreset('cam-1', 1);
		await connection.playQuickReply('cam-1', 'reply-1');
		await connection.playChime('cam-1', 'chime-1');
		const snapshot = await connection.getSnapshot('cam-1');
		expect(snapshot.contentType).toBe('image/jpeg');
		expect(snapshot.dataUrl).toBe(`data:image/jpeg;base64,${btoa('\x01\x02\x03\x04')}`);
		await connection.close();
	});

	it('rejects a MID that was not present in the local offer', async () => {
		const connection = peer();
		await connection.open();
		FakePeer.instances[0]!.channels[0]!.responseMid = 'not-offered';
		await expect(
			connection.subscribe({
				subscriptionId: 'card-source',
				sourceSessionId: 'live-source',
				quality: 'low'
			})
		).rejects.toThrow(/MID/);
		await connection.close();
	});

	it('dispatches session deletion synchronously on close once created', async () => {
		const connection = peer();
		await connection.open();
		const closing = connection.close();
		expect(http.deleteDirectSession).toHaveBeenCalledTimes(1);
		expect(http.deleteDirectSession).toHaveBeenCalledWith(expect.anything(), 'session');
		await closing;
	});

	it('deletes a late-created session exactly once when removed during bootstrap', async () => {
		let finishCreate!: (value: unknown) => void;
		http.createDirectSession.mockImplementation(
			() =>
				new Promise((resolve) => {
					finishCreate = resolve;
				})
		);
		const connection = peer();
		const opening = connection.open();
		const rejected = expect(opening).rejects.toThrow(/closed/i);
		await vi.waitFor(() => expect(http.createDirectSession).toHaveBeenCalledTimes(1));
		const closing = connection.close();
		finishCreate({ session_id: 'late-session', answer: { type: 'answer', sdp: 'v=0' } });
		await closing;
		await rejected;
		await connection.close();
		expect(http.deleteDirectSession).toHaveBeenCalledTimes(1);
		expect(http.deleteDirectSession).toHaveBeenCalledWith(expect.anything(), 'late-session');
	});

	it('bounds the capabilities wait and closes the allocated session', async () => {
		vi.useFakeTimers();
		FakePeer.sendCapabilities = false;
		const connection = peer();
		const opening = connection.open();
		const rejected = expect(opening).rejects.toThrow(/capabilities/i);
		await vi.advanceTimersByTimeAsync(10_001);
		await rejected;
		await connection.close();
		expect(http.deleteDirectSession).toHaveBeenCalledTimes(1);
	});

	it('prefers G.711 codecs on the sendonly talkback transceiver only', async () => {
		const senderCapabilities = vi.fn().mockReturnValue({
			codecs: [
				{ mimeType: 'audio/opus', clockRate: 48000, channels: 2 },
				{ mimeType: 'audio/PCMU', clockRate: 8000, channels: 1 },
				{ mimeType: 'audio/PCMA', clockRate: 8000, channels: 1 }
			],
			headerExtensions: []
		});
		vi.stubGlobal('RTCRtpSender', { getCapabilities: senderCapabilities });

		const connection = peer();
		await connection.open();
		const rawPeer = FakePeer.instances[0];
		const talkback = rawPeer.transceivers.at(-1)!;
		const recvAudios = rawPeer.transceivers.slice(16, 20);
		expect(senderCapabilities).toHaveBeenCalledWith('audio');
		expect(talkback.setCodecPreferences).toHaveBeenCalledWith([
			expect.objectContaining({ mimeType: 'audio/PCMA' }),
			expect.objectContaining({ mimeType: 'audio/PCMU' }),
			expect.objectContaining({ mimeType: 'audio/opus' })
		]);
		for (const recvAudio of recvAudios) {
			expect(recvAudio.setCodecPreferences).not.toHaveBeenCalled();
		}
		await connection.close();
	});
});
