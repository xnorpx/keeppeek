import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { tick } from 'svelte';
import { render } from 'vitest-browser-svelte';
import type { GuestHandoff } from '$lib/guest-api';
import '../../app.css';
import Share from './+page.svelte';

const guestSessionHintKey = 'keeppeek.guest-session-hint';
const session = '76c391c5-4a31-4d58-8510-59c62fa0cf29';
const otherSession = '08a105c4-7ce8-48b8-83d0-8085c0ddc92e';
const ready = {
	status: 'ready',
	session_id: session,
	display_name: 'Front step visit',
	start_ms: 1_000,
	end_ms: 61_000,
	expires_at_ms: Date.now() + 5_000_000,
	can_stream: true,
	can_download: false,
	bytes: 24_600_000,
	has_gaps: false
};

function handoff(value: GuestHandoff) {
	Object.defineProperty(window, '__keeppeekTakeGuestToken', {
		configurable: true,
		value: () => value
	});
}

function seedGuestHint(expiresAtMs = Date.now() + 60_000) {
	window.localStorage.setItem(guestSessionHintKey, String(expiresAtMs));
}

afterEach(() => {
	vi.useRealTimers();
	vi.unstubAllGlobals();
	delete window.__keeppeekTakeGuestToken;
	window.localStorage.removeItem(guestSessionHintKey);
});

