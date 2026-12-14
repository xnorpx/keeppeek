import { appendFileSync } from 'node:fs';
import { createConnection, type Socket } from 'node:net';
import { PUBLIC_DEMO_CAMERAS, type PublicDemoCamera } from '../src/lib/public-demo-cameras';

export interface RtspResponse {
	readonly statusCode: number;
	readonly statusLine: string;
	readonly headers: ReadonlyMap<string, string>;
	readonly body: string;
}

export interface H264TrackInfo {
	readonly trackUrl: string;
	readonly payloadType: number;
	readonly hasSpropParameterSets: boolean;
}

export interface DemoCameraCheckResult {
	readonly camera: PublicDemoCamera;
	readonly ok: boolean;
	readonly elapsedMs: number;
	readonly attempts: number;
	readonly detail: string;
}

export interface ProbeOptions {
	readonly connectTimeoutMs?: number;
	readonly attemptTimeoutMs?: number;
	readonly minVideoPackets?: number;
	readonly maxAttempts?: number;
	readonly retryDelayMs?: number;
}

const DEFAULT_CONNECT_TIMEOUT_MS = 8_000;
const DEFAULT_ATTEMPT_TIMEOUT_MS = 15_000;
const DEFAULT_MIN_VIDEO_PACKETS = 5;
const DEFAULT_MAX_ATTEMPTS = 3;
const DEFAULT_RETRY_DELAY_MS = 3_000;
const MAX_BUFFER_BYTES = 512 * 1024;
const DEMO_CAMERA_SOURCE_PATH = 'ui/src/lib/public-demo-cameras.ts';

export function parseRtspResponse(raw: string): RtspResponse {
	const headerEnd = raw.indexOf('\r\n\r\n');
	const head = headerEnd === -1 ? raw : raw.slice(0, headerEnd);
	const body = headerEnd === -1 ? '' : raw.slice(headerEnd + 4);
	const lines = head.split('\r\n');
	const statusLine = lines[0]?.trim() ?? '';
	const match = /^RTSP\/\d+\.\d+\s+(\d{3})\b/.exec(statusLine);
	if (!match) {
		throw new Error(`invalid RTSP status line: ${statusLine || '(empty)'}`);
	}
	const headers = new Map<string, string>();
	for (let index = 1; index < lines.length; index += 1) {
		const line = lines[index] ?? '';
		const colon = line.indexOf(':');
		if (colon <= 0) continue;
		const key = line.slice(0, colon).trim().toLowerCase();
		const value = line.slice(colon + 1).trim();
		const existing = headers.get(key);
		headers.set(key, existing ? `${existing}, ${value}` : value);
	}
	return {
		statusCode: Number.parseInt(match[1] ?? '0', 10),
		statusLine,
		headers,
		body
	};
}

