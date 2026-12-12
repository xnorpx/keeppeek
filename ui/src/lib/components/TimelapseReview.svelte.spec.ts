import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import TimelapseReview from './TimelapseReview.svelte';
import type { MediaExportJob } from '$lib/control-client';
import type { TimelapsePlanResponse } from '$lib/timelapse-review';

const context = vi.hoisted(() => ({ control: vi.fn() }));
vi.mock('$lib/control-context', () => ({ useControlClient: context.control }));
vi.mock('$lib/capability-context', async () => {
	const { CapabilityState } = await import('$lib/capability-state.svelte');
	return {
		useCapabilityState: () =>
			new CapabilityState(['keeppeek.timelapse.v1', 'keeppeek.timelapse-export.v1'])
	};
});

function planResponse(sampleCount: number): TimelapsePlanResponse {
	return {
		sourceId: 'cam-1',
		streamId: 'sub',
		requestedStartMs: 1_700_000_000_000,
		requestedEndMs: 1_700_003_600_000,
		sourceFingerprint: `fp-${sampleCount}`,
		catalogRevision: 1n,
		estimate: {
			sampleCount,
			gapCount: 0,
			gapDurationMs: 0,
			outputDurationMs: sampleCount * 100,
			estimatedSourceBytes: 1024,
			estimatedOutputBytes: 512,
			requiresConfirmation: false,
			encoderAvailable: true,
			siteTimezone: 'UTC'
		},
		items: [],
		totalSamples: sampleCount,
		nextPageToken: ''
	};
}

