import { page } from 'vitest/browser';
import { expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { create } from '@bufbuild/protobuf';
import { RecordedAudioTimingSchema, type RecordedAudioTiming } from '$lib/proto/webrtc_pb';
import '../../app.css';
import {
	loadPlaybackPreferences,
	savePlaybackPreferences,
	withMediaPreferences
} from '$lib/playback-preferences';
import Keep from './+page.svelte';
import { TimelineRepository } from '$lib/timeline-repository.svelte';

const context = vi.hoisted(() => ({ control: vi.fn() }));
vi.mock('$lib/control-context', () => ({ useControlClient: context.control }));
vi.mock('$lib/capability-context', async () => {
	const { CapabilityState } = await import('$lib/capability-state.svelte');
	return { useCapabilityState: () => new CapabilityState([]) };
});
vi.mock('$app/navigation', () => ({ afterNavigate: vi.fn(), goto: vi.fn() }));
vi.mock('$app/paths', () => ({ resolve: (value: string) => value }));
vi.mock('$app/state', () => ({
	page: { url: new URL('http://localhost/keep'), state: {} },
	navigating: {}
}));

const start = Date.parse('2026-10-15T12:00:00Z');
const recording = {
	stream: 'sub',
	date: '2026-10-15',
	hour: '12',
	filename: 'clip.mp4',
	url: 'stored:front:sub',
	start_time_ms: start,
	end_time_ms: start + 40_000,
	duration_ms: 40_000
};

function cursor(id: string, sourceId = 'front') {
	let archive = (_value: boolean) => {};
	let failure = (_message: string) => {};
	let startup = (_event: { phase: 'metadata'; contentType: string }) => {};
	let timing = (_value: RecordedAudioTiming | undefined) => {};
	const url = URL.createObjectURL(new MediaSource());
	const playback = {
		id,
		sourceId,
		streamId: 'sub',
		url,
		anchorTimeMs: start,
		initialOffsetSeconds: 0,
		recordedAudio: undefined as RecordedAudioTiming | undefined,
		canSeekLocally: () => false,
		seek: vi.fn(async () => archive(true)),
		enterScrub: vi.fn(async () => {}),
		commitPlayback: vi.fn(async () => {}),
		setPlaybackRate: vi.fn(),
		setPlaying: vi.fn(),
		observe: vi.fn(),
		onKeyFrame: () => () => {},
		onRecordedAudio: (listener: typeof timing) => {
			timing = listener;
			listener(playback.recordedAudio);
			return () => {};
		},
		setRecordedAudioPreview: vi.fn(async (_offsetMs: number | null, _timestampMs: number) => {}),
		onError: (listener: typeof failure) => {
			failure = listener;
			return () => {};
		},
		onStartup: (listener: typeof startup) => {
			startup = listener;
			return () => {};
		},
		onArchive: (listener: typeof archive) => {
			archive = listener;
			listener(false);
			return () => {};
		},
		close: vi.fn(async () => {})
	};
	return {
		playback,
		emitArchive: (value: boolean) => archive(value),
		emitError: (message: string) => failure(message),
		emitMetadata: () => startup({ phase: 'metadata', contentType: 'video/mp4' }),
		emitTiming: (value: RecordedAudioTiming) => {
			playback.recordedAudio = value;
			timing(value);
		},
		dispose: () => URL.revokeObjectURL(url)
	};
}

function controller(
	first: ReturnType<typeof cursor>,
	next: ReturnType<typeof cursor>,
	audioSupported: boolean,
	segments: (typeof recording)[]
) {
	const open = vi.fn().mockResolvedValueOnce(first.playback).mockResolvedValue(next.playback);
	type TimelineAccess = {
		status: 'checking' | 'authenticated';
		session: { principalId: string } | null;
	};
	let acceptAccess: (access: TimelineAccess) => void = () => {};
	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener([
				'keeppeek.stored-media',
				...(audioSupported ? ['keeppeek.recorded-audio.v1'] : [])
			]);
			return () => {};
		},
		onAccessState: (listener: (value: TimelineAccess) => void) => {
			acceptAccess = listener;
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{ id: 'front', name: 'Front', profiles: [{ stream: 'sub', encoding: 'H264' }] }
		],
		getHealth: async () => null,
		getRecordingDates: async () => ['2026-10-15'],
		getRecordingsInRange: async () => [{ segments, events: [] }],
		queryStoredTimeline: async () => ({ ranges: [], events: [] }),
		openStoredMedia: open
	});
	return { open, emitAccess: (value: TimelineAccess) => acceptAccess(value) };
}

function keepFixture(audioSupported = false, segments = [recording]) {
	const original = window.location.href;
	const first = cursor('first');
	const next = cursor('replacement');
	const controls = controller(first, next, audioSupported, segments);
	return {
		first,
		next,
		...controls,
		async mount() {
			await page.viewport(1280, 800);
			window.history.replaceState(
				null,
				'',
				`/keep?camera=front&stream=sub&date=2026-10-15&at=${start}`
			);
			await render(Keep);
			await vi.waitFor(() => expect(controls.open).toHaveBeenCalledOnce());
		},
		dispose() {
			window.history.replaceState(null, '', original);
			first.dispose();
			next.dispose();
		}
	};
}

it('revalidates the mounted timeline only after retained access is confirmed again', async () => {
	const fixture = keepFixture();
	const revalidate = vi.spyOn(TimelineRepository.prototype, 'revalidate');
	try {
		await fixture.mount();
		revalidate.mockClear();
		const session = { principalId: 'viewer' };
		fixture.emitAccess({ status: 'checking', session });
		expect(revalidate).not.toHaveBeenCalled();
		fixture.emitAccess({ status: 'authenticated', session });
		await vi.waitFor(() => expect(revalidate).toHaveBeenCalled());
		revalidate.mockClear();
		fixture.emitAccess({ status: 'authenticated', session });
		expect(revalidate).not.toHaveBeenCalled();
	} finally {
		revalidate.mockRestore();
		fixture.dispose();
	}
});