export function resolveControlUrl(control: string, baseUrl: string): string {
	const trimmed = control.trim();
	if (!trimmed || trimmed === '*') return baseUrl;
	if (/^rtsp:\/\//i.test(trimmed)) return trimmed;
	const normalizedBase = baseUrl.endsWith('/') ? baseUrl : `${baseUrl}/`;
	if (trimmed.startsWith('/')) {
		const parsed = new URL(baseUrl);
		return `${parsed.protocol}//${parsed.host}${trimmed}`;
	}
	return `${normalizedBase}${trimmed}`;
}

export function parseSdpH264Track(sdp: string, baseUrl: string): H264TrackInfo {
	const lines = sdp.split(/\r?\n/);
	let inVideo = false;
	let payloadType: number | null = null;
	let trackControl: string | null = null;
	let hasSpropParameterSets = false;

	for (const rawLine of lines) {
		const line = rawLine.trim();
		if (line.startsWith('m=')) {
			if (inVideo && payloadType !== null) break;
			inVideo = line.startsWith('m=video ');
			payloadType = null;
			trackControl = null;
			hasSpropParameterSets = false;
			continue;
		}
		if (!inVideo) continue;

		const rtpmap = /^a=rtpmap:(\d+)\s+H264\/90000\b/i.exec(line);
		if (rtpmap) {
			payloadType = Number.parseInt(rtpmap[1] ?? '', 10);
			continue;
		}
		if (line.startsWith('a=control:')) {
			trackControl = line.slice('a=control:'.length).trim();
			continue;
		}
		if (
			payloadType !== null &&
			new RegExp(`^a=fmtp:${payloadType}\\b.*sprop-parameter-sets=`, 'i').test(line)
		) {
			hasSpropParameterSets = true;
		}
	}

	if (payloadType === null) {
		throw new Error('SDP did not advertise an H264/90000 video track');
	}
	return {
		trackUrl: resolveControlUrl(trackControl ?? '*', baseUrl),
		payloadType,
		hasSpropParameterSets
	};
}

export function hasRtptimeInRtpInfo(rtpInfoHeader: string | undefined): boolean {
	if (!rtpInfoHeader) return false;
	return /\brtptime=\d+\b/i.test(rtpInfoHeader);
}

class RtspTcpReader {
	#buffer: Buffer = Buffer.alloc(0);
	#waiters: Array<() => void> = [];
	#ended = false;
	#error: Error | null = null;

	constructor(socket: Socket) {
		socket.on('data', (chunk: Buffer) => {
			if (this.#buffer.length + chunk.length > MAX_BUFFER_BYTES) {
				this.#error = new Error('RTSP stream exceeded bounded read buffer');
				socket.destroy();
			} else {
				this.#buffer = Buffer.concat([this.#buffer, chunk]);
			}
			this.#wake();
		});
		socket.on('error', (cause: Error) => {
			this.#error = cause;
			this.#wake();
		});
		socket.on('close', () => {
			this.#ended = true;
			this.#wake();
		});
	}

	#wake(): void {
		const pending = this.#waiters;
		this.#waiters = [];
		for (const resolve of pending) resolve();
	}

	async #waitForData(deadlineMs: number): Promise<void> {
		if (this.#error) throw this.#error;
		if (this.#ended) throw new Error('RTSP connection closed unexpectedly');
		const remaining = deadlineMs - Date.now();
		if (remaining <= 0) throw new Error('RTSP read timed out');
		await new Promise<void>((resolve, reject) => {
			const timer = setTimeout(() => {
				reject(new Error('RTSP read timed out'));
			}, remaining);
			this.#waiters.push(() => {
				clearTimeout(timer);
				resolve();
			});
		});
		if (this.#error) throw this.#error;
	}

	#consumeInterleavedFrames(): number {
		let consumed = 0;
		while (this.#buffer.length >= 4 && this.#buffer[0] === 0x24) {
			const frameLen = this.#buffer.readUInt16BE(2);
			if (this.#buffer.length < 4 + frameLen) break;
			this.#buffer = this.#buffer.subarray(4 + frameLen);
			consumed += 1;
		}
		return consumed;
	}

	async readResponse(deadlineMs: number): Promise<RtspResponse> {
		while (true) {
			this.#consumeInterleavedFrames();
			const headerEnd = this.#buffer.indexOf('\r\n\r\n');
			if (headerEnd !== -1 && this.#buffer[0] !== 0x24) {
				const headText = this.#buffer.subarray(0, headerEnd + 4).toString('utf8');
				const parsedHead = parseRtspResponse(headText);
				const contentLength = Number.parseInt(parsedHead.headers.get('content-length') ?? '0', 10);
				if (
					!Number.isFinite(contentLength) ||
					contentLength < 0 ||
					contentLength > MAX_BUFFER_BYTES
				) {
					throw new Error(`invalid RTSP Content-Length: ${contentLength}`);
				}
				const totalBytes = headerEnd + 4 + contentLength;
				if (this.#buffer.length >= totalBytes) {
					const fullMessage = this.#buffer.subarray(0, totalBytes).toString('utf8');
					this.#buffer = this.#buffer.subarray(totalBytes);
					return parseRtspResponse(fullMessage);
				}
			}
			await this.#waitForData(deadlineMs);
		}
	}

	async waitForVideoRtpPackets(
		expectedPayloadType: number,
		minPackets: number,
		deadlineMs: number
	): Promise<{ readonly videoPackets: number; readonly sawSpsOrIdr: boolean }> {
		let videoPackets = 0;
		let sawSpsOrIdr = false;
		while (videoPackets < minPackets) {
			let progressed = false;
			while (this.#buffer.length >= 4) {
				if (this.#buffer[0] === 0x24) {
					const channel = this.#buffer[1];
					const frameLen = this.#buffer.readUInt16BE(2);
					if (this.#buffer.length < 4 + frameLen) break;
					const payload = this.#buffer.subarray(4, 4 + frameLen);
					this.#buffer = this.#buffer.subarray(4 + frameLen);
					progressed = true;
					if (channel === 0 && payload.length >= 13) {
						const payloadType = payload[1]! & 0x7f;
						if (payloadType === expectedPayloadType) {
							videoPackets += 1;
							const csrcCount = payload[0]! & 0x0f;
							const rtpHeaderBytes = 12 + csrcCount * 4;
							if (payload.length > rtpHeaderBytes) {
								const nalType = payload[rtpHeaderBytes]! & 0x1f;
								if (nalType === 5 || nalType === 7 || nalType === 24 || nalType === 28) {
									sawSpsOrIdr = true;
								}
							}
						}
					}
					continue;
				}
				const nextInterleaved = this.#buffer.indexOf(0x24);
				if (nextInterleaved === -1) {
					this.#buffer = Buffer.alloc(0);
				} else {
					this.#buffer = this.#buffer.subarray(nextInterleaved);
				}
				progressed = true;
			}
			if (videoPackets >= minPackets) break;
			if (!progressed || this.#buffer.length < 4) {
				await this.#waitForData(deadlineMs);
			}
		}
		return { videoPackets, sawSpsOrIdr };
	}
}

async function probeOnce(
	camera: PublicDemoCamera,
	connectTimeoutMs: number,
	attemptTimeoutMs: number,
	minVideoPackets: number
): Promise<string> {
	const parsedUrl = new URL(camera.rtspUrl);
	const host = parsedUrl.hostname;
	const port = parsedUrl.port ? Number.parseInt(parsedUrl.port, 10) : 554;
	const deadlineMs = Date.now() + attemptTimeoutMs;

	const socket = await new Promise<Socket>((resolve, reject) => {
		const conn = createConnection({ host, port });
		const timer = setTimeout(() => {
			conn.destroy();
			reject(new Error(`TCP connect timed out after ${connectTimeoutMs}ms`));
		}, connectTimeoutMs);
		conn.once('connect', () => {
			clearTimeout(timer);
			resolve(conn);
		});
		conn.once('error', (cause: Error) => {
			clearTimeout(timer);
			conn.destroy();
			reject(cause);
		});
	});

	const reader = new RtspTcpReader(socket);
	let sessionId: string | null = null;
	let cseq = 1;

	const send = (method: string, uri: string, extraHeaders: string[] = []): void => {
		const lines = [
			`${method} ${uri} RTSP/1.0`,
			`CSeq: ${cseq++}`,
			'User-Agent: KeepPeek-CI-Camera-Check/1.0',
			...extraHeaders,
			'',
			''
		];
		socket.write(lines.join('\r\n'));
	};

	try {
		send('DESCRIBE', camera.rtspUrl, ['Accept: application/sdp']);
		const describe = await reader.readResponse(deadlineMs);
		if (describe.statusCode !== 200) {
			throw new Error(`DESCRIBE returned ${describe.statusLine}`);
		}
		const contentBase = describe.headers.get('content-base') ?? camera.rtspUrl;
		const track = parseSdpH264Track(describe.body, contentBase);
		const describeSession = (describe.headers.get('session') ?? '').split(';')[0]?.trim() || null;
		if (describeSession) {
			sessionId = describeSession;
		}

		const setupHeaders = ['Transport: RTP/AVP/TCP;unicast;interleaved=0-1'];
		if (sessionId) {
			setupHeaders.push(`Session: ${sessionId}`);
		}
		send('SETUP', track.trackUrl, setupHeaders);
		const setup = await reader.readResponse(deadlineMs);
		if (setup.statusCode !== 200) {
			throw new Error(`SETUP returned ${setup.statusLine}`);
		}
		const rawSession = setup.headers.get('session') ?? '';
		sessionId = rawSession.split(';')[0]?.trim() || sessionId;
		if (!sessionId) {
			throw new Error('SETUP response omitted Session header');
		}

		send('PLAY', contentBase, [`Session: ${sessionId}`, 'Range: npt=0.000-']);
		const play = await reader.readResponse(deadlineMs);
		if (play.statusCode !== 200) {
			throw new Error(`PLAY returned ${play.statusLine}`);
		}
		// KeepPeek's Retina RTSP client requires rtptime in PLAY RTP-Info.
		if (!hasRtptimeInRtpInfo(play.headers.get('rtp-info'))) {
			throw new Error('PLAY response omitted rtptime in RTP-Info (incompatible with Retina)');
		}

		const media = await reader.waitForVideoRtpPackets(
			track.payloadType,
			minVideoPackets,
			deadlineMs
		);
		const spsDetail = track.hasSpropParameterSets
			? 'sprop-parameter-sets'
			: media.sawSpsOrIdr
				? 'inline H.264 NALUs'
				: 'video packets';
		return `H264 PT=${track.payloadType}, ${media.videoPackets} RTP packets (${spsDetail})`;
	} finally {
		if (sessionId && !socket.destroyed) {
			try {
				send('TEARDOWN', camera.rtspUrl, [`Session: ${sessionId}`]);
				await new Promise<void>((resolveClose) => {
					const timer = setTimeout(() => {
						socket.destroy();
						resolveClose();
					}, 150);
					socket.once('close', () => {
						clearTimeout(timer);
						resolveClose();
					});
					socket.end();
				});
			} catch {
				socket.destroy();
			}
		} else {
			socket.destroy();
		}
	}
}

export async function probePublicDemoCamera(
	camera: PublicDemoCamera,
	options: ProbeOptions = {}
): Promise<DemoCameraCheckResult> {
	const connectTimeoutMs = options.connectTimeoutMs ?? DEFAULT_CONNECT_TIMEOUT_MS;
	const attemptTimeoutMs = options.attemptTimeoutMs ?? DEFAULT_ATTEMPT_TIMEOUT_MS;
	const minVideoPackets = options.minVideoPackets ?? DEFAULT_MIN_VIDEO_PACKETS;
	const maxAttempts = Math.max(1, options.maxAttempts ?? DEFAULT_MAX_ATTEMPTS);
	const retryDelayMs = options.retryDelayMs ?? DEFAULT_RETRY_DELAY_MS;

	const startedAt = Date.now();
	let lastError = 'Unknown failure';

	for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
		try {
			const detail = await probeOnce(camera, connectTimeoutMs, attemptTimeoutMs, minVideoPackets);
			return {
				camera,
				ok: true,
				elapsedMs: Date.now() - startedAt,
				attempts: attempt,
				detail
			};
		} catch (cause) {
			lastError = cause instanceof Error ? cause.message : String(cause);
			if (attempt < maxAttempts) {
				await new Promise((resolve) => setTimeout(resolve, retryDelayMs));
			}
		}
	}

	return {
		camera,
		ok: false,
		elapsedMs: Date.now() - startedAt,
		attempts: maxAttempts,
		detail: lastError
	};
}

