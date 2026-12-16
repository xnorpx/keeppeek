import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { AppearanceState } from '$lib/appearance-state.svelte';
import { DISPLAY_TIMEZONE_STORAGE_KEY } from '$lib/display-timezone';
import '../../app.css';
import Keep from './+page.svelte';

const context = vi.hoisted(() => ({
	control: vi.fn(),
	appearance: null as AppearanceState | null
}));
vi.mock('$lib/control-context', () => ({ useControlClient: context.control }));
vi.mock('$lib/appearance-context', () => ({
	useOptionalAppearanceState: () => context.appearance,
	useAppearanceState: () => {
		if (!context.appearance) throw new Error('Appearance context missing');
		return context.appearance;
	}
}));
vi.mock('$lib/capability-context', async () => {
	const { CapabilityState } = await import('$lib/capability-state.svelte');
	return { useCapabilityState: () => new CapabilityState(['keeppeek.media-export.v1']) };
});
vi.mock('$app/navigation', () => ({ afterNavigate: vi.fn(), goto: vi.fn() }));
vi.mock('$app/paths', () => ({ resolve: (value: string) => value }));
vi.mock('$app/state', () => ({
	page: { url: new URL('http://localhost/keep'), state: {} },
	navigating: {}
}));

// 2026-08-18 15:00 PDT -> 20:00 PDT spans UTC midnight (2026-08-18T22:00Z .. 2026-08-19T03:00Z).
const rangeStartMs = Date.parse('2026-08-18T22:00:00Z');
const rangeEndMs = Date.parse('2026-08-19T03:00:00Z');
const eveningInstantMs = Date.parse('2026-08-19T02:00:00Z'); // 19:00 PDT on 2026-08-18

function makePlayback(anchorMs: number) {
	const url = URL.createObjectURL(new MediaSource());
	const playback = {
		id: 'cursor-tz-1',
		sourceId: 'front',
		streamId: 'sub',
		url,
		anchorTimeMs: anchorMs,
		initialOffsetSeconds: 0,
		recordedAudio: undefined,
		canSeekLocally: () => false,
		seek: vi.fn(async () => {}),
		enterScrub: vi.fn(async () => {}),
		commitPlayback: vi.fn(async () => {}),
		setPlaybackRate: vi.fn(),
		setPlaying: vi.fn(),
		observe: vi.fn(),
		onKeyFrame: () => () => {},
		onRecordedAudio: () => () => {},
		setRecordedAudioPreview: vi.fn(async () => {}),
		onError: () => () => {},
		onStartup: () => () => {},
		onArchive: () => () => {},
		close: vi.fn(async () => {})
	};
	return { playback, dispose: () => URL.revokeObjectURL(url) };
}

function setupFixture(initialPreference: 'utc' | 'site' = 'utc') {
	window.localStorage.setItem(DISPLAY_TIMEZONE_STORAGE_KEY, initialPreference);
	const appearance = new AppearanceState();
	appearance.syncServerTimeZone('America/Los_Angeles');
	context.appearance = appearance;

	const cursor = makePlayback(eveningInstantMs);
	const openStoredMedia = vi.fn(async () => cursor.playback);
	const getRecordingAvailabilityRanges = vi.fn(async () => [
		{ startMs: rangeStartMs, endMs: rangeEndMs }
	]);
	const getRecordingsInRange = vi.fn(
		async (_ids: string[], date: string, startMs: number, endMs: number) => {
			const clippedStart = Math.max(startMs, rangeStartMs);
			const clippedEnd = Math.min(endMs, rangeEndMs);
			if (clippedStart >= clippedEnd) return [{ segments: [], events: [] }];
			return [
				{
					segments: [
						{
							stream: 'sub' as const,
							date,
							hour: new Date(clippedStart).toISOString().slice(11, 13),
							filename: `${clippedStart}-${clippedEnd}.mp4`,
							url: `stored:front:sub:${clippedStart}:${clippedEnd}`,
							start_time_ms: clippedStart,
							end_time_ms: clippedEnd,
							duration_ms: clippedEnd - clippedStart
						}
					],
					events: []
				}
			];
		}
	);

	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener(['keeppeek.stored-media', 'keeppeek.media-export.v1']);
			return () => {};
		},
		onAccessState: (listener: (value: { status: 'authenticated'; session: null }) => void) => {
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{ id: 'front', name: 'Front', profiles: [{ stream: 'sub', encoding: 'H264' }] }
		],
		getHealth: async () => ({
			system: {
				timezone_name: 'America/Los_Angeles',
				timezone_offset_seconds: -25_200
			},
			cameras: []
		}),
		getRecordingAvailabilityRanges,
		getRecordingDates: async () => ['2026-08-19', '2026-08-18'],
		getRecordingsInRange,
		listExports: vi.fn(async () => []),
		queryStoredTimeline: async () => ({
			ranges: [
				{
					sourceId: 'front',
					streamId: 'sub',
					startMs: rangeStartMs,
					endMs: rangeEndMs
				}
			],
			events: []
		}),
		openStoredMedia
	});

	return {
		appearance,
		cursor,
		openStoredMedia,
		getRecordingAvailabilityRanges,
		getRecordingsInRange,
		dispose() {
			cursor.dispose();
			context.appearance = null;
			window.localStorage.removeItem(DISPLAY_TIMEZONE_STORAGE_KEY);
		}
	};
}