function setVideoPlayhead(video: HTMLMediaElement, currentTimeSeconds: number) {
	Object.defineProperty(video, 'readyState', {
		configurable: true,
		value: HTMLMediaElement.HAVE_METADATA,
		writable: true
	});
	Object.defineProperty(video, 'currentSrc', {
		configurable: true,
		value: video.src,
		writable: true
	});
	video.dispatchEvent(new Event('loadedmetadata'));
	Object.defineProperty(video, 'currentTime', {
		configurable: true,
		value: currentTimeSeconds,
		writable: true
	});
	video.dispatchEvent(new Event('timeupdate'));
}

it.each([true, false])(
	'restores the cursor at its playhead with play intent %s and its audio preview',
	async (playing) => {
		const previous = loadPlaybackPreferences(window.localStorage);
		savePlaybackPreferences(window.localStorage, withMediaPreferences(previous, { playing }));
		const fixture = keepFixture(true);
		try {
			await fixture.mount();
			await vi.waitFor(() => expect(document.querySelector('video')).not.toBeNull());
			fixture.first.emitTiming(
				create(RecordedAudioTimingSchema, { appliedOffsetMs: 137, preview: true })
			);
			const video = document.querySelector('video')!;
			setVideoPlayhead(video, 6.25);
			expect(fixture.open).toHaveBeenCalledWith(expect.objectContaining({ playing }));
			const session = { principalId: 'viewer' };
			fixture.emitAccess({ status: 'checking', session });
			await vi.waitFor(() => expect(fixture.first.playback.close).toHaveBeenCalledOnce());
			expect(fixture.open).toHaveBeenCalledTimes(1);
			fixture.emitAccess({ status: 'authenticated', session });
			await vi.waitFor(() => expect(fixture.open).toHaveBeenCalledTimes(2));
			expect(fixture.open).toHaveBeenLastCalledWith(
				expect.objectContaining({
					sourceId: 'front',
					streamId: 'sub',
					timestampMs: start + 6250,
					playing,
					recordedAudioPreview: 137
				})
			);
			fixture.emitAccess({ status: 'authenticated', session });
			expect(fixture.open).toHaveBeenCalledTimes(2);
		} finally {
			savePlaybackPreferences(window.localStorage, previous);
			fixture.dispose();
		}
	}
);

it('holds reverse shuttle seeks until privacy recovery installs the new cursor', async () => {
	const fixture = keepFixture(true);
	const intervals = vi.spyOn(window, 'setInterval');
	try {
		await fixture.mount();
		fixture.first.emitTiming(
			create(RecordedAudioTimingSchema, { appliedOffsetMs: 137, preview: true })
		);
		const video = document.querySelector('video')!;
		setVideoPlayhead(video, 6.25);
		video.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true }));
		await vi.waitFor(() => expect(intervals.mock.calls.some(([, ms]) => ms === 250)).toBe(true));
		const reverse = intervals.mock.calls.find(([, ms]) => ms === 250)?.[0];
		if (typeof reverse !== 'function') throw new Error('Missing reverse shuttle timer.');
		const player = document.querySelector('[data-keep-player]')!;
		const interruptedMs = Number(player.getAttribute('data-recording-playhead-ms'));
		const session = { principalId: 'viewer' };
		fixture.emitAccess({ status: 'checking', session });
		await vi.waitFor(() => expect(fixture.first.playback.close).toHaveBeenCalledOnce());
		reverse();
		await Promise.resolve();
		expect(fixture.open).toHaveBeenCalledTimes(1);
		fixture.emitAccess({ status: 'authenticated', session });
		await vi.waitFor(() => expect(fixture.open).toHaveBeenCalledTimes(2));
		expect(fixture.open).toHaveBeenLastCalledWith(
			expect.objectContaining({
				timestampMs: interruptedMs,
				recordedAudioPreview: 137
			})
		);
	} finally {
		intervals.mockRestore();
		fixture.dispose();
	}
});

it('retains an interrupted playhead while switching to Export during privacy recovery', async () => {
	const fixture = keepFixture();
	const session = { principalId: 'viewer' };
	try {
		await fixture.mount();
		const video = document.querySelector('video')!;
		setVideoPlayhead(video, 4.5);
		fixture.emitAccess({ status: 'checking', session });
		await vi.waitFor(() => expect(fixture.first.playback.close).toHaveBeenCalledOnce());
		await page.getByRole('button', { name: 'Export', exact: true }).click();
		fixture.emitAccess({ status: 'authenticated', session });
		await expect.element(page.getByRole('button', { name: 'Timeline', exact: true })).toBeVisible();
		expect(fixture.open).toHaveBeenCalledTimes(1);
		await page.getByRole('button', { name: 'Timeline', exact: true }).click();
		await vi.waitFor(() => expect(fixture.open).toHaveBeenCalledTimes(2));
		expect(fixture.open).toHaveBeenLastCalledWith(
			expect.objectContaining({
				sourceId: 'front',
				streamId: 'sub',
				timestampMs: start + 4500
			})
		);
	} finally {
		fixture.dispose();
	}
});

it('recovers a pending scrub cursor at its target without carrying over a previous audio preview', async () => {
	const fixture = keepFixture(true);
	const pending = Promise.withResolvers<typeof fixture.next.playback>();
	const stale = cursor('obsolete-scrub');
	const oldPreferences = loadPlaybackPreferences(window.localStorage);
	savePlaybackPreferences(
		window.localStorage,
		withMediaPreferences(oldPreferences, { playing: false })
	);
	try {
		await fixture.mount();
		fixture.first.emitTiming(
			create(RecordedAudioTimingSchema, { appliedOffsetMs: 125, preview: true })
		);
		await page.getByRole('button', { name: 'Close playback', exact: true }).click();
		fixture.open.mockReturnValueOnce(pending.promise);
		beginDrag();
		await vi.waitFor(() => expect(fixture.open).toHaveBeenCalledTimes(2));
		const pendingOpen = fixture.open.mock.calls[1]![0];
		expect(pendingOpen.mode).toBe('scrub');
		const session = { principalId: 'viewer' };
		fixture.emitAccess({ status: 'checking', session });
		expect(pendingOpen.signal.aborted).toBe(true);
		fixture.emitAccess({ status: 'authenticated', session });
		await vi.waitFor(() => expect(fixture.open).toHaveBeenCalledTimes(3));
		expect(fixture.open).toHaveBeenLastCalledWith(
			expect.objectContaining({
				sourceId: 'front',
				streamId: 'sub',
				timestampMs: pendingOpen.timestampMs,
				playing: false,
				recordedAudioPreview: undefined
			})
		);
		pending.resolve(stale.playback);
		await vi.waitFor(() => expect(stale.playback.close).toHaveBeenCalledOnce());
		expect(fixture.open).toHaveBeenCalledTimes(3);
	} finally {
		pending.resolve(stale.playback);
		savePlaybackPreferences(window.localStorage, oldPreferences);
		stale.dispose();
		fixture.dispose();
	}
});

