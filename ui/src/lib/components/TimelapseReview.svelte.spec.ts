import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import TimelapseReview from './TimelapseReview.svelte';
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
});
