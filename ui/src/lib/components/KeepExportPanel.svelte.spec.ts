import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import KeepExportPanel from './KeepExportPanel.svelte';
import type { MediaExportJob } from '$lib/control-client';
import type { RecordingSegment } from '$lib/types';

const context = vi.hoisted(() => ({ control: vi.fn() }));
vi.mock('$lib/control-context', () => ({ useControlClient: context.control }));
vi.mock('$lib/capability-context', async () => {
	const { CapabilityState } = await import('$lib/capability-state.svelte');
	return {
		useCapabilityState: () =>
			new CapabilityState(['keeppeek.media-export.v1', 'keeppeek.recording-maintenance.v1'])
	};
});

const startMs = Date.parse('2026-08-18T06:11:48Z');
const endMs = Date.parse('2026-08-18T06:14:20Z');

const segment: RecordingSegment = {
	stream: 'main',
	date: '2026-08-18',
	hour: '06',
	filename: 'seg-1.mp4',
	url: '/recordings/seg-1.mp4',
	start_time_ms: startMs,
	end_time_ms: endMs,
	duration_ms: endMs - startMs
};

function makeJob(overrides: Partial<MediaExportJob> = {}): MediaExportJob {
	return {
		id: 'export-1',
		sourceId: 'cam-1',
		streamId: 'main',
		requestedStartMs: startMs,
		requestedEndMs: endMs,
		alignedStartMs: startMs,
		status: 'running',
		progress: 0.25,
		bytesWritten: 2_500_000,
		estimatedBytes: 10_000_000,
		fileName: null,
		sha256: null,
		expiresAtMs: null,
		missingRanges: [],
		error: null,
		retryable: false,
		burnInTimestamp: false,
		eventSeed: null,
		...overrides
	};
}

describe('KeepExportPanel', () => {
	it('keeps polling a running export after a transient poll error and clears the error on recovery', async () => {
		let pollCount = 0;
		const getExport = vi.fn(async (jobId: string): Promise<MediaExportJob> => {
			pollCount += 1;
			if (pollCount === 1) throw new Error('Gateway temporarily unavailable');
			if (pollCount === 2) return makeJob({ id: jobId, progress: 0.75, bytesWritten: 7_500_000 });
			return makeJob({
				id: jobId,
				status: 'ready',
				progress: 1,
				bytesWritten: 10_000_000,
				fileName: 'cam-1.mp4'
			});
		});

		context.control.mockReturnValue({
			listExports: vi.fn().mockResolvedValue([makeJob()]),
			getExport,
			createExport: vi.fn(),
			cancelExport: vi.fn(),
			retryExport: vi.fn(),
			downloadExport: vi.fn()
		});

		await render(KeepExportPanel, {
			props: {
				sourceId: 'cam-1',
				sourceName: 'Front Door',
				segment,
				bitrateKbps: 2048,
				jobPresentation: true
			}
		});

		await expect
			.poll(() => getExport.mock.calls.length, { timeout: 8000 })
			.toBeGreaterThanOrEqual(1);
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Gateway temporarily unavailable');

		await expect
			.poll(() => getExport.mock.calls.length, { timeout: 8000 })
			.toBeGreaterThanOrEqual(3);
		await expect.element(page.getByText('Your file is ready', { exact: true })).toBeVisible();
		await expect.element(page.getByRole('alert')).not.toBeInTheDocument();
		const settledCount = getExport.mock.calls.length;
		await new Promise((resolve) => setTimeout(resolve, 900));
		expect(getExport.mock.calls.length).toBe(settledCount);
	});

	it('discards an in-flight createExport result after sourceId changes', async () => {
		const created = Promise.withResolvers<MediaExportJob>();
		const createExport = vi.fn(() => created.promise);
		context.control.mockReturnValue({
			listExports: vi.fn().mockResolvedValue([]),
			getExport: vi.fn(),
			createExport,
			cancelExport: vi.fn(),
			retryExport: vi.fn(),
			downloadExport: vi.fn()
		});

		const view = await render(KeepExportPanel, {
			props: {
				sourceId: 'cam-1',
				sourceName: 'Front Door',
				segment,
				bitrateKbps: 2048
			}
		});

		await page.getByRole('button', { name: 'Create export', exact: true }).click();
		expect(createExport).toHaveBeenCalledTimes(1);

		await view.rerender({
			sourceId: 'cam-2',
			sourceName: 'Back Yard',
			segment,
			bitrateKbps: 2048
		});
		created.resolve(makeJob({ id: 'export-stale', sourceId: 'cam-1' }));
		await Promise.resolve();
		await Promise.resolve();

		expect(view.container.querySelector('[data-export-job="export-stale"]')).toBeNull();
	});
});
