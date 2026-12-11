import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { CameraListItem } from '$lib/types';
import '../../app.css';

const clientMock = vi.hoisted(() => ({
	queryStoredTimeline: vi.fn(),
	searchEventMetadata: vi.fn()
}));

vi.mock('$lib/control-context', () => ({
	useControlClient: () => clientMock
}));

import KeepSwimlanes from './KeepSwimlanes.svelte';

function cameraItem(id = 'front-door', name = 'Front Door'): CameraListItem {
	return {
		id,
		ip: '192.0.2.10',
		name,
		manufacturer: 'ONVIF',
		model: 'Model 1',
		firmware_version: null,
		is_reolink: false,
		capabilities: {
			ptz: false,
			audio: false,
			events: true,
			recording: true,
			analytics: false,
			imaging: false,
			two_way_audio: false
		},
		profiles: [
			{
				name: 'Main',
				stream: 'main',
				encoding: 'h264',
				resolution: '640x360',
				framerate: 25,
				bitrate_kbps: 8_000
			}
		]
	};
}

describe('KeepSwimlanes', () => {
	afterEach(() => {
		clientMock.queryStoredTimeline.mockReset();
		clientMock.searchEventMetadata.mockReset();
	});

	it('surfaces a load error alert instead of empty state when lane queries fail', async () => {
		clientMock.queryStoredTimeline.mockRejectedValue(new Error('Stored timeline query timed out.'));
		clientMock.searchEventMetadata.mockResolvedValue({ hits: [], nextPageToken: '' });

		await render(KeepSwimlanes, {
			cameras: [cameraItem()],
			selectedCameraId: 'front-door',
			date: '2026-08-18',
			anchorMs: Date.parse('2026-08-18T06:15:00Z'),
			playheadMs: null,
			onselect: vi.fn()
		});

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Stored timeline query timed out.');
		await expect.element(page.getByText('No camera lanes available.')).not.toBeInTheDocument();
	});

	it('clears stale lanes on failed reload and recovers on a subsequent successful date load', async () => {
		const date1 = '2026-08-18';
		const date2 = '2026-08-17';
		const start1 = Date.parse(`${date1}T06:00:00Z`);
		clientMock.queryStoredTimeline.mockResolvedValueOnce({
			ranges: [
				{
					sourceId: 'front-door',
					streamId: 'main',
					startMs: start1,
					endMs: start1 + 600_000
				}
			],
			events: [],
			attachments: new Map()
		});
		clientMock.searchEventMetadata.mockResolvedValue({ hits: [], nextPageToken: '' });

		const rendered = await render(KeepSwimlanes, {
			cameras: [cameraItem()],
			selectedCameraId: 'front-door',
			date: date1,
			anchorMs: start1 + 300_000,
			playheadMs: null,
			onselect: vi.fn()
		});

		await expect.element(page.getByText('Front Door')).toBeVisible();

		clientMock.queryStoredTimeline.mockRejectedValueOnce(
			new Error('WebRTC control connection closed.')
		);
		await rendered.rerender({
			cameras: [cameraItem()],
			selectedCameraId: 'front-door',
			date: date2,
			anchorMs: Date.parse(`${date2}T06:00:00Z`),
			playheadMs: null,
			onselect: vi.fn()
		});

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('WebRTC control connection closed.');
		expect(document.querySelector('[data-swimlane="front-door"]')).toBeNull();

		clientMock.queryStoredTimeline.mockResolvedValueOnce({
			ranges: [
				{
					sourceId: 'front-door',
					streamId: 'main',
					startMs: start1,
					endMs: start1 + 600_000
				}
			],
			events: [],
			attachments: new Map()
		});
		await rendered.rerender({
			cameras: [cameraItem()],
			selectedCameraId: 'front-door',
			date: date1,
			anchorMs: start1 + 300_000,
			playheadMs: null,
			onselect: vi.fn()
		});

		await expect.element(page.getByText('Front Door')).toBeVisible();
		expect(document.querySelector('[role="alert"]')).toBeNull();
	});
});
