import type { CardConfig } from './config';

type ConnectionConfig = Pick<CardConfig, 'endpoint' | 'token'>;
export type ServerVersionInfo = {
	serverVersion?: string;
	protocolVersion?: number;
	minProtocolVersion?: number;
};
type DirectSessionResponse = {
	session_id: string;
	answer: { type: 'answer'; sdp: string };
	serverInfo?: ServerVersionInfo;
};
export const requestTimeoutMs = 10_000;
export const cardProtocolVersion = 1;
export const cardVersion: string = import.meta.env.VITE_KEEPPEEK_CARD_VERSION ?? 'development';

export type VersionCompatibility = {
	status: 'compatible' | 'notice' | 'incompatible';
	message: string | null;
};

function parseSemver(raw: string | undefined): { major: number; minor: number } | null {
	if (!raw) return null;
	const match = /^v?(\d+)\.(\d+)\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.exec(raw.trim());
	if (!match) return null;
	return { major: Number(match[1]), minor: Number(match[2]) };
}

function parsePositiveInt(raw: string | null | undefined): number | undefined {
	if (!raw) return undefined;
	const trimmed = raw.trim();
	if (!/^\d+$/.test(trimmed)) return undefined;
	const value = Number(trimmed);
	return Number.isSafeInteger(value) && value > 0 ? value : undefined;
}

export function evaluateVersionCompatibility(
	localCardVersion: string,
	serverInfo?: ServerVersionInfo | null
): VersionCompatibility {
	if (!serverInfo) return { status: 'compatible', message: null };
	const serverProtocol = serverInfo.protocolVersion;
	const minProtocol = serverInfo.minProtocolVersion ?? serverProtocol;
	if (
		serverProtocol !== undefined &&
		minProtocol !== undefined &&
		(cardProtocolVersion < minProtocol || cardProtocolVersion > serverProtocol)
	) {
		const range =
			minProtocol === serverProtocol ? `v${serverProtocol}` : `v${minProtocol}–v${serverProtocol}`;
		const serverTag = serverInfo.serverVersion ? ` v${serverInfo.serverVersion}` : '';
		return {
			status: 'incompatible',
			message: `KeepPeek Card v${localCardVersion} (protocol v${cardProtocolVersion}) is incompatible with KeepPeek server${serverTag} (protocol ${range}). Update KeepPeek or select a matching card version in Home Assistant.`
		};
	}

	const cardSemver = parseSemver(localCardVersion);
	const serverSemver = parseSemver(serverInfo.serverVersion);
	if (!cardSemver || !serverSemver) return { status: 'compatible', message: null };

	if (cardSemver.major >= 1 || serverSemver.major >= 1) {
		if (cardSemver.major !== serverSemver.major) {
			return {
				status: 'incompatible',
				message: `KeepPeek Card v${localCardVersion} requires a KeepPeek v${cardSemver.major}.x server (detected v${serverInfo.serverVersion}). Update KeepPeek or select a matching card version in Home Assistant.`
			};
		}
		return { status: 'compatible', message: null };
	}

	// Pre-1.0 relaxed mode: matching 0.minor is silent; different 0.minor shows a non-blocking notice.
	if (cardSemver.minor !== serverSemver.minor) {
		return {
			status: 'notice',
			message: `KeepPeek Card v${localCardVersion} and KeepPeek server v${serverInfo.serverVersion} differ in pre-1.0 minor version; newer card features may require matching updates.`
		};
	}
	return { status: 'compatible', message: null };
}

export class CardConnectionError extends Error {
	constructor(
		readonly kind: 'authentication' | 'network' | 'protocol' | 'version',
		message: string
	) {
		super(message);
		this.name = 'CardConnectionError';
	}
}

export function connectionError(error: unknown): CardConnectionError {
	if (error instanceof CardConnectionError) return error;
	const origin = globalThis.location?.origin ?? 'your Home Assistant origin';
	return new CardConnectionError(
		'network',
		`Cannot connect. Check the endpoint, TLS certificate, browser Local Network Access permission, and direct_card.allowed_origins for ${origin}.`
	);
}

function readServerInfoHeaders(headers?: Headers): ServerVersionInfo | undefined {
	if (!headers || typeof headers.get !== 'function') return undefined;
	const serverVersion = headers.get('X-KeepPeek-Server-Version')?.trim() || undefined;
	const protocolVersion = parsePositiveInt(headers.get('X-KeepPeek-Protocol-Version'));
	const minProtocolVersion = parsePositiveInt(headers.get('X-KeepPeek-Min-Protocol-Version'));
	if (!serverVersion && protocolVersion === undefined && minProtocolVersion === undefined) {
		return undefined;
	}
	return { serverVersion, protocolVersion, minProtocolVersion };
}