describe('TimelapseReview', () => {
	it('serializes planTimelapse calls when presets change before an in-flight RPC resolves', async () => {
		let inFlight = 0;
		let maxConcurrent = 0;
		let resolveFirst!: (value: TimelapsePlanResponse) => void;
		const firstPlan = new Promise<TimelapsePlanResponse>((resolve) => {
			resolveFirst = resolve;
		});
		const calls: Array<{ startMs: number; endMs: number }> = [];
		const planTimelapse = vi.fn(
			async (options: { startMs: number; endMs: number }): Promise<TimelapsePlanResponse> => {
				calls.push({ startMs: options.startMs, endMs: options.endMs });
				inFlight += 1;
				maxConcurrent = Math.max(maxConcurrent, inFlight);
				try {
					if (calls.length === 1) return await firstPlan;
					return planResponse(calls.length * 10);
				} finally {
					inFlight -= 1;
				}
			}
		);
		context.control.mockReturnValue({
			planTimelapse,
			listExports: vi.fn().mockResolvedValue([]),
			fetchTimelapseSampleWindow: vi.fn()
		});

		const { container } = await render(TimelapseReview, {
			props: {
				sourceId: 'cam-1',
				sourceName: 'Deck',
				streamId: 'sub',
				anchorMs: 1_700_003_600_000,
				onseek: vi.fn()
			}
		});

		await expect.poll(() => calls.length).toBe(1);
		await page.getByRole('button', { name: 'Last 15 min' }).click();
		await page.getByRole('button', { name: 'Last hour' }).click();
		expect(calls).toHaveLength(1);
		expect(maxConcurrent).toBe(1);

		resolveFirst(planResponse(5));
		await expect.poll(() => calls.length).toBe(2);
		expect(maxConcurrent).toBe(1);
		await expect
			.poll(() => container.querySelector('[data-timelapse-estimate-samples]')?.textContent?.trim())
			.toBe('20');
		await expect.element(page.getByRole('alert')).not.toBeInTheDocument();
	});

	it('displays sampled frame timestamps in UTC matching Actual range', async () => {
		const sampleTimeMs = Date.UTC(2026, 10, 29, 18, 53, 48, 618);
		const response: TimelapsePlanResponse = {
			...planResponse(1),
			requestedStartMs: Date.UTC(2026, 10, 29, 18, 0, 0),
			requestedEndMs: Date.UTC(2026, 10, 29, 19, 0, 0),
			items: [
				{
					kind: 'sample',
					index: 0,
					requestedTimeMs: sampleTimeMs,
					actualTimeMs: sampleTimeMs,
					recordingId: 'rec-1',
					fragmentSequence: 1n,
					sampleOrdinal: 0,
					sampleToken: new Uint8Array([1]),
					tokenKey: 'tok-1',
					codec: 'h265',
					width: 640,
					height: 360,
					encodedBytes: 2048
				}
			]
		};
		context.control.mockReturnValue({
			planTimelapse: vi.fn().mockResolvedValue(response),
			listExports: vi.fn().mockResolvedValue([]),
			fetchTimelapseSampleWindow: vi.fn()
		});

		const { container } = await render(TimelapseReview, {
			props: {
				sourceId: 'cam-1',
				sourceName: 'Deck',
				streamId: 'sub',
				anchorMs: Date.UTC(2026, 10, 29, 19, 0, 0),
				onseek: vi.fn()
			}
		});

		await expect
			.poll(() => container.querySelector('[data-timelapse-sample-card]')?.textContent ?? '')
			.toContain('18:53:48 UTC');
	});

	it('surfaces invalid custom range validation inline without rejecting loadPlan', async () => {
		const unhandled: unknown[] = [];
		const onUnhandled = (event: PromiseRejectionEvent) => {
			unhandled.push(event.reason);
		};
		window.addEventListener('unhandledrejection', onUnhandled);
		try {
			const planTimelapse = vi.fn().mockResolvedValue(planResponse(5));
			context.control.mockReturnValue({
				planTimelapse,
				listExports: vi.fn().mockResolvedValue([]),
				fetchTimelapseSampleWindow: vi.fn()
			});

			const { container } = await render(TimelapseReview, {
				props: {
					sourceId: 'cam-1',
					sourceName: 'Deck',
					streamId: 'sub',
					anchorMs: Date.UTC(2026, 10, 29, 19, 0, 0),
					onseek: vi.fn()
				}
			});

			await expect.poll(() => planTimelapse.mock.calls.length).toBe(1);
			await page.getByRole('button', { name: 'Custom', exact: true }).click();
			await page.getByLabelText('Start (local)').fill('2026-11-29T19:00');
			await page.getByLabelText('End (local)').fill('2026-11-29T18:00');
			await page.getByRole('button', { name: 'Preview plan' }).click();

			await expect.element(page.getByRole('alert')).toBeVisible();
			expect(
				container.querySelector('[data-timelapse-plan-refresh]')?.hasAttribute('disabled')
			).toBe(false);
			expect(planTimelapse).toHaveBeenCalledTimes(1);
			expect(unhandled).toHaveLength(0);
		} finally {
			window.removeEventListener('unhandledrejection', onUnhandled);
		}
	});

	it('surfaces poll errors, clears them on recovery, serializes cancel, and ignores stale source polling', async () => {
		const startMs = Date.UTC(2026, 10, 29, 18, 0, 0);
		const endMs = Date.UTC(2026, 10, 29, 19, 0, 0);
		const makeTimelapseJob = (overrides: Partial<MediaExportJob> = {}): MediaExportJob => ({
			id: 'tl-job-1',
			sourceId: 'cam-1',
			streamId: 'sub',
			requestedStartMs: startMs,
			requestedEndMs: endMs,
			alignedStartMs: startMs,
			status: 'running',
			progress: 0.2,
			bytesWritten: 1024,
			estimatedBytes: 4096,
			fileName: null,
			sha256: null,
			expiresAtMs: null,
			missingRanges: [],
			error: null,
			retryable: false,
			burnInTimestamp: false,
			eventSeed: null,
			timelapse: {
				sampleCount: 24,
				gapCount: 0,
				outputDurationMs: 2400,
				outputWidth: 1280,
				outputHeight: 720,
				silent: true,
				sourceFingerprint: 'fp-1',
				siteTimezone: 'UTC',
				manifestSchemaVersion: 1,
				manifestFileName: null,
				manifestSha256: null,
				manifestBytes: null
			},
			...overrides
		});

		let pollAttempt = 0;
		const delayedStalePoll = Promise.withResolvers<MediaExportJob>();
		const getExport = vi.fn(async (jobId: string): Promise<MediaExportJob> => {
			pollAttempt += 1;
			if (pollAttempt === 1) throw new Error('Status endpoint unreachable');
			if (pollAttempt === 2) return makeTimelapseJob({ id: jobId, progress: 0.5 });
			return delayedStalePoll.promise;
		});
		const pendingCancel = Promise.withResolvers<MediaExportJob>();
		const cancelExport = vi.fn(() => pendingCancel.promise);

		context.control.mockReturnValue({
			planTimelapse: vi.fn().mockResolvedValue(planResponse(5)),
			listExports: vi.fn().mockResolvedValue([makeTimelapseJob()]),
			getExport,
			cancelExport,
			retryExport: vi.fn(),
			downloadExport: vi.fn(),
			fetchTimelapseSampleWindow: vi.fn()
		});

		const view = await render(TimelapseReview, {
			props: {
				sourceId: 'cam-1',
				sourceName: 'Deck',
				streamId: 'sub',
				anchorMs: endMs,
				onseek: vi.fn()
			}
		});

		await expect
			.poll(() => getExport.mock.calls.length, { timeout: 8000 })
			.toBeGreaterThanOrEqual(1);
		await expect.element(page.getByRole('alert')).toHaveTextContent('Status endpoint unreachable');

		await expect
			.poll(() => getExport.mock.calls.length, { timeout: 8000 })
			.toBeGreaterThanOrEqual(2);
		await expect.element(page.getByText('50%')).toBeVisible();
		await expect.element(page.getByRole('alert')).not.toBeInTheDocument();

		const cancelButton = page.getByRole('button', { name: 'Cancel', exact: true });
		await cancelButton.click();
		await expect.element(cancelButton).toBeDisabled();
		expect(cancelExport).toHaveBeenCalledTimes(1);

		await view.rerender({
			sourceId: 'cam-2',
			sourceName: 'Side',
			streamId: 'sub',
			anchorMs: endMs,
			onseek: vi.fn()
		});
		pendingCancel.resolve(makeTimelapseJob({ status: 'cancelled' }));
		delayedStalePoll.resolve(makeTimelapseJob({ id: 'tl-job-1', progress: 0.9 }));
		await Promise.resolve();
		await Promise.resolve();

		expect(view.container.querySelector('[data-timelapse-cancel-job]')).toBeNull();
	});
});
