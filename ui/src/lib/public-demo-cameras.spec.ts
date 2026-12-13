import { describe, expect, test } from 'vitest';
import {
	PUBLIC_DEMO_CAMERAS,
	addPublicDemoCameras,
	formatPublicDemoSummary,
	publicDemoCameraUpdate
} from './public-demo-cameras';

describe('public demo cameras', () => {
	test('defines unique IPv4 addresses and rtsp URLs for every demo camera', () => {
		expect(PUBLIC_DEMO_CAMERAS.length).toBeGreaterThanOrEqual(5);
		const ips = new Set<string>();
		for (const camera of PUBLIC_DEMO_CAMERAS) {
			expect(camera.name.trim().length).toBeGreaterThan(0);
			expect(camera.ip).toMatch(/^\d{1,3}(\.\d{1,3}){3}$/);
			expect(camera.rtspUrl.startsWith('rtsp://')).toBe(true);
			expect(ips.has(camera.ip)).toBe(false);
			ips.add(camera.ip);

			const update = publicDemoCameraUpdate(camera);
			expect(update.backend).toBe('retina');
			expect(update.transport).toBe('tcp');
			expect(update.recording_mode).toBe('event-only');
			expect(update.main_rtsp_url).toBe(camera.rtspUrl);
			expect(update.sub_rtsp_url).toBe(camera.rtspUrl);
		}
	});

	test('skips already configured IPs and isolates individual failures', async () => {
		const savedIps: string[] = [];
		const progressSteps: number[] = [];
		const first = PUBLIC_DEMO_CAMERAS[0]!;
		const second = PUBLIC_DEMO_CAMERAS[1]!;

		const result = await addPublicDemoCameras(
			new Set([first.ip]),
			async (ip) => {
				if (ip === second.ip) {
					throw new Error('simulated failure');
				}
				savedIps.push(ip);
			},
			(progress) => progressSteps.push(progress.completed)
		);

		expect(result.skipped).toEqual([first.name]);
		expect(result.failed).toEqual([{ name: second.name, error: 'simulated failure' }]);
		expect(result.added.length).toBe(PUBLIC_DEMO_CAMERAS.length - 2);
		expect(savedIps).not.toContain(first.ip);
		expect(savedIps).not.toContain(second.ip);
		expect(progressSteps.at(-1)).toBe(PUBLIC_DEMO_CAMERAS.length);
		expect(formatPublicDemoSummary(result)).toContain('already configured');
		expect(formatPublicDemoSummary(result)).toContain('1 failed');
	});

	test('adds only the selected subset when custom cameras are passed', async () => {
		const savedIps: string[] = [];
		const picked = PUBLIC_DEMO_CAMERAS.slice(0, 2);

		const result = await addPublicDemoCameras(
			new Set(),
			async (ip) => {
				savedIps.push(ip);
			},
			undefined,
			picked
		);

		expect(result.added).toEqual(picked.map((camera) => camera.name));
		expect(savedIps).toEqual(picked.map((camera) => camera.ip));
	});
});