describe('Isolated shared evidence page', () => {
	it('denies an invalid fragment without ever resuming an existing guest cookie', async () => {
		handoff({ kind: 'invalid' });
		const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) => Response.json(ready));
		vi.stubGlobal('fetch', fetchMock);
		await render(Share);
		await expect
			.element(page.getByRole('heading', { name: 'This link is unavailable.' }))
			.toBeVisible();
		expect(fetchMock).not.toHaveBeenCalled();
		expect(document.querySelector('video')).toBeNull();
		expect(window.__keeppeekTakeGuestToken).toBeUndefined();
	});

	it('uses only the bound guest media and hides a forbidden download', async () => {
		handoff({ kind: 'token', token: 'A'.repeat(43) });
		const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) => Response.json(ready));
		vi.stubGlobal('fetch', fetchMock);
		await render(Share);
		await expect.element(page.getByRole('heading', { name: 'Front step visit' })).toBeVisible();
		expect(document.querySelector('video')?.getAttribute('src')).toBe(
			`/guest/media?session=${session}`
		);
		expect(document.querySelector('nav')).toBeNull();
		await expect.element(page.getByRole('link', { name: 'Download MP4' })).not.toBeInTheDocument();
		expect(fetchMock.mock.calls.every(([url]) => url === '/guest/session')).toBe(true);
	});

	it('renders unavailable without querying GET /guest/session when no token or guest hint is present', async () => {
		handoff({ kind: 'none' });
		const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) => Response.json(ready));
		vi.stubGlobal('fetch', fetchMock);
		await render(Share);
		await expect
			.element(page.getByRole('heading', { name: 'This link is unavailable.' }))
			.toBeVisible();
		expect(fetchMock).not.toHaveBeenCalled();
	});

	it('renders permitted download-only evidence without opening a stream', async () => {
		handoff({ kind: 'none' });
		seedGuestHint();
		vi.stubGlobal(
			'fetch',
			vi.fn(async (_url: string, _init?: RequestInit) =>
				Response.json({ ...ready, can_stream: false, can_download: true })
			)
		);
		await render(Share);
		await expect
			.element(page.getByRole('link', { name: 'Download MP4' }))
			.toHaveAttribute('href', `/guest/download?session=${session}`);
		expect(document.querySelector('video')).toBeNull();
	});

	it('tears down media when polling discovers another tab changed the cookie session', async () => {
		vi.useFakeTimers();
		handoff({ kind: 'none' });
		seedGuestHint();
		let requests = 0;
		vi.stubGlobal(
			'fetch',
			vi.fn(async (_url: string, _init?: RequestInit) =>
				Response.json(
					++requests === 1
						? ready
						: {
								...ready,
								session_id: otherSession,
								display_name: 'Other evidence'
							}
				)
			)
		);
		await render(Share);
		await vi.waitFor(() => expect(document.querySelector('video')).not.toBeNull());
		await vi.advanceTimersByTimeAsync(1_000);
		vi.useRealTimers();
		await expect
			.element(page.getByRole('heading', { name: 'This link is unavailable.' }))
			.toBeVisible();
		expect(document.querySelector('video')).toBeNull();
		await expect.element(page.getByText('Other evidence')).not.toBeInTheDocument();
	});

	it('rejects a late exchange after Close instead of reopening the review', async () => {
		handoff({ kind: 'token', token: 'A'.repeat(43) });
		const pending = Promise.withResolvers<Response>();
		vi.stubGlobal(
			'fetch',
			vi.fn(() => pending.promise)
		);
		await render(Share);
		await page.getByRole('button', { name: 'Close review', exact: true }).click();
		pending.resolve(Response.json(ready));
		await pending.promise;
		await tick();
		await expect.element(page.getByRole('heading', { name: 'Review closed.' })).toBeVisible();
		expect(document.querySelector('video')).toBeNull();
	});

	it('clears old media for a later invalid fragment without falling back to its cookie', async () => {
		handoff({ kind: 'none' });
		seedGuestHint();
		const fetchMock = vi.fn(async (_url: string, _init?: RequestInit) => Response.json(ready));
		vi.stubGlobal('fetch', fetchMock);
		await render(Share);
		await expect.element(page.getByRole('heading', { name: 'Front step visit' })).toBeVisible();
		handoff({ kind: 'invalid' });
		window.dispatchEvent(new Event('keeppeek-guest-handoff'));
		await expect
			.element(page.getByRole('heading', { name: 'This link is unavailable.' }))
			.toBeVisible();
		expect(document.querySelector('video')).toBeNull();
		expect(fetchMock).toHaveBeenCalledOnce();
	});

	it('renders an informative unavailable notice when guest sharing returns 503', async () => {
		handoff({ kind: 'none' });
		seedGuestHint();
		vi.stubGlobal(
			'fetch',
			vi.fn(
				async () =>
					new Response(JSON.stringify({ code: 503, message: 'guest review is unavailable' }), {
						status: 503
					})
			)
		);
		await render(Share);
		await expect
			.element(page.getByRole('heading', { name: 'Guest review is unavailable.' }))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Try again' })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Return to KeepPeek sign-in' }))
			.toBeVisible();
	});

	it('flags query-parameter share URLs as invalid without querying the server', async () => {
		handoff({ kind: 'none' });
		window.history.replaceState(null, '', '/share?token=invalid-test-token');
		const fetchMock = vi.fn();
		vi.stubGlobal('fetch', fetchMock);
		try {
			await render(Share);
			await expect
				.element(page.getByRole('heading', { name: 'This link is unavailable.' }))
				.toBeVisible();
			expect(fetchMock).not.toHaveBeenCalled();
		} finally {
			window.history.replaceState(null, '', '/share');
		}
	});

	it('rejects query parameters even when a valid fragment handoff token is present', async () => {
		handoff({ kind: 'token', token: 'A'.repeat(43) });
		window.history.replaceState(null, '', `/share?token=leak#${'A'.repeat(43)}`);
		const fetchMock = vi.fn();
		vi.stubGlobal('fetch', fetchMock);
		try {
			await render(Share);
			await expect
				.element(page.getByRole('heading', { name: 'This link is unavailable.' }))
				.toBeVisible();
			expect(fetchMock).not.toHaveBeenCalled();
		} finally {
			window.history.replaceState(null, '', '/share');
		}
	});

	it('retries GET /guest/session when Try again is clicked after 503 with one-shot handoff', async () => {
		seedGuestHint();
		let calls = 0;
		Object.defineProperty(window, '__keeppeekTakeGuestToken', {
			configurable: true,
			value: () => (++calls === 1 ? { kind: 'none' } : { kind: 'invalid' })
		});
		const fetchMock = vi
			.fn<(url: string, init?: RequestInit) => Promise<Response>>()
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ code: 503, message: 'guest review is unavailable' }), {
					status: 503
				})
			)
			.mockResolvedValueOnce(Response.json(ready));
		vi.stubGlobal('fetch', fetchMock);

		await render(Share);
		await expect
			.element(page.getByRole('heading', { name: 'Guest review is unavailable.' }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Try again', exact: true }).click();
		await expect.element(page.getByRole('heading', { name: 'Front step visit' })).toBeVisible();
		expect(fetchMock).toHaveBeenCalledTimes(2);
		expect(fetchMock.mock.calls.every(([url]) => url === '/guest/session')).toBe(true);
	});

	it('ignores operator keeppeek-display-timezone localStorage preferences and always renders explicit UTC timestamps', async () => {
		window.localStorage.setItem('keeppeek-display-timezone', 'browser');
		try {
			handoff({ kind: 'token', token: 'A'.repeat(43) });
			const fixedReady = {
				...ready,
				start_ms: Date.parse('2026-08-18T22:11:48Z'),
				end_ms: Date.parse('2026-08-18T22:12:48Z'),
				expires_at_ms: Date.parse('2026-08-19T18:00:00Z')
			};
			vi.stubGlobal(
				'fetch',
				vi.fn(async (_url: string, _init?: RequestInit) => Response.json(fixedReady))
			);
			const view = await render(Share);
			await expect.element(page.getByRole('heading', { name: 'Front step visit' })).toBeVisible();
			const text = view.container.textContent ?? '';
			expect(text).toContain('18 Aug 2026, 22:11:48 UTC - 18 Aug 2026, 22:12:48 UTC');
			expect(text).toContain('19 Aug 2026, 18:00:00 UTC');
			expect(view.container.querySelector('[data-display-timezone-pill]')).toBeNull();
		} finally {
			window.localStorage.removeItem('keeppeek-display-timezone');
		}
	});
});
