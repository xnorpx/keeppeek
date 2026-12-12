import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import RecordingCoverageDetail from './RecordingCoverageDetail.svelte';
import type { CameraRecordingCoverage } from '$lib/types';

describe('RecordingCoverageDetail', () => {
	it('fits compact UTC metric sub-labels inside 4-column desktop cards without clipping', async () => {
		await page.viewport(1440, 900);
		const nowMs = Date.UTC(2026, 11, 12, 3, 52, 11);
		const camera: CameraRecordingCoverage = {
			camera_id: '192.168.137.121',
			camera_name: 'Deck',
			groups: [],
			policy: 'event-boost',
			state: 'healthy',
			recording_requested: true,
			health_href: '/system-health/camera/192.168.137.121',
			streams: [
				{
					stream_id: 'sub',
					recording_stream_id: '192.168.137.121:sub',
					recording_requested: true,
					writer_state: 'progressing',
					coverage_percent: 82.66,
					selected_coverage_ms: 71_400_000,
					playable_fragments: 100,
					gap_count: 3,
					largest_gap_ms: 946_000,
					oldest_retained_at_ms: Date.UTC(2026, 11, 2, 8, 32, 15),
					newest_retained_at_ms: Date.UTC(2026, 11, 12, 3, 36, 56),
					effective_retention_ms: 540_000_000,
					recording_bytes: 41_000_000_000,
					estimated_bytes_per_day: 5_410_000_000,
					last_frame_at_ms: nowMs - 7_000,
					last_write_at_ms: nowMs - 95_000,
					last_finalize_at_ms: nowMs - 736_000,
					last_catalog_commit_at_ms: nowMs - 736_000,
					ranges: [],
					range_count: 0,
					bucket_ms: 3_600_000,
					buckets: [],
					detail_truncated: false,
					gaps: []
				}
			]
		};

		const wrapper = document.createElement('div');
		wrapper.style.width = '540px';
		document.body.append(wrapper);

		const view = await render(RecordingCoverageDetail, {
			target: wrapper,
			props: {
				camera,
				windowStartMs: nowMs - 86_400_000,
				windowEndMs: nowMs,
				nowMs
			}
		});

		await document.fonts.ready;
		const labels = [...wrapper.querySelectorAll<HTMLElement>('p.truncate')];
		expect(labels.length).toBeGreaterThanOrEqual(8);
		for (const label of labels) {
			expect(label.scrollWidth).toBeLessThanOrEqual(label.clientWidth + 1);
		}
		expect(wrapper.textContent).toContain('03:52:04 UTC');
		expect(wrapper.textContent).toContain('08:32:15 UTC');
		const firstMetric = wrapper.querySelector<HTMLElement>('[title*="UTC"]');
		expect(firstMetric?.getAttribute('title')).toContain('UTC');

		await view.unmount();
		wrapper.remove();
	});
});
