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

		vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
		try {
			const view = await render(KeepExportPanel, {
				props: {
					sourceId: 'cam-1',
					sourceName: 'Front Door',
					segment,
					bitrateKbps: 2048,
					jobPresentation: true
				}
			});
			try {
				await vi.advanceTimersByTimeAsync(0);
				await vi.advanceTimersByTimeAsync(750);
				expect(getExport).toHaveBeenCalledTimes(1);
				expect(view.container.querySelector('[role="alert"]')?.textContent).toContain(
					'Gateway temporarily unavailable'
				);

				await vi.advanceTimersByTimeAsync(750);
				expect(getExport).toHaveBeenCalledTimes(2);
				expect(view.container.querySelector('[role="alert"]')).toBeNull();

				await vi.advanceTimersByTimeAsync(750);
				expect(getExport).toHaveBeenCalledTimes(3);
				expect(view.container.textContent).toContain('Your file is ready');
				expect(view.container.querySelector('[role="alert"]')).toBeNull();

				const settledCount = getExport.mock.calls.length;
				await vi.advanceTimersByTimeAsync(1_500);
				expect(getExport.mock.calls.length).toBe(settledCount);
			} finally {
				await view.unmount();
			}
		} finally {
			vi.useRealTimers();
		}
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

	it('formats and parses local evening ranges crossing UTC midnight and rejects nonexistent spring-forward times', async () => {
		const createExport = vi.fn().mockResolvedValue(makeJob());
		context.control.mockReturnValue({
			listExports: vi.fn().mockResolvedValue([]),
			getExport: vi.fn(),
			createExport,
			cancelExport: vi.fn(),
			retryExport: vi.fn(),
			downloadExport: vi.fn()
		});

		// Evening PDT on 2026-08-18 (22:00..22:05 PDT = 2026-08-19T05:00..05:05Z)
		const eveningStartMs = Date.parse('2026-08-19T05:00:00Z');
		const eveningEndMs = Date.parse('2026-08-19T05:05:00Z');
		const eveningSegment: RecordingSegment = {
			...segment,
			date: '2026-08-19',
			hour: '05',
			start_time_ms: eveningStartMs,
			end_time_ms: eveningEndMs,
			duration_ms: eveningEndMs - eveningStartMs
		};

		const eveningView = await render(KeepExportPanel, {
			props: {
				sourceId: 'cam-1',
				sourceName: 'Front Door',
				segment: eveningSegment,
				bitrateKbps: 2048,
				timeZone: 'America/Los_Angeles'
			}
		});

		const fromInput = page.getByLabelText(/FROM \(PDT \/ UTC-7\)/i);
		const toInput = page.getByLabelText(/TO \(PDT \/ UTC-7\)/i);
		await expect.element(fromInput).toHaveValue('22:00:00');
		await expect.element(toInput).toHaveValue('22:02:00');

		await fromInput.fill('22:01:00');
		await expect
			.element(eveningView.container.querySelector('[data-keep-export]') as HTMLElement)
			.toHaveAttribute('data-export-start-ms', String(Date.parse('2026-08-19T05:01:00Z')));
		await eveningView.unmount();

		// Spring-forward day 2026-03-08 America/Los_Angeles: 02:30 does not exist!
		const springSegment: RecordingSegment = {
			...segment,
			date: '2026-03-08',
			hour: '09',
			start_time_ms: Date.parse('2026-03-08T09:00:00Z'), // 01:00 PST
			end_time_ms: Date.parse('2026-03-08T11:00:00Z'), // 04:00 PDT
			duration_ms: 2 * 3_600_000
		};
		const springView = await render(KeepExportPanel, {
			props: {
				sourceId: 'cam-1',
				sourceName: 'Front Door',
				segment: springSegment,
				bitrateKbps: 2048,
				timeZone: 'America/Los_Angeles'
			}
		});
		const springFrom = page.getByLabelText(/FROM \(/i);
		await springFrom.fill('02:30:00');
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent(
				'02:30:00 does not exist on 2026-03-08 in America/Los_Angeles due to daylight saving time.'
			);
		await springView.unmount();

		// Fall-back day 2026-11-01 America/Los_Angeles: repeated 01:xx exposes -07:00 and -08:00 disambiguation!
		const foldSegment: RecordingSegment = {
			...segment,
			date: '2026-11-01',
			hour: '08',
			start_time_ms: Date.parse('2026-11-01T08:00:00Z'), // 01:00 -07:00
			end_time_ms: Date.parse('2026-11-01T09:30:00Z'), // 01:30 -08:00
			duration_ms: 90 * 60_000
		};
		const foldView = await render(KeepExportPanel, {
			props: {
				sourceId: 'cam-1',
				sourceName: 'Front Door',
				segment: foldSegment,
				rangeStartMs: Date.parse('2026-11-01T08:59:30Z'), // 01:59:30 -07:00
				rangeEndMs: Date.parse('2026-11-01T09:00:30Z'), // 01:00:30 -08:00 (60s across the fold!)
				bitrateKbps: 2048,
				timeZone: 'America/Los_Angeles'
			}
		});
		const fromGroup = page.getByRole('group', { name: 'FROM DST occurrence' });
		const toGroup = page.getByRole('group', { name: 'TO DST occurrence' });
		await expect.element(fromGroup).toBeVisible();
		await expect.element(toGroup).toBeVisible();
		await expect
			.element(fromGroup.getByRole('button', { name: '-07:00', exact: true }))
			.toHaveAttribute('aria-pressed', 'true');
		await expect
			.element(toGroup.getByRole('button', { name: '-08:00', exact: true }))
			.toHaveAttribute('aria-pressed', 'true');

		const foldFrom = page.getByLabelText(/FROM \(/i);
		await foldFrom.fill('01:00:10 -08:00');
		await expect
			.element(foldView.container.querySelector('[data-keep-export]') as HTMLElement)
			.toHaveAttribute('data-export-start-ms', String(Date.parse('2026-11-01T09:00:10Z')));

		await fromGroup.getByRole('button', { name: '-07:00', exact: true }).click();
		await expect
			.element(foldView.container.querySelector('[data-keep-export]') as HTMLElement)
			.toHaveAttribute('data-export-start-ms', String(Date.parse('2026-11-01T08:00:10Z')));
		await foldView.unmount();
	});

	it('keeps Board 29 jobPresentation pinned to UTC without appending a zone badge while normal job ranges display the active zone', async () => {
		const runningJob = makeJob({
			sourceId: 'back-yard',
			requestedStartMs: Date.parse('2026-08-18T06:11:48Z'),
			requestedEndMs: Date.parse('2026-08-18T06:14:20Z'),
			status: 'running',
			progress: 0.62
		});
		context.control.mockReturnValue({
			listExports: vi.fn().mockResolvedValue([runningJob]),
			getExport: vi.fn().mockResolvedValue(runningJob),
			createExport: vi.fn(),
			cancelExport: vi.fn(),
			retryExport: vi.fn(),
			downloadExport: vi.fn()
		});

		const boardView = await render(KeepExportPanel, {
			props: {
				sourceId: 'back-yard',
				sourceName: 'Back Yard',
				segment,
				bitrateKbps: 6_200,
				jobPresentation: true,
				timeZone: 'America/Los_Angeles'
			}
		});
		await expect
			.element(page.getByText('18 Aug 06:11:48 → 06:14:20', { exact: true }))
			.toBeVisible();
		expect(boardView.container.textContent).not.toContain('UTC');
		expect(boardView.container.textContent).not.toContain('PDT');
		await boardView.unmount();

		const liveView = await render(KeepExportPanel, {
			props: {
				sourceId: 'back-yard',
				sourceName: 'Back Yard',
				segment,
				bitrateKbps: 6_200,
				timeZone: 'America/Los_Angeles'
			}
		});
		await expect
			.element(page.getByText('17 Aug 23:11:48 → 23:14:20 PDT / UTC-7', { exact: true }))
			.toBeVisible();
		await liveView.unmount();
	});
});
