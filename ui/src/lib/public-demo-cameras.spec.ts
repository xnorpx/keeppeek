import { describe, expect, test } from 'vitest';
import {
	PUBLIC_DEMO_CAMERAS,
	addPublicDemoCameras,
	formatPublicDemoSummary,
	publicDemoCameraUpdate
} from './public-demo-cameras';

describe('public demo cameras', () => {
	test('defines unique IPv4 addresses and rtsp URLs for every demo camera', () => {
		expect(PUBLIC_DEMO_CAMERAS.length).toBeGreaterThanOrEqual(1);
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
			expect(update.sub_rtsp_url).toBeNull();
		}
	});

	test('skips already configured IPs and isolates individual failures', async () => {
		const savedIps: string[] = [];
		const progressSteps: number[] = [];
		const first = PUBLIC_DEMO_CAMERAS[0]!;
		const second = {
			name: 'Synthetic Failing Demo',
			ip: '192.0.2.40',
			rtspUrl: 'rtsp://192.0.2.40/stream',
			location: 'Test'
		};
		const third = {
			name: 'Synthetic Demo',
			ip: '192.0.2.50',
			rtspUrl: 'rtsp://192.0.2.50/stream',
			location: 'Test'
		};
		const cameras = [first, second, third];

		const result = await addPublicDemoCameras(
			new Set([first.ip]),
			async (ip) => {
				if (ip === second.ip) {
					throw new Error('simulated failure');
				}
				savedIps.push(ip);
			},
			(progress) => progressSteps.push(progress.completed),
			cameras
		);

		expect(result.skipped).toEqual([first.name]);
		expect(result.failed).toEqual([{ name: second.name, error: 'simulated failure' }]);
		expect(result.added).toEqual([third.name]);
		expect(savedIps).toEqual([third.ip]);
		expect(progressSteps.at(-1)).toBe(cameras.length);
		expect(formatPublicDemoSummary(result)).toContain('Added 1 free demo camera');
		expect(formatPublicDemoSummary(result)).toContain('already configured');
		expect(formatPublicDemoSummary(result)).toContain('1 failed');
	});

	test('adds all built-in demo cameras by default and supports custom subsets', async () => {
		const defaultSavedIps: string[] = [];
		const defaultResult = await addPublicDemoCameras(new Set(), async (ip) => {
			defaultSavedIps.push(ip);
		});
		expect(defaultResult.added).toEqual(PUBLIC_DEMO_CAMERAS.map((camera) => camera.name));
		expect(defaultSavedIps).toEqual(PUBLIC_DEMO_CAMERAS.map((camera) => camera.ip));

		const savedIps: string[] = [];
		const picked = PUBLIC_DEMO_CAMERAS.slice(0, 1);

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
