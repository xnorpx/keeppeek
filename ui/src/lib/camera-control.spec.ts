import { describe, expect, it } from 'vitest';
import type { CameraListItem } from './types';
import {
	canToggleHardwareSleep,
	hardwareSleepPrivacyPatch,
	presentCameraControl,
	supportsHardwareSleep
} from './camera-control';

function camera(
	ptz: boolean,
	overrides: Partial<Pick<CameraListItem, 'manufacturer' | 'model'>> & { imaging?: boolean } = {}
): CameraListItem {
	return {
		id: 'front-door',
		ip: '192.0.2.1',
		name: 'Front Door',
		manufacturer: overrides.manufacturer ?? null,
		model: overrides.model ?? null,
		firmware_version: null,
		is_reolink: false,
		capabilities: {
			ptz,
			audio: false,
			events: false,
			recording: true,
			analytics: false,
			imaging: overrides.imaging ?? false,
			two_way_audio: false
		},
		profiles: []
	};
}

describe('Camera control presentation', () => {
	it('omits PTZ when the camera does not report support', () => {
		expect(presentCameraControl(camera(false), true)).toEqual({
			showPtz: false,
			commandAvailable: false,
			reason: null
		});
	});

	it('shows hardware evidence but disables commands without a browser transport', () => {
		expect(presentCameraControl(camera(true), false)).toEqual({
			showPtz: true,
			commandAvailable: false,
			reason: 'PTZ reported · browser control transport unavailable'
		});
	});

	it('enables commands only when both hardware and transport are available', () => {
		expect(presentCameraControl(camera(true), true)).toEqual({
			showPtz: true,
			commandAvailable: true,
			reason: null
		});
	});

	it('supports hardware sleep only for Tapo cameras with imaging capability', () => {
		expect(supportsHardwareSleep(camera(false, { manufacturer: 'TP-Link', imaging: true }))).toBe(
			true
		);
		expect(supportsHardwareSleep(camera(false, { model: 'Tapo C200', imaging: true }))).toBe(true);
		expect(supportsHardwareSleep(camera(false, { manufacturer: 'TP-Link', imaging: false }))).toBe(
			false
		);
		expect(
			canToggleHardwareSleep(camera(false, { manufacturer: 'TP-Link', imaging: false }), false)
		).toBe(false);
		expect(
			canToggleHardwareSleep(camera(false, { manufacturer: 'TP-Link', imaging: false }), true)
		).toBe(true);
		expect(supportsHardwareSleep(camera(false, { manufacturer: 'Dahua', imaging: true }))).toBe(
			false
		);
		expect(supportsHardwareSleep(camera(false, { manufacturer: 'Reolink', imaging: true }))).toBe(
			false
		);
	});

	it('builds sleep and wake privacy patches', () => {
		expect(hardwareSleepPrivacyPatch(true)).toEqual({
			operation: 'set',
			value: {
				enabled: true,
				timezone: 'UTC',
				windows: [
					{ weekdays: [1, 2, 3, 4, 5, 6, 7], start: '00:00', end: '12:00' },
					{ weekdays: [1, 2, 3, 4, 5, 6, 7], start: '12:00', end: '00:00' }
				],
				temporary_override: null,
				keep_camera_connected: false
			}
		});
		expect(hardwareSleepPrivacyPatch(false)).toEqual({ operation: 'clear' });
	});
});