async function versionMismatchError(response: Response): Promise<CardConnectionError> {
	const headerInfo = readServerInfoHeaders(response.headers);
	let bodyInfo: ServerVersionInfo | undefined;
	try {
		const raw = (await readResponse(response)) as {
			server_version?: unknown;
			protocol_version?: unknown;
			min_protocol_version?: unknown;
		} | null;
		if (raw && typeof raw === 'object') {
			bodyInfo = {
				serverVersion: typeof raw.server_version === 'string' ? raw.server_version : undefined,
				protocolVersion:
					typeof raw.protocol_version === 'number' && Number.isInteger(raw.protocol_version)
						? raw.protocol_version
						: undefined,
				minProtocolVersion:
					typeof raw.min_protocol_version === 'number' && Number.isInteger(raw.min_protocol_version)
						? raw.min_protocol_version
						: undefined
			};
		}
	} catch {
		// Fall back to headers or generic version error message
	}
	const info: ServerVersionInfo = {
		serverVersion: bodyInfo?.serverVersion ?? headerInfo?.serverVersion,
		protocolVersion: bodyInfo?.protocolVersion ?? headerInfo?.protocolVersion,
		minProtocolVersion: bodyInfo?.minProtocolVersion ?? headerInfo?.minProtocolVersion
	};
	const serverTag = info.serverVersion ? ` v${info.serverVersion}` : '';
	const minProto = info.minProtocolVersion ?? info.protocolVersion;
	const maxProto = info.protocolVersion;
	const protoRange =
		minProto !== undefined && maxProto !== undefined
			? minProto === maxProto
				? ` (protocol v${maxProto})`
				: ` (protocol v${minProto}–v${maxProto})`
			: '';
	return new CardConnectionError(
		'version',
		`KeepPeek Card v${cardVersion} (protocol v${cardProtocolVersion}) is incompatible with KeepPeek server${serverTag}${protoRange}. Update KeepPeek or select a matching card version in Home Assistant.`
	);
}

async function post(
	config: ConnectionConfig,
	path: string,
	options: RequestInit
): Promise<Response> {
	try {
		const response = await fetch(`${config.endpoint}/${path}`, {
			...options,
			method: 'POST',
			mode: 'cors',
			credentials: 'omit',
			redirect: 'error',
			cache: 'no-store',
			referrerPolicy: 'no-referrer',
			signal: AbortSignal.timeout(requestTimeoutMs),
			headers: {
				'Content-Type': 'application/json',
				Authorization: `Bearer ${config.token}`,
				...options.headers
			}
		});
		if (response.status === 401 || response.status === 403) {
			await response.body?.cancel();
			throw new CardConnectionError(
				'authentication',
				'Access denied. Check or replace the card access key.'
			);
		}
		if (response.status === 426) {
			throw await versionMismatchError(response);
		}
		if (!response.ok && !(path === 'delete' && response.status === 404)) {
			await response.body?.cancel();
			throw new CardConnectionError(
				'protocol',
				'KeepPeek rejected the session request. Check the endpoint and card/server versions.'
			);
		}
		return response;
	} catch (error) {
		throw connectionError(error);
	}
}

function invalidResponse(): CardConnectionError {
	return new CardConnectionError(
		'protocol',
		'KeepPeek returned an invalid or oversized session response.'
	);
}

async function readResponse(response: Response): Promise<unknown> {
	if (!response.body) throw invalidResponse();
	const reader = response.body.getReader();
	const decoder = new TextDecoder();
	let bytes = 0;
	let text = '';
	try {
		for (let count = 0; count < 4096; count += 1) {
			const chunk = await reader.read();
			if (chunk.done) return JSON.parse(text + decoder.decode());
			bytes += chunk.value.byteLength;
			if (bytes > 1_048_576) break;
			text += decoder.decode(chunk.value, { stream: true });
		}
		await reader.cancel();
		throw invalidResponse();
	} catch {
		throw invalidResponse();
	} finally {
		reader.releaseLock();
	}
}

export async function createDirectSession(
	config: ConnectionConfig,
	offer: RTCSessionDescriptionInit
): Promise<DirectSessionResponse> {
	if (typeof CompressionStream === 'undefined') {
		throw new CardConnectionError(
			'protocol',
			'This browser needs CompressionStream support. Update the browser.'
		);
	}
	if (offer.type !== 'offer' || !offer.sdp || offer.sdp.length > 262_144) throw invalidResponse();
	const compressed = new Blob([JSON.stringify({ offer })])
		.stream()
		.pipeThrough(new CompressionStream('gzip'));
	const payload = await new Response(compressed).arrayBuffer();
	let response: Response;
	try {
		response = await post(config, 'create', {
			headers: {
				'Content-Encoding': 'gzip',
				'X-KeepPeek-Protocol-Version': String(cardProtocolVersion),
				'X-KeepPeek-Card-Version': cardVersion
			},
			body: payload
		});
	} catch (error) {
		// Pre-1.0 compatibility: older KeepPeek servers do not whitelist X-KeepPeek-Protocol-Version
		// in CORS preflight. Retry once without custom version headers before failing.
		if (error instanceof CardConnectionError && error.kind === 'network') {
			response = await post(config, 'create', {
				headers: { 'Content-Encoding': 'gzip' },
				body: payload
			});
		} else {
			throw error;
		}
	}
	const serverInfo = readServerInfoHeaders(response.headers);
	const value = (await readResponse(response)) as Partial<DirectSessionResponse> | null;
	if (
		!value ||
		typeof value.session_id !== 'string' ||
		!value.session_id ||
		value.session_id.length > 160
	) {
		throw invalidResponse();
	}
	if (
		value.answer?.type !== 'answer' ||
		typeof value.answer.sdp !== 'string' ||
		!value.answer.sdp
	) {
		await deleteDirectSession(config, value.session_id);
		throw invalidResponse();
	}
	return { session_id: value.session_id, answer: value.answer, serverInfo };
}

export async function deleteDirectSession(
	config: ConnectionConfig,
	sessionId: string
): Promise<void> {
	const response = await post(config, 'delete', {
		body: JSON.stringify({ session_id: sessionId }),
		keepalive: true
	});
	await response.body?.cancel();
}
