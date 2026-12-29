import type { Page } from '@playwright/test';
import { fetchLiveRecordingCoverage } from './live-recording-coverage';

const DAY_MS = 86_400_000;

export function selectSeekableMomentMs(startMs: number, endMs: number): number {
	// Keep playback inside one UTC day when the seeded recording straddles UTC midnight.
	const startDayEndMs = Math.floor(startMs / DAY_MS + 1) * DAY_MS;
	const firstDayDurationMs = Math.min(endMs, startDayEndMs) - startMs;
	const secondDayDurationMs = Math.min(Math.max(0, endMs - startDayEndMs), DAY_MS);
	const sliceStartMs = secondDayDurationMs > firstDayDurationMs ? startDayEndMs : startMs;
	return sliceStartMs + 1_000;
}

export async function openSeekableRecording(page: Page) {
	const coverage = await fetchLiveRecordingCoverage(page, null, {
		search: 'e2e-h264',
		stream: 'sub'
	});
	const camera = coverage.cameras.find((entry) => entry.camera_name === 'e2e-h264');
	const stream = camera?.streams.find((entry) => entry.stream_id === 'sub');
	// The live edge can end after a single frame. Use the seeded substream for playback.
	const recording = stream?.ranges.find((range) => range.end_ms - range.start_ms >= 10_000);
	if (!camera || !recording) throw new Error('The fixture needs ten seconds of recorded video.');
	const at = selectSeekableMomentMs(recording.start_ms, recording.end_ms);
	const date = new Date(at).toISOString().slice(0, 10);
	await page.goto(
		`/keep?camera=${encodeURIComponent(camera.camera_id)}&stream=sub&at=${at}&date=${date}`
	);
}