export function formatUnavailableReport(results: readonly DemoCameraCheckResult[]): {
	readonly summaryMarkdown: string;
	readonly failureMessage: string | null;
} {
	const failed = results.filter((result) => !result.ok);
	const rows = results.map((result) => {
		const status = result.ok ? 'PASS' : 'FAIL (remove)';
		return `| ${result.camera.name} | \`${result.camera.ip}\` | \`${result.camera.rtspUrl}\` | ${status} | ${result.elapsedMs}ms | ${result.detail.replaceAll('|', '\\|')} |`;
	});
	const summaryLines = [
		'## Public Demo Camera Source Check',
		'',
		'| Camera | IP | RTSP URL | Status | Time | Detail |',
		'| --- | --- | --- | --- | --- | --- |',
		...rows,
		''
	];

	if (failed.length === 0) {
		summaryLines.push(`All ${results.length} public demo camera sources are available.`);
		return {
			summaryMarkdown: `${summaryLines.join('\n')}\n`,
			failureMessage: null
		};
	}

	const namesToRemove = failed
		.map(
			(entry) =>
				`- ${entry.camera.name} (${entry.camera.ip} · ${entry.camera.rtspUrl}): ${entry.detail}`
		)
		.join('\n');
	const failureMessage = [
		`${failed.length} of ${results.length} public demo camera source(s) are unavailable and should be removed from ${DEMO_CAMERA_SOURCE_PATH}:`,
		namesToRemove
	].join('\n');

	summaryLines.push(
		`> **Action required:** ${failed.length} public demo camera source(s) are unavailable and should be removed from \`${DEMO_CAMERA_SOURCE_PATH}\`.`,
		''
	);

	return {
		summaryMarkdown: `${summaryLines.join('\n')}\n`,
		failureMessage
	};
}