afterEach(() => {
	window.localStorage.removeItem(DISPLAY_TIMEZONE_STORAGE_KEY);
	context.appearance = null;
});

describe('Keep display time zone switching and deep-link invariance', () => {
	it('switches from UTC to Site without reloading media or refetching availability ranges, shifting the civil date across UTC midnight', async () => {
		const original = window.location.href;
		const fixture = setupFixture('utc');
		try {
			await page.viewport(1280, 800);
			window.history.replaceState(
				null,
				'',
				`/keep?camera=front&stream=sub&date=2026-08-19&at=${eveningInstantMs}`
			);
			const view = await render(Keep);
			await vi.waitFor(() => expect(fixture.openStoredMedia).toHaveBeenCalledOnce());
			expect(fixture.getRecordingAvailabilityRanges).toHaveBeenCalledOnce();

			const pill = view.container.querySelector<HTMLElement>('[data-display-timezone-pill]');
			expect(pill?.dataset.displayTimezone).toBe('UTC');
			await expect
				.element(page.getByRole('combobox', { name: 'Recording date' }))
				.toHaveValue('2026-08-19');

			await page
				.getByRole('group', { name: 'Display time zone' })
				.getByRole('button', { name: 'Site', exact: true })
				.click();

			await vi.waitFor(() =>
				expect(
					view.container.querySelector<HTMLElement>('[data-display-timezone-pill]')?.dataset
						.displayTimezone
				).toBe('America/Los_Angeles')
			);
			// AC-1: Active playback session stays open with zero reload and zero extra availability RPCs.
			expect(fixture.cursor.playback.close).not.toHaveBeenCalled();
			expect(fixture.openStoredMedia).toHaveBeenCalledOnce();
			expect(fixture.getRecordingAvailabilityRanges).toHaveBeenCalledOnce();

			const player = view.container.querySelector<HTMLElement>('[data-keep-player]');
			expect(player?.dataset.recordingPlayheadMs).toBe(String(eveningInstantMs));
			await expect
				.element(page.getByRole('combobox', { name: 'Recording date' }))
				.toHaveValue('2026-08-18');

			// Wait for background civil-day coverage top-up to merge the UTC-clipped and full Pacific segments.
			await vi.waitFor(() => expect(fixture.getRecordingsInRange).toHaveBeenCalledTimes(2));
			await vi.waitFor(() => {
				const availabilityBars = view.container.querySelectorAll('[data-timeline-availability]');
				expect(availabilityBars.length).toBe(1);
			});
			expect(fixture.cursor.playback.close).not.toHaveBeenCalled();
			expect(fixture.openStoredMedia).toHaveBeenCalledOnce();

			// Switch to Export and verify FROM before 00:00Z (16:30 PDT = 23:30Z) is NOT clipped to 17:00 PDT (00:00Z).
			await page.getByRole('button', { name: 'Export', exact: true }).click();
			const toInput = page.getByLabelText(/TO \(PDT \/ UTC-7\)/i);
			const fromInput = page.getByLabelText(/FROM \(PDT \/ UTC-7\)/i);
			await expect.element(fromInput).toBeVisible();
			await toInput.fill('16:31:00');
			await fromInput.fill('16:30:00');
			const exportSection = view.container.querySelector<HTMLElement>('[data-keep-export]');
			await expect
				.element(exportSection!)
				.toHaveAttribute('data-export-start-ms', String(Date.parse('2026-08-18T23:30:00Z')));
			await expect
				.element(exportSection!)
				.toHaveAttribute('data-export-end-ms', String(Date.parse('2026-08-18T23:31:00Z')));
			await view.unmount();
		} finally {
			window.history.replaceState(null, '', original);
			fixture.dispose();
		}
	});

	it('opens the exact same Unix ms instant for ?at=<ms> under Site time zone while deriving the local civil date', async () => {
		const original = window.location.href;
		const fixture = setupFixture('site');
		try {
			await page.viewport(1280, 800);
			window.history.replaceState(null, '', `/keep?camera=front&stream=sub&at=${eveningInstantMs}`);
			const view = await render(Keep);
			await vi.waitFor(() => expect(fixture.openStoredMedia).toHaveBeenCalledOnce());
			expect(fixture.openStoredMedia).toHaveBeenCalledWith(
				expect.objectContaining({
					sourceId: 'front',
					streamId: 'sub',
					timestampMs: eveningInstantMs
				})
			);
			await expect
				.element(page.getByRole('combobox', { name: 'Recording date' }))
				.toHaveValue('2026-08-18');
			expect(
				view.container.querySelector<HTMLElement>('[data-display-timezone-pill]')?.dataset
					.displayTimezone
			).toBe('America/Los_Angeles');
			await view.unmount();
		} finally {
			window.history.replaceState(null, '', original);
			fixture.dispose();
		}
	});
});