function beginDrag() {
	const playhead = page.getByRole('button', { name: /Playback position at/ }).element();
	playhead.setPointerCapture = vi.fn();
	playhead.hasPointerCapture = vi.fn(() => true);
	playhead.releasePointerCapture = vi.fn();
	const send = (type: string) =>
		playhead.dispatchEvent(
			new PointerEvent(type, {
				bubbles: true,
				cancelable: true,
				button: 0,
				pointerId: 1,
				clientY: 80
			})
		);
	send('pointerdown');
	send('pointermove');
	return (type: 'pointerup' | 'pointercancel' = 'pointerup') => send(type);
}

it.each([true, false])(
	'offers explicit initial unadjusted recovery only with server support (%s)',
	async (supported) => {
		const { open, mount, dispose, next } = keepFixture(supported);
		open
			.mockReset()
			.mockRejectedValueOnce(
				new Error(
					'Recorded audio correction requires compatible continuous AAC media within the supported limits.'
				)
			)
			.mockResolvedValue(next.playback);
		try {
			await mount();
			await expect
				.element(page.getByRole('alert'))
				.toMatchTextContent(
					'Recorded audio correction requires compatible continuous AAC media within the supported limits.'
				);
			const recovery = page.getByRole('button', {
				name: 'Try unadjusted audio preview',
				exact: true
			});
			if (!supported) {
				await expect.element(recovery).not.toBeInTheDocument();
				expect(open).toHaveBeenCalledOnce();
				return;
			}
			await recovery.click();
			await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));
			expect(open.mock.calls[1]?.[0]).toMatchObject({
				sourceId: 'front',
				streamId: 'sub',
				timestampMs: start,
				recordedAudioPreview: 0
			});
		} finally {
			dispose();
		}
	}
);

it('applies a viewer-authorized audio preview at the displayed moment and resets configured timing', async () => {
	const { first, open, mount, dispose } = keepFixture();
	const saved = create(RecordedAudioTimingSchema, {
		configuredOffsetMs: 250,
		appliedOffsetMs: 250,
		mappingVersion: 1
	});
	first.playback.setRecordedAudioPreview.mockImplementation(async (offsetMs) => {
		first.emitTiming({ ...saved, appliedOffsetMs: offsetMs ?? 250, preview: offsetMs !== null });
	});
	try {
		await mount();
		first.emitTiming(saved);
		await page.getByRole('button', { name: 'Recorded audio preview', exact: true }).click();
		await page.getByRole('spinbutton', { name: 'Preview offset (ms)' }).fill('0');
		await page.getByRole('button', { name: 'Apply preview', exact: true }).click();
		await vi.waitFor(() =>
			expect(first.playback.setRecordedAudioPreview).toHaveBeenCalledWith(0, start)
		);
		await page.getByRole('button', { name: 'Reset preview', exact: true }).click();
		await vi.waitFor(() =>
			expect(first.playback.setRecordedAudioPreview).toHaveBeenLastCalledWith(null, start)
		);
		expect(open).toHaveBeenCalledOnce();
		await page.getByRole('button', { name: 'Close', exact: true }).click();
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
	} finally {
		dispose();
	}
});

it('ignores a replaced cursor timing callback when opening the new audio preview', async () => {
	const { first, next, open, mount, dispose } = keepFixture();
	try {
		await mount();
		first.emitError('Recording source is unavailable.');
		await page.getByRole('button', { name: 'Close playback', exact: true }).click();
		await page.getByRole('button', { name: 'Refresh recordings', exact: true }).click();
		await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));
		next.emitTiming(create(RecordedAudioTimingSchema, { appliedOffsetMs: 100, mappingVersion: 1 }));
		first.emitTiming(
			create(RecordedAudioTimingSchema, { appliedOffsetMs: 777, mappingVersion: 1 })
		);
		await page.getByRole('button', { name: 'Recorded audio preview', exact: true }).click();
		await expect
			.element(page.getByRole('spinbutton', { name: 'Preview offset (ms)' }))
			.toHaveValue(100);
	} finally {
		dispose();
	}
});

it('keeps the reported decoded mobile frame visible when playback fails', async () => {
	const { first, mount, dispose } = keepFixture();
	try {
		await mount();
		await page.viewport(390, 844);
		const video = document.querySelector('video');
		if (!video) throw new Error('Keep video is unavailable');
		const frame = video.closest<HTMLElement>('[data-keep-media-frame]');
		const zoomIn = frame?.querySelector<HTMLButtonElement>('button[aria-label="Digital zoom in"]');
		if (!frame || !zoomIn) throw new Error('Keep media controls are unavailable');
		await vi.waitFor(() => expect(frame.inert).toBe(true));
		await vi.waitFor(() => expect(zoomIn.disabled).toBe(false));
		zoomIn.focus();
		expect(document.activeElement).not.toBe(zoomIn);
		expect(video.checkVisibility()).toBe(true);
		expect(video.getBoundingClientRect().width).toBeGreaterThan(0);
		expect(video.getBoundingClientRect().height).toBeGreaterThan(0);
		Object.defineProperty(video, 'videoWidth', { configurable: true, value: 640 });
		Object.defineProperty(video, 'videoHeight', { configurable: true, value: 360 });
		video.dispatchEvent(new Event('resize'));
		video.dispatchEvent(new Event('loadeddata'));
		first.emitError('No first media fragment arrived.');
		await expect
			.element(page.getByRole('alert'))
			.toMatchTextContent('No first media fragment arrived.');
		await expect
			.element(page.getByRole('region', { name: 'Recorded video player' }))
			.toHaveAttribute('data-recording-empty-notice', 'false');
		await expect
			.element(page.getByRole('application', { name: 'Digital zoom viewport' }))
			.toBeVisible();
		expect(video.checkVisibility()).toBe(true);
		expect(frame.inert).toBe(false);
		zoomIn.focus();
		expect(document.activeElement).toBe(zoomIn);
	} finally {
		dispose();
	}
});

