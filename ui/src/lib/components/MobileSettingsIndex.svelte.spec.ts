import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { SanitizedConfig } from '$lib/types';
import MobileSettingsIndex from './MobileSettingsIndex.svelte';

function sampleConfig(estimatedRetentionDays: number | null): SanitizedConfig {
	return {
		host: '127.0.0.1',
		port: 8081,
		camera_count: 1,
		storage: {
			medium_term_path: '/tmp/medium',
			long_term_path: '/tmp/long',
			recording_catalog_path: '/tmp/recordings.db',
			event_thumbnail_path: '/tmp/thumbs',
			event_thumbnail_max_mb: 256,
			short_term_secs: 30,
			medium_term_secs: 300,
			flush_interval_secs: 60,
			write_buffer_bytes: 65536,
			long_term_max_gb: 100
		},
		recording_estimate: {
			estimated_bitrate_bps: 1_000_000,
			bytes_per_day: 10_800_000_000,
			known_streams: 1,
			unknown_streams: 0,
			estimated_retention_days: estimatedRetentionDays
		}
	};
}

describe('MobileSettingsIndex', () => {
	it('formats sub-day estimated retention in hours instead of 0 days', async () => {
		await render(MobileSettingsIndex, {
			props: { config: sampleConfig(0.25) }
		});

		await expect.element(page.getByText('6 hours', { exact: true })).toBeVisible();
		await expect.element(page.getByText('0 days', { exact: true })).not.toBeInTheDocument();
	});

	it('formats multi-day estimated retention in whole days', async () => {
		await render(MobileSettingsIndex, {
			props: { config: sampleConfig(25.4) }
		});

		await expect.element(page.getByText('25 days', { exact: true })).toBeVisible();
	});
});
