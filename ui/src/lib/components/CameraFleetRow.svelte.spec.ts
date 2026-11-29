import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { CameraFleetPresentation } from '$lib/camera-fleet';
import type { CameraListItem } from '$lib/types';
import '../../app.css';
import CameraFleetRow from './CameraFleetRow.svelte';

const camera: CameraListItem = {
	id: '192.168.137.15',
	ip: '192.168.137.15',
	name: 'Backyard Deck',
	manufacturer: 'Annke',
	model: 'NC800',
	firmware_version: null,
	is_reolink: false,
	profiles: []
};

const presentation: CameraFleetPresentation = {
	state: 'healthy',
	statusDetail: 'Connected',
	transport: 'RTSP',
	transportDetail: 'TCP',
	streams: ['Main H265'],
	recording: 'Recording',
	recordingState: 'healthy',
	throughput: '4.2 Mbps',
	gbPerDay: '45.0 GB'
};

describe('CameraFleetRow', () => {
	it('exposes a >=44px camera link target on mobile and renders lastEvent when supplied', async () => {
		await page.viewport(390, 844);
		const mobileView = await render(CameraFleetRow, {
			props: {
				camera,
				presentation,
				selected: false,
				tabindex: 0,
				onselect: vi.fn(),
				onfocus: vi.fn(),
				onkeydown: vi.fn()
			}
		});

		const link = mobileView.container.querySelector<HTMLAnchorElement>(
			'[data-fleet-focus="192.168.137.15"]'
		)!;
		expect(link.getBoundingClientRect().height).toBeGreaterThanOrEqual(44);
		await mobileView.unmount();

		await page.viewport(1440, 900);
		const desktopView = await render(CameraFleetRow, {
			props: {
				camera,
				presentation,
				selected: false,
				tabindex: 0,
				lastEvent: { label: 'person', timestampMs: Date.now() - 120_000 },
				onselect: vi.fn(),
				onfocus: vi.fn(),
				onkeydown: vi.fn()
			}
		});
		await expect.element(page.getByText('2m ago', { exact: true })).toBeVisible();
		await expect.element(page.getByText('person', { exact: true })).toBeVisible();
		await desktopView.unmount();
	});
});