it('tracks the retained cursor across cold seeks and ignores a replaced cursor callback', async () => {
	const { first, open, mount, dispose } = keepFixture();
	try {
		await mount();
		const slider = page.getByRole('slider', { name: 'Recording position', exact: true });
		await expect.element(slider).toBeEnabled();
		await slider.click();
		await vi.waitFor(() => expect(first.playback.seek).toHaveBeenCalledOnce());
		await expect
			.element(page.getByRole('region', { name: 'Archive playback', exact: true }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Close playback', exact: true }).click();
		await vi.waitFor(() => expect(first.playback.close).toHaveBeenCalledOnce());
		await page.getByRole('button', { name: 'Refresh recordings', exact: true }).click();
		await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));
		await expect.element(page.getByRole('region', { name: 'Playback', exact: true })).toBeVisible();
		first.emitArchive(true);
		await expect
			.element(page.getByRole('region', { name: 'Archive playback', exact: true }))
			.not.toBeInTheDocument();
	} finally {
		dispose();
	}
});

it('keeps the current seek indicator when a previous cross-clip seek fails', async () => {
	const second = {
		...recording,
		url: 'stored:front:sub:second',
		start_time_ms: recording.end_time_ms,
		end_time_ms: recording.end_time_ms + recording.duration_ms
	};
	const { first, mount, dispose } = keepFixture(false, [recording, second]);
	const stale = Promise.withResolvers<void>();
	const current = Promise.withResolvers<void>();
	first.playback.seek
		.mockImplementationOnce(() => stale.promise)
		.mockImplementationOnce(() => current.promise);
	try {
		await mount();
		const slider = page.getByRole('slider', { name: 'Recording position', exact: true });
		await expect.element(slider).toBeEnabled();
		const player = document.querySelector('[data-keep-player] video');
		expect(player).toBeInstanceOf(HTMLVideoElement);
		player!.dispatchEvent(new Event('ended'));
		await vi.waitFor(() => expect(first.playback.seek).toHaveBeenCalledTimes(1));
		await slider.click();
		await vi.waitFor(() => expect(first.playback.seek).toHaveBeenCalledTimes(2));
		const indicator = page.getByText(
			'The current frame stays until the requested recording arrives'
		);
		await expect.element(indicator).toBeVisible();
		stale.reject(new Error('Previous recording request failed'));
		await new Promise((resolve) => setTimeout(resolve, 0));
		await expect.element(indicator).toBeVisible();
	} finally {
		stale.resolve();
		current.resolve();
		dispose();
	}
});

it('waits for a cancelled scrub before seeking and committing a new drag', async () => {
	const { first, mount, dispose } = keepFixture();
	const pending = Promise.withResolvers<void>();
	first.playback.enterScrub.mockReturnValueOnce(pending.promise);
	try {
		await mount();
		const cancel = beginDrag();
		await vi.waitFor(() => expect(first.playback.enterScrub).toHaveBeenCalledOnce());
		cancel('pointercancel');
		const finish = beginDrag();
		finish();
		expect(first.playback.seek).not.toHaveBeenCalled();
		pending.resolve();
		await vi.waitFor(() => expect(first.playback.seek).toHaveBeenCalledOnce());
		await vi.waitFor(() => expect(first.playback.commitPlayback).toHaveBeenCalledTimes(2));
		expect(first.playback.enterScrub).toHaveBeenCalledTimes(2);
	} finally {
		pending.resolve();
		dispose();
	}
});

it.each(['pointerup', 'pointercancel'] as const)(
	'reopens archive notices and retry after Close then %s',
	async (endEvent) => {
		const { first, next, open, mount, dispose } = keepFixture();
		try {
			await mount();
			await page.getByRole('button', { name: 'Close playback', exact: true }).click();
			const finish = beginDrag();
			await vi.waitFor(() => expect(next.playback.seek).toHaveBeenCalledOnce());
			await expect
				.element(page.getByRole('region', { name: 'Archive playback', exact: true }))
				.toBeVisible();
			vi.useFakeTimers();
			next.emitMetadata();
			await vi.advanceTimersByTimeAsync(4_000);
			await expect
				.element(page.getByText('Archive playback unavailable', { exact: true }))
				.not.toBeInTheDocument();
			vi.useRealTimers();
			finish(endEvent);
			await vi.waitFor(() => expect(next.playback.commitPlayback).toHaveBeenCalledOnce());
			vi.useFakeTimers();
			next.emitMetadata();
			await vi.advanceTimersByTimeAsync(4_000);
			await expect
				.element(page.getByText(/No recording initialization arrived within/))
				.toBeVisible();
			vi.useRealTimers();
			next.emitError('No first media fragment arrived.');
			await expect.element(page.getByText(/No first media fragment arrived/)).toBeVisible();
			await expect
				.element(page.getByRole('button', { name: 'Retry playback', exact: true }))
				.toBeEnabled();
			first.emitError('No stale cursor failure should be shown.');
			await expect.element(page.getByText(/No stale cursor failure/)).not.toBeInTheDocument();
			await page.getByRole('button', { name: 'Retry playback', exact: true }).click();
			await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(3));
		} finally {
			vi.useRealTimers();
			dispose();
		}
	}
);

