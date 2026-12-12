import { afterEach, describe, expect, it, vi } from 'vitest';
import { createSession, probeServerOrigin } from './api';

afterEach(() => {
	vi.unstubAllGlobals();
});

describe('KeepPeek API client', () => {
	it('sends an in-memory bearer without reflecting response bodies into errors', async () => {
		vi.stubGlobal('window', { CompressionStream, location: { origin: 'http://localhost' } });
		const accessKey = '550e8400-e29b-41d4-a716-446655440000';
		const fetchMock = vi.fn(async () => new Response(accessKey, { status: 401 }));
		vi.stubGlobal('fetch', fetchMock);

		const failure = await createSession({ type: 'offer', sdp: 'v=0' }, accessKey).catch(
			(error: unknown) => error
		);

		expect(fetchMock).toHaveBeenCalledWith(
			'/create',
			expect.objectContaining({
				method: 'POST',
				headers: expect.objectContaining({ Authorization: `Bearer ${accessKey}` })
			})
		);
		expect(String(failure)).not.toContain(accessKey);
	});

	it('checks session readiness at a changed server origin without requiring CORS', async () => {
		const fetchMock = vi.fn(async () => new Response(null, { status: 200 }));
		vi.stubGlobal('window', { location: { origin: 'http://127.0.0.1:4174' } });
		vi.stubGlobal('fetch', fetchMock);

		await expect(probeServerOrigin('http://127.0.0.1:3200')).resolves.toBeUndefined();

		expect(fetchMock).toHaveBeenCalledWith(new URL('http://127.0.0.1:3200/auth/session'), {
			mode: 'no-cors'
		});
	});
});

describe('privacy signaling continuity', () => {
	it.each([true, false])(
		'requires the actual previous-session acknowledgement (echoed %s)',
		async (echoed) => {
			vi.stubGlobal('window', { CompressionStream, location: { origin: 'http://localhost' } });
			const fetchMock = vi
				.fn()
				.mockResolvedValueOnce(
					Response.json(
						{ session_id: '18', answer: { type: 'answer', sdp: 'v=0' } },
						{
							status: 201,
							headers: echoed ? { 'X-KeepPeek-Previous-Session': '17' } : {}
						}
					)
				)
				.mockResolvedValueOnce(new Response(null, { status: 204 }));
			vi.stubGlobal('fetch', fetchMock);
			const resume = createSession({ type: 'offer', sdp: 'v=0' }, 'current-credential', '17');
			if (echoed) await expect(resume).resolves.toMatchObject({ session_id: '18' });
			else await expect(resume).rejects.toMatchObject({ status: 409 });
			const [url, init] = fetchMock.mock.calls[0];
			expect(url).toBe('/create');
			expect(new Headers(init.headers).get('X-KeepPeek-Previous-Session')).toBe('17');
			expect(fetchMock.mock.calls.map(([url]) => url)).toEqual(
				echoed ? ['/create'] : ['/create', '/delete']
			);
		}
	);
});
