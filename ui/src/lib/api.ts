import type { CreateRequest, CreateResponse, RestoreRecord } from './types';
import type { BrowserCredential } from './external-authentication.svelte';

export type HttpCredential = string | BrowserCredential | null | undefined;

export class ApiRequestError extends Error {
	constructor(
		readonly status: number,
		message: string
	) {
		super(message);
		this.name = 'ApiRequestError';
	}
}

function authenticatedHeaders(
	accessKey: HttpCredential,
	headers: Record<string, string>,
	mutating = false
): Record<string, string> {
	if (accessKey && typeof accessKey !== 'string') {
		return mutating ? { ...headers, 'X-KeepPeek-CSRF': accessKey.csrfToken } : headers;
	}
	return accessKey ? { ...headers, Authorization: `Bearer ${accessKey}` } : headers;
}

function cookieOptions(credential: HttpCredential): RequestInit {
	return credential && typeof credential !== 'string'
		? { credentials: 'same-origin', redirect: 'error' }
		: {};
}

async function postEmpty(
	path: string,
	body?: unknown,
	accessKey?: HttpCredential,
	keepalive = false
): Promise<void> {
	const res = await fetch(
		path,
		body === undefined
			? {
					...cookieOptions(accessKey),
					method: 'POST',
					headers: authenticatedHeaders(accessKey, {}, true),
					keepalive
				}
			: {
					...cookieOptions(accessKey),
					method: 'POST',
					headers: authenticatedHeaders(
						accessKey,
						{
							'Content-Type': 'application/json',
							Prefer: 'return=representation'
						},
						true
					),
					body: JSON.stringify(body),
					keepalive
				}
	);
	if (!res.ok) throw new ApiRequestError(res.status, res.statusText);
	await res.text();
}

export async function probeServerOrigin(origin: string): Promise<void> {
	const url = new URL('/auth/session', origin);
	const crossOrigin = url.origin !== window.location.origin;
	const response = await fetch(url, crossOrigin ? { mode: 'no-cors' } : { cache: 'no-store' });
	if (!crossOrigin && !response.ok) throw new Error(`${response.status} ${response.statusText}`);
}

export async function createSession(
	offer: RTCSessionDescriptionInit,
	accessKey?: HttpCredential,
	previousSession?: string
): Promise<CreateResponse> {
	const request: CreateRequest = { offer: { type: offer.type as string, sdp: offer.sdp! } };
	const requestString = JSON.stringify(request);

	let body: ArrayBuffer | Uint8Array;
	if (typeof CompressionStream !== 'undefined') {
		const stream = new Blob([requestString])
			.stream()
			.pipeThrough(
				new /* eslint-disable-next-line @typescript-eslint/no-explicit-any */ (
					window as any
				).CompressionStream('gzip')
			);
		body = await new Response(stream).arrayBuffer();
	} else {
		throw new Error('CompressionStream not supported in this environment');
	}

	const res = await fetch('/create', {
		...cookieOptions(accessKey),
		method: 'POST',
		headers: authenticatedHeaders(
			accessKey,
			{
				'Content-Type': 'application/json',
				'Content-Encoding': 'gzip',
				...(previousSession ? { 'X-KeepPeek-Previous-Session': previousSession } : {})
			},
			true
		),
		body
	});

	if (!res.ok) {
		throw new ApiRequestError(res.status, res.statusText);
	}

	const session: CreateResponse = await res.json();
	if (previousSession && res.headers.get('X-KeepPeek-Previous-Session') !== previousSession) {
		await deleteSession(session.session_id, accessKey).catch(() => undefined);
		throw new ApiRequestError(409, 'The server did not confirm the previous session.');
	}
	return session;
}

export function deleteSession(
	sessionId: string,
	accessKey?: HttpCredential,
	options: { keepalive?: boolean } = {}
): Promise<void> {
	return postEmpty('/delete', { session_id: sessionId }, accessKey, options.keepalive);
}

export async function applyCookieConfigurationArchive(
	file: File,
	credential: BrowserCredential,
	signal?: AbortSignal
) {
	if (file.size === 0) throw new ApiRequestError(400, 'The configuration ZIP is empty.');
	if (file.size > 1024 * 1024 * 1024) {
		throw new ApiRequestError(413, 'The configuration ZIP exceeds the 1 GiB limit.');
	}
	const response = await fetch('/config/apply', {
		method: 'POST',
		credentials: 'same-origin',
		redirect: 'error',
		cache: 'no-store',
		headers: authenticatedHeaders(
			credential,
			{ 'Content-Type': 'application/zip', Accept: 'application/json' },
			true
		),
		body: file,
		...(signal ? { signal } : {})
	});
	if (!response.ok) throw new ApiRequestError(response.status, response.statusText);
	const result = JSON.parse(await response.text()) as RestoreRecord;
	if (result.state !== 'RESTORE_STATE_AWAITING_RESTART') {
		throw new ApiRequestError(502, 'Configuration apply did not return a staged restore.');
	}
	return result;
}