it('shows a rejected scrub open after Close and keeps its target retryable', async () => {
	const { open, mount, dispose } = keepFixture();
	try {
		await mount();
		await page.getByRole('button', { name: 'Close playback', exact: true }).click();
		open
			.mockRejectedValueOnce(new Error('Archive target is unavailable.'))
			.mockRejectedValueOnce(new Error('Archive target is unavailable.'));
		const finish = beginDrag();
		finish();
		await expect
			.element(page.getByText('Archive target is unavailable.', { exact: true }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Retry playback', exact: true }).click();
		await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(4));
	} finally {
		dispose();
	}
});

it('discards a scrub cursor that finishes opening after Close', async () => {
	const { next, open, mount, dispose } = keepFixture();
	const newer = cursor('newer');
	const pending = Promise.withResolvers<typeof next.playback>();
	try {
		await mount();
		await page.getByRole('button', { name: 'Close playback', exact: true }).click();
		open.mockReturnValueOnce(pending.promise).mockResolvedValueOnce(newer.playback);
		const finish = beginDrag();
		finish();
		await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));
		await page.getByRole('button', { name: 'Close playback', exact: true }).click();
		await page.getByRole('button', { name: 'Refresh recordings', exact: true }).click();
		await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(3));
		pending.resolve(next.playback);
		await vi.waitFor(() => expect(next.playback.close).toHaveBeenCalledOnce());
		expect(newer.playback.commitPlayback).not.toHaveBeenCalled();
		next.emitArchive(true);
		next.emitError('No stale scrub error should be shown.');
		await expect
			.element(page.getByRole('region', { name: 'Archive playback', exact: true }))
			.not.toBeInTheDocument();
		await expect.element(page.getByText(/No stale scrub error/)).not.toBeInTheDocument();
	} finally {
		pending.resolve(next.playback);
		newer.dispose();
		dispose();
	}
});

it('clears a transient startup error once fallback playback decodes and avoids dual banners', async () => {
	const original = window.location.href;
	const failedMain = cursor('failed-main');
	failedMain.playback.streamId = 'main';
	const recoveredSub = cursor('recovered-sub');
	const mainRecording = { ...recording, stream: 'main' as const, url: 'stored:front:main' };
	const open = vi
		.fn()
		.mockResolvedValueOnce(failedMain.playback)
		.mockResolvedValueOnce(recoveredSub.playback);
	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener(['keeppeek.stored-media']);
			return () => {};
		},
		onAccessState: (listener: (value: { status: 'authenticated'; session: null }) => void) => {
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{
				id: 'front',
				name: 'Front',
				profiles: [
					{ stream: 'main', encoding: 'H264' },
					{ stream: 'sub', encoding: 'H264' }
				]
			}
		],
		getHealth: async () => null,
		getRecordingDates: async () => ['2026-10-15'],
		getRecordingsInRange: async () => [{ segments: [mainRecording, recording], events: [] }],
		queryStoredTimeline: async () => ({ ranges: [], events: [] }),
		openStoredMedia: open
	});
	try {
		await page.viewport(1280, 800);
		window.history.replaceState(
			null,
			'',
			`/keep?camera=front&stream=main&date=2026-10-15&at=${start}`
		);
		await render(Keep);
		await vi.waitFor(() => expect(document.querySelector('video')).not.toBeNull());
		failedMain.emitError('Main stream failed before its first frame.');
		await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));
		await expect.element(page.getByText(/Playing Sub instead\./)).not.toBeInTheDocument();
		await vi.waitFor(() => expect(recoveredSub.playback.setPlaying).toHaveBeenCalled());
		recoveredSub.emitError('Sub stream delayed before first frame.');
		await expect.element(page.getByText('Playback unavailable', { exact: true })).toBeVisible();
		await expect.element(page.getByText(/Playing Sub instead\./)).not.toBeInTheDocument();

		const video = document.querySelector('video')!;
		Object.defineProperty(video, 'readyState', {
			configurable: true,
			value: HTMLMediaElement.HAVE_CURRENT_DATA,
			writable: true
		});
		Object.defineProperty(video, 'currentSrc', {
			configurable: true,
			value: video.src,
			writable: true
		});
		Object.defineProperty(video, 'videoWidth', { configurable: true, value: 640 });
		Object.defineProperty(video, 'videoHeight', { configurable: true, value: 360 });
		video.dispatchEvent(new Event('loadeddata'));

		await expect
			.element(page.getByText('Playback unavailable', { exact: true }))
			.not.toBeInTheDocument();
	} finally {
		window.history.replaceState(null, '', original);
		failedMain.dispose();
		recoveredSub.dispose();
	}
});

it('selects recorded sub stream immediately when health reports main is unrecorded', async () => {
	const original = window.location.href;
	const subCursor = cursor('sub-only');
	const mainRecording = { ...recording, stream: 'main' as const, url: 'stored:front:main' };
	const open = vi.fn().mockResolvedValue(subCursor.playback);
	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener(['keeppeek.stored-media']);
			return () => {};
		},
		onAccessState: (listener: (value: { status: 'authenticated'; session: null }) => void) => {
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{
				id: 'front',
				name: 'Front',
				profiles: [
					{ stream: 'main', encoding: 'H264' },
					{ stream: 'sub', encoding: 'H264' }
				]
			},
			{ id: 'back', name: 'Back', profiles: [{ stream: 'sub', encoding: 'H264' }] }
		],
		getHealth: async () => ({
			cameras: [
				{
					id: 'front',
					configured_profiles: [],
					dimensions: {
						recording_video_stream_ids: ['front/sub'],
						recorded_main_duration_ms: 0,
						recorded_sub_duration_ms: 60_000
					}
				}
			]
		}),
		getRecordingDates: async () => ['2026-10-15'],
		getRecordingsInRange: async () => [{ segments: [mainRecording, recording], events: [] }],
		queryStoredTimeline: async () => ({ ranges: [], events: [] }),
		openStoredMedia: open
	});
	try {
		await page.viewport(390, 844);
		window.history.replaceState(
			null,
			'',
			`/keep?camera=front&stream=main&date=2026-10-15&at=${start}`
		);
		await render(Keep);
		await vi.waitFor(() => expect(open).toHaveBeenCalledOnce());
		expect(open.mock.calls[0]?.[0]).toMatchObject({ streamId: 'sub' });

		const compareLabel = page.getByText('Compare with', { exact: false }).element();
		const compareSelect = compareLabel.querySelector('select')!;
		expect(compareSelect.getBoundingClientRect().height).toBeGreaterThanOrEqual(44);
		expect(getComputedStyle(compareLabel).whiteSpace).toBe('nowrap');

		const digitalLabel = document.querySelector<HTMLElement>(
			'[data-keep-media-frame] [data-digital-zoom-controls] .text-text-muted'
		)!;
		expect(getComputedStyle(digitalLabel).color).toBe('rgb(226, 232, 240)');

		await page.viewport(1280, 800);
		await page.getByLabelText('Quality').selectOptions('low');
		await expect.element(page.getByText(/Playing Main instead\./)).not.toBeInTheDocument();
		expect(open).toHaveBeenCalledOnce();
	} finally {
		window.history.replaceState(null, '', original);
		subCursor.dispose();
	}
});