async function main(): Promise<void> {
	console.log(`Checking ${PUBLIC_DEMO_CAMERAS.length} public demo camera sources…`);
	const results = await Promise.all(
		PUBLIC_DEMO_CAMERAS.map((camera) => probePublicDemoCamera(camera))
	);

	for (const result of results) {
		const tag = result.ok ? 'PASS' : 'FAIL';
		console.log(
			`[${tag}] ${result.camera.name} (${result.camera.ip}) in ${result.elapsedMs}ms (attempts: ${result.attempts}) — ${result.detail}`
		);
	}

	const report = formatUnavailableReport(results);
	const summaryPath = process.env.GITHUB_STEP_SUMMARY;
	if (summaryPath) {
		appendFileSync(summaryPath, report.summaryMarkdown, 'utf8');
	}

	const failed = results.filter((result) => !result.ok);
	if (failed.length > 0) {
		for (const entry of failed) {
			console.error(
				`::error file=${DEMO_CAMERA_SOURCE_PATH}::Public demo camera source "${entry.camera.name}" (${entry.camera.ip}, ${entry.camera.rtspUrl}) is unavailable (${entry.detail}) and should be removed from ${DEMO_CAMERA_SOURCE_PATH}.`
			);
		}
		console.error('');
		console.error(report.failureMessage);
		process.exit(1);
	}

	console.log(`All ${results.length} public demo camera sources are healthy.`);
}

if (import.meta.main) {
	void main();
}
