import { afterEach, describe, expect, it, vi } from 'vitest';
import {
	CardConnectionError,
	cardProtocolVersion,
	createDirectSession,
	evaluateVersionCompatibility
} from './direct-http';

const config = { endpoint: 'https://keeppeek.example.net', token: 'test-token' };
const offer: RTCSessionDescriptionInit = {
	type: 'offer',
	sdp: 'v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n'
};

function jsonResponse(
	status: number,
	body: Record<string, unknown>,
	headers: Record<string, string> = {}
): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { 'Content-Type': 'application/json', ...headers }
	});
}

afterEach(() => {
	vi.restoreAllMocks();
});

describe('Home Assistant card API version safeguards', () => {
	it('evaluates pre-1.0 compatibility permissively while warning on minor drift and blocking major/protocol mismatches', () => {
		expect(
			evaluateVersionCompatibility('0.1.2', { serverVersion: '0.1.0', protocolVersion: 1 })
		).toEqual({
			status: 'compatible',
			message: null
		});

		const preMinorDrift = evaluateVersionCompatibility('0.2.0', {
			serverVersion: '0.1.0',
			protocolVersion: 1,
			minProtocolVersion: 1
		});
		expect(preMinorDrift.status).toBe('notice');
		expect(preMinorDrift.message).toContain('0.2.0');
		expect(preMinorDrift.message).toContain('0.1.0');

		expect(
			evaluateVersionCompatibility('1.3.0', { serverVersion: '1.1.0', protocolVersion: 1 })
		).toEqual({
			status: 'compatible',
			message: null
		});

		const majorMismatch = evaluateVersionCompatibility('2.0.0', {
			serverVersion: '1.4.0',
			protocolVersion: 1
		});
		expect(majorMismatch.status).toBe('incompatible');
		expect(majorMismatch.message).toContain('v2.x');

		const protocolMismatch = evaluateVersionCompatibility('0.1.0', {
			serverVersion: '0.5.0',
			protocolVersion: 2,
			minProtocolVersion: 2
		});
		expect(protocolMismatch.status).toBe('incompatible');
		expect(protocolMismatch.message).toContain('protocol v2');
	});

	it('sends protocol/card version headers on POST /create and reads server version response headers', async () => {
		const fetchMock = vi.spyOn(globalThis, 'fetch').mockResolvedValue(
			jsonResponse(
				201,
				{ session_id: 'sess-1', answer: { type: 'answer', sdp: 'v=0\r\n' } },
				{
					'X-KeepPeek-Server-Version': '0.1.0',
					'X-KeepPeek-Protocol-Version': '1',
					'X-KeepPeek-Min-Protocol-Version': '1'
				}
			)
		);

		const result = await createDirectSession(config, offer);
		expect(fetchMock).toHaveBeenCalledTimes(1);
		const headers = fetchMock.mock.calls[0]?.[1]?.headers as Record<string, string>;
		expect(headers['X-KeepPeek-Protocol-Version']).toBe(String(cardProtocolVersion));
		expect(headers['X-KeepPeek-Card-Version']).toBeTruthy();
		expect(result.serverInfo).toEqual({
			serverVersion: '0.1.0',
			protocolVersion: 1,
			minProtocolVersion: 1
		});
	});

	it('falls back once without custom version headers for pre-1.0 servers lacking CORS allow-headers', async () => {
		const fetchMock = vi
			.spyOn(globalThis, 'fetch')
			.mockRejectedValueOnce(new TypeError('Failed to fetch'))
			.mockResolvedValueOnce(
				jsonResponse(201, { session_id: 'sess-legacy', answer: { type: 'answer', sdp: 'v=0\r\n' } })
			);

		const result = await createDirectSession(config, offer);
		expect(fetchMock).toHaveBeenCalledTimes(2);
		const retryHeaders = fetchMock.mock.calls[1]?.[1]?.headers as Record<string, string>;
		expect(retryHeaders['X-KeepPeek-Protocol-Version']).toBeUndefined();
		expect(retryHeaders['X-KeepPeek-Card-Version']).toBeUndefined();
		expect(result.session_id).toBe('sess-legacy');
	});

	it('maps HTTP 426 Upgrade Required to a terminal version CardConnectionError without retrying', async () => {
		const fetchMock = vi.spyOn(globalThis, 'fetch').mockResolvedValue(
			jsonResponse(
				426,
				{
					error: 'protocol_version_mismatch',
					server_version: '0.3.0',
					protocol_version: 2,
					min_protocol_version: 2
				},
				{
					'X-KeepPeek-Server-Version': '0.3.0',
					'X-KeepPeek-Protocol-Version': '2',
					'X-KeepPeek-Min-Protocol-Version': '2'
				}
			)
		);

		await expect(createDirectSession(config, offer)).rejects.toSatisfy(
			(error: unknown) =>
				error instanceof CardConnectionError &&
				error.kind === 'version' &&
				error.message.includes('0.3.0') &&
				error.message.includes('protocol v2')
		);
		expect(fetchMock).toHaveBeenCalledTimes(1);
	});
});