function timeRanges(ranges: ReadonlyArray<readonly [number, number]>): TimeRanges {
	return {
		length: ranges.length,
		start: (index) => ranges[index]![0],
		end: (index) => ranges[index]![1]
	};
}

it('retries deferred initial seek after unseekable loadedmetadata and advances playhead', async () => {
	const previous = loadPlaybackPreferences(window.localStorage);
	savePlaybackPreferences(window.localStorage, withMediaPreferences(previous, { playing: true }));
	const fixture = keepFixture(false);
	fixture.first.playback.initialOffsetSeconds = 2.5;
	try {
		await page.viewport(1280, 800);
		window.history.replaceState(
			null,
			'',
			`/keep?camera=front&stream=sub&date=2026-10-15&at=${start + 2_500}`
		);
		await render(Keep);
		await vi.waitFor(() => expect(document.querySelector('video')).not.toBeNull());
		const video = document.querySelector('video')!;
		let bufferedRanges: TimeRanges = timeRanges([]);
		let seekable = false;
		let mediaTime = 0;
		Object.defineProperty(video, 'buffered', {
			configurable: true,
			get: () => bufferedRanges
		});
		Object.defineProperty(video, 'currentTime', {
			configurable: true,
			get: () => mediaTime,
			set: (value: number) => {
				if (seekable) mediaTime = value;
			}
		});
		Object.defineProperty(video, 'duration', {
			configurable: true,
			value: Number.POSITIVE_INFINITY
		});
		Object.defineProperty(video, 'currentSrc', { configurable: true, value: video.src });
		Object.defineProperty(video, 'readyState', {
			configurable: true,
			value: HTMLMediaElement.HAVE_METADATA,
			writable: true
		});
		video.dispatchEvent(new Event('loadedmetadata'));
		expect(fixture.first.playback.observe).not.toHaveBeenCalled();

		bufferedRanges = timeRanges([[0, 5]]);
		seekable = true;
		Object.defineProperty(video, 'readyState', {
			configurable: true,
			value: HTMLMediaElement.HAVE_CURRENT_DATA,
			writable: true
		});
		Object.defineProperty(video, 'videoWidth', { configurable: true, value: 640 });
		Object.defineProperty(video, 'videoHeight', { configurable: true, value: 360 });
		video.dispatchEvent(new Event('loadeddata'));
		expect(mediaTime).toBe(2.5);
		expect(fixture.first.playback.observe).toHaveBeenCalledWith(2.5);

		mediaTime = 3.1;
		video.dispatchEvent(new Event('timeupdate'));
		expect(fixture.first.playback.observe).toHaveBeenLastCalledWith(3.1);
		await vi.waitFor(() =>
			expect(
				document.querySelector('[data-keep-player]')?.getAttribute('data-recording-playhead-ms')
			).toBe(String(start + 3_100))
		);
	} finally {
		savePlaybackPreferences(window.localStorage, previous);
		fixture.dispose();
	}
});

it('bridges bounded buffered gaps on waiting without skipping multi-second outages', async () => {
	const previous = loadPlaybackPreferences(window.localStorage);
	savePlaybackPreferences(window.localStorage, withMediaPreferences(previous, { playing: true }));
	const fixture = keepFixture(false);
	try {
		await fixture.mount();
		await vi.waitFor(() => expect(document.querySelector('video')).not.toBeNull());
		const video = document.querySelector('video')!;
		let bufferedRanges = timeRanges([
			[0, 5.0],
			[5.3, 10.0]
		]);
		let mediaTime = 0;
		Object.defineProperty(video, 'buffered', {
			configurable: true,
			get: () => bufferedRanges
		});
		Object.defineProperty(video, 'currentTime', {
			configurable: true,
			get: () => mediaTime,
			set: (value: number) => {
				mediaTime = value;
			}
		});
		Object.defineProperty(video, 'currentSrc', { configurable: true, value: video.src });
		Object.defineProperty(video, 'paused', { configurable: true, value: false });
		Object.defineProperty(video, 'seeking', { configurable: true, value: false });
		Object.defineProperty(video, 'readyState', {
			configurable: true,
			value: HTMLMediaElement.HAVE_FUTURE_DATA
		});
		video.dispatchEvent(new Event('loadedmetadata'));
		video.dispatchEvent(new Event('play'));

		mediaTime = 4.95;
		video.dispatchEvent(new Event('waiting'));
		expect(mediaTime).toBeCloseTo(5.301, 3);
		expect(fixture.first.playback.observe).toHaveBeenLastCalledWith(mediaTime);
		await vi.waitFor(() =>
			expect(
				Number(
					document.querySelector('[data-keep-player]')?.getAttribute('data-recording-playhead-ms')
				)
			).toBeCloseTo(start + 5_301, 0)
		);

		bufferedRanges = timeRanges([
			[0, 5.0],
			[8.5, 12.0]
		]);
		mediaTime = 4.95;
		video.dispatchEvent(new Event('waiting'));
		expect(mediaTime).toBe(4.95);
	} finally {
		savePlaybackPreferences(window.localStorage, previous);
		fixture.dispose();
	}
});

it('allows unmuting when recordedAudio reports audioPresent despite silent camera metadata', async () => {
	const previous = loadPlaybackPreferences(window.localStorage);
	savePlaybackPreferences(window.localStorage, withMediaPreferences(previous, { muted: false }));
	const subCursor = cursor('audio-present');
	subCursor.playback.recordedAudio = create(RecordedAudioTimingSchema, {
		appliedOffsetMs: 0,
		audioPresent: true
	});
	const original = window.location.pathname + window.location.search;
	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener(['keeppeek.stored-media']);
			return () => {};
		},
		onAccessState: (listener: (value: { status: 'authenticated'; session: null }) => void) => {
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{
				id: 'argus-solar',
				name: 'Argus Solar',
				capabilities: { audio: false, ptz: false, two_way_audio: false },
				profiles: [{ name: 'main', stream: 'main', encoding: 'h264', audio: null }]
			}
		],
		getHealth: async () => ({
			cameras: [{ id: 'argus-solar', configured_profiles: [], streams: [] }]
		}),
		getRecordingDates: async () => ['2026-10-15'],
		getRecordingsInRange: async () => [{ segments: [recording], events: [] }],
		queryStoredTimeline: async () => ({ ranges: [], events: [] }),
		openStoredMedia: vi.fn(async () => subCursor.playback)
	});
	try {
		await page.viewport(1280, 800);
		window.history.replaceState(
			null,
			'',
			`/keep?camera=argus-solar&stream=sub&date=2026-10-15&at=${start}`
		);
		await render(Keep);
		const muteButton = page.getByRole('button', { name: 'Mute recording', exact: true });
		await expect.element(muteButton).toBeEnabled();
	} finally {
		window.history.replaceState(null, '', original);
		savePlaybackPreferences(window.localStorage, previous);
		subCursor.dispose();
	}
});

it('keeps saved main preference selected on sub fallback so selecting Sub exact switches and saves sub', async () => {
	const previous = loadPlaybackPreferences(window.localStorage);
	savePlaybackPreferences(window.localStorage, {
		...previous,
		recorded: { default: 'auto', cameras: { front: 'main' } }
	});
	const subCursor = cursor('sub-fallback');
	const subSwitchCursor = cursor('sub-selected');
	const open = vi.fn(async () =>
		open.mock.calls.length <= 1 ? subCursor.playback : subSwitchCursor.playback
	);
	const original = window.location.pathname + window.location.search;
	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener(['keeppeek.stored-media']);
			return () => {};
		},
		onAccessState: (listener: (value: { status: 'authenticated'; session: null }) => void) => {
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{
				id: 'front',
				name: 'Front',
				profiles: [
					{ name: 'main', stream: 'main', encoding: 'h264' },
					{ name: 'sub', stream: 'sub', encoding: 'h264' }
				]
			}
		],
		getHealth: async () => ({ cameras: [] }),
		getRecordingDates: async () => ['2026-10-15'],
		getRecordingsInRange: async () => [{ segments: [recording], events: [] }],
		queryStoredTimeline: async () => ({ ranges: [], events: [] }),
		openStoredMedia: open
	});
	try {
		await page.viewport(1280, 800);
		window.history.replaceState(
			null,
			'',
			`/keep?camera=front&stream=main&date=2026-10-15&at=${start}`
		);
		await render(Keep);
		await vi.waitFor(() => expect(open).toHaveBeenCalledOnce());

		const qualitySelect = page.getByLabelText('Quality');
		await expect.element(qualitySelect).toHaveValue('main');
		await expect.element(page.getByText('Main exact (Sub)')).toBeInTheDocument();

		await qualitySelect.selectOptions('sub');
		await expect.element(qualitySelect).toHaveValue('sub');
		expect(loadPlaybackPreferences(window.localStorage).recorded.cameras.front).toBe('sub');
	} finally {
		window.history.replaceState(null, '', original);
		savePlaybackPreferences(window.localStorage, previous);
		subCursor.dispose();
		subSwitchCursor.dispose();
	}
});

function markDecodedVideo(video: HTMLMediaElement) {
	Object.defineProperty(video, 'readyState', {
		configurable: true,
		value: HTMLMediaElement.HAVE_CURRENT_DATA,
		writable: true
	});
	Object.defineProperty(video, 'currentSrc', {
		configurable: true,
		value: video.src,
		writable: true
	});
	Object.defineProperty(video, 'videoWidth', { configurable: true, value: 640 });
	Object.defineProperty(video, 'videoHeight', { configurable: true, value: 360 });
	video.dispatchEvent(new Event('resize'));
	video.dispatchEvent(new Event('loadeddata'));
}

it('clears the previous camera video and switch frame when the next camera fails to open', async () => {
	const original = window.location.href;
	const underDeckCursor = cursor('under-deck-cursor', 'under-deck');
	const open = vi.fn(async ({ sourceId }: { sourceId: string }) => {
		if (sourceId === 'front-door') {
			throw new Error('timestamp is unavailable');
		}
		return underDeckCursor.playback;
	});
	const underDeckRecording = {
		...recording,
		url: 'stored:under-deck:sub'
	};
	const frontDoorRecording = {
		...recording,
		url: 'stored:front-door:sub'
	};
	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener(['keeppeek.stored-media']);
			return () => {};
		},
		onAccessState: (listener: (value: { status: 'authenticated'; session: null }) => void) => {
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{ id: 'under-deck', name: 'Under Deck', profiles: [{ stream: 'sub', encoding: 'H264' }] },
			{ id: 'front-door', name: 'Front Door', profiles: [{ stream: 'sub', encoding: 'H264' }] }
		],
		getHealth: async () => null,
		getRecordingDates: async () => ['2026-10-15'],
		getRecordingsInRange: async (sourceIds: string[]) => [
			{
				segments: [sourceIds[0] === 'front-door' ? frontDoorRecording : underDeckRecording],
				events: []
			}
		],
		queryStoredTimeline: async () => ({ ranges: [], events: [] }),
		openStoredMedia: open
	});
	try {
		await page.viewport(1280, 800);
		window.history.replaceState(
			null,
			'',
			`/keep?camera=under-deck&stream=sub&date=2026-10-15&at=${start}`
		);
		await render(Keep);
		await vi.waitFor(() => expect(open).toHaveBeenCalledOnce());
		const initialVideo = document.querySelector('video');
		if (!initialVideo) throw new Error('Keep video is unavailable');
		markDecodedVideo(initialVideo);

		await page.getByRole('button', { name: 'Next camera, Front Door' }).click();

		await vi.waitFor(() => expect(underDeckCursor.playback.close).toHaveBeenCalled());
		expect(document.querySelector('video')).toBeNull();
		expect(document.querySelectorAll('[data-camera-switch-frame]')).toHaveLength(0);
		await expect.element(page.getByText('Playback unavailable', { exact: true })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Retry playback' })).toBeEnabled();
		await expect
			.element(page.getByRole('region', { name: 'Recorded video player' }))
			.toHaveAttribute('data-camera-transition', 'idle');
	} finally {
		window.history.replaceState(null, '', original);
		underDeckCursor.dispose();
	}
});

it('ignores loadeddata/canplay from the previous camera while the next camera open is pending', async () => {
	const original = window.location.href;
	const underDeckCursor = cursor('under-deck-cursor', 'under-deck');
	const frontDoorCursor = cursor('front-door-cursor', 'front-door');
	const pendingFrontDoor = Promise.withResolvers<typeof frontDoorCursor.playback>();
	const open = vi.fn(({ sourceId }: { sourceId: string }) => {
		if (sourceId === 'front-door') return pendingFrontDoor.promise;
		return Promise.resolve(underDeckCursor.playback);
	});
	const underDeckRecording = {
		...recording,
		url: 'stored:under-deck:sub'
	};
	const frontDoorRecording = {
		...recording,
		url: 'stored:front-door:sub'
	};
	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener(['keeppeek.stored-media']);
			return () => {};
		},
		onAccessState: (listener: (value: { status: 'authenticated'; session: null }) => void) => {
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{ id: 'under-deck', name: 'Under Deck', profiles: [{ stream: 'sub', encoding: 'H264' }] },
			{ id: 'front-door', name: 'Front Door', profiles: [{ stream: 'sub', encoding: 'H264' }] }
		],
		getHealth: async () => null,
		getRecordingDates: async () => ['2026-10-15'],
		getRecordingsInRange: async (sourceIds: string[]) => [
			{
				segments: [sourceIds[0] === 'front-door' ? frontDoorRecording : underDeckRecording],
				events: []
			}
		],
		queryStoredTimeline: async () => ({ ranges: [], events: [] }),
		openStoredMedia: open
	});
	try {
		await page.viewport(1280, 800);
		window.history.replaceState(
			null,
			'',
			`/keep?camera=under-deck&stream=sub&date=2026-10-15&at=${start}`
		);
		await render(Keep);
		await vi.waitFor(() => expect(open).toHaveBeenCalledOnce());
		const initialVideo = document.querySelector('video');
		if (!initialVideo) throw new Error('Keep video is unavailable');
		markDecodedVideo(initialVideo);

		await page.getByRole('button', { name: 'Next camera, Front Door' }).click();
		await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));

		const player = page.getByRole('region', { name: 'Recorded video player' });
		await expect.element(player).toHaveAttribute('data-camera-transition', 'loading');

		initialVideo.dispatchEvent(new Event('canplay'));
		initialVideo.dispatchEvent(new Event('loadeddata'));
		await expect.element(player).toHaveAttribute('data-camera-transition', 'loading');

		pendingFrontDoor.resolve(frontDoorCursor.playback);
		await vi.waitFor(() =>
			expect(document.querySelector('video')?.src).toBe(frontDoorCursor.playback.url)
		);
		frontDoorCursor.emitError('No first media fragment arrived.');

		await expect.element(page.getByText('Playback unavailable', { exact: true })).toBeVisible();
		expect(document.querySelectorAll('[data-camera-switch-frame]')).toHaveLength(0);
	} finally {
		pendingFrontDoor.resolve(frontDoorCursor.playback);
		window.history.replaceState(null, '', original);
		underDeckCursor.dispose();
		frontDoorCursor.dispose();
	}
});

it('exposes accessible labels on Keep date, day navigation, refresh, and initial loading status', async () => {
	const original = window.location.pathname + window.location.search;
	const pendingDates = (() => {
		let resolve!: (dates: string[]) => void;
		const promise = new Promise<string[]>((res) => {
			resolve = res;
		});
		return { promise, resolve };
	})();
	context.control.mockReturnValue({
		onCapabilities: (listener: (values: string[]) => void) => {
			listener(['keeppeek.stored-media']);
			return () => {};
		},
		onAccessState: (listener: (value: { status: 'authenticated'; session: null }) => void) => {
			listener({ status: 'authenticated', session: null });
			return () => {};
		},
		getCameras: async () => [
			{ id: 'front-door', name: 'Front Door', profiles: [{ stream: 'sub', encoding: 'H264' }] }
		],
		getHealth: async () => null,
		getRecordingDates: async () => pendingDates.promise,
		getRecordingsInRange: async () => [{ segments: [], events: [] }],
		queryStoredTimeline: async () => ({ ranges: [], events: [] }),
		openStoredMedia: vi.fn()
	});
	try {
		await page.viewport(1280, 800);
		window.history.replaceState(null, '', '/keep?camera=front-door&stream=sub');
		const view = await render(Keep);
		await expect
			.element(page.getByRole('status', { name: 'Loading recordings' }), { timeout: 10_000 })
			.toBeVisible();
		pendingDates.resolve(['2026-10-15']);
		await expect
			.element(page.getByRole('combobox', { name: 'Recording date' }), { timeout: 10_000 })
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Previous recorded day' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Next recorded day' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Refresh recordings' })).toBeVisible();
		await view.unmount();
	} finally {
		pendingDates.resolve([]);
		window.history.replaceState(null, '', original);
	}
});
