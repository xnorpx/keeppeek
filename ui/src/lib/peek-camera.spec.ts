import { describe, expect, it } from 'vitest';
import type { CameraHealth, CameraHealthDimensions, CameraListItem, StreamHealth } from './types';
import {
	cameraUiHref,
	isBatteryCamera,
	isBatterySleeping,
	peekCameraStateColorClass,
	presentPeekCamera
} from './peek-camera';

const camera: CameraListItem = {
	id: 'front-door',
	ip: '192.0.2.10',
	name: 'Front Door',
	manufacturer: null,
	model: null,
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
	profiles: []
};

const stream: StreamHealth = {
	type: 'sub',
	fps: 11,
	frames: 86,
	drops: 14,
	updated_at_ms: 1_000,
	report_age_ms: 41_000
};

function health(state: CameraHealth['state'], overrides: Partial<CameraHealth> = {}): CameraHealth {
	return {
		id: camera.id,
		ip: camera.ip,
		name: camera.name!,
		manufacturer: null,
		model: null,
		firmware_version: null,
		state,
		lifecycle: null,
		last_error: null,
		configured_profiles: [],
		streams: [stream],
		...overrides
	};
}

describe('Peek camera presentation', () => {
	it('maps canonical camera states to shared status colors', () => {
		expect(
			(
				[
					'healthy',
					'degraded',
					'stale',
					'reconnecting',
					'offline',
					'starting',
					'stopped',
					'unknown'
				] satisfies CameraHealth['state'][]
			).map(peekCameraStateColorClass)
		).toEqual([
			'bg-healthy',
			'bg-activity',
			'bg-activity',
			'bg-activity',
			'bg-live',
			'bg-text-muted',
			'bg-text-muted',
			'bg-text-muted'
		]);
	});

	it('shows healthy state without inventing recording progress', () => {
		expect(presentPeekCamera(camera, health('healthy'))).toEqual({
			state: 'healthy',
			detail: null,
			fps: 11,
			recording: false
		});
	});

	it('shows recording only from server writer progress', () => {
		expect(
			presentPeekCamera(
				camera,
				health('healthy', {
					dimensions: { recording_progressing: true } as CameraHealthDimensions
				})
			)
		).toMatchObject({ state: 'healthy', recording: true });
	});

	it('derives a degraded frame-drop reason from counters', () => {
		expect(presentPeekCamera(camera, health('degraded'))).toMatchObject({
			state: 'degraded',
			detail: '14% frames dropped',
			fps: 11,
			recording: false
		});
	});

	it('does not reinterpret stale from lifecycle strings', () => {
		expect(
			presentPeekCamera(
				camera,
				health('stale', {
					lifecycle: 'Reconnecting',
					detail: 'Stream health report stale'
				})
			)
		).toMatchObject({
			state: 'stale',
			detail: 'Stream health report stale',
			recording: false
		});
	});

	it('maps offline health to a non-recording failure', () => {
		expect(
			presentPeekCamera(camera, health('offline', { last_error: 'Authentication failed' }))
		).toEqual({
			state: 'offline',
			detail: 'Authentication failed',
			fps: null,
			recording: false
		});
	});

	it('treats unavailable camera evidence as unknown', () => {
		expect(presentPeekCamera(camera, null)).toEqual({
			state: 'unknown',
			detail: 'Camera health evidence is unavailable',
			fps: null,
			recording: false
		});
	});

	it('sanitizes raw Rust debug strings out of degraded tile details', () => {
		expect(
			presentPeekCamera(
				camera,
				health('degraded', {
					last_error:
						'Stream degraded: Some(Ssrc { ssrc: 123 }) seq=Some(Seq { num: 45 }) conn: 0.0.0.0:0'
				})
			)
		).toMatchObject({
			state: 'degraded',
			detail: 'Stream degraded'
		});
		expect(
			presentPeekCamera(
				camera,
				health('degraded', {
					detail: 'Some(Ssrc { ssrc: 1 }) conn: 0.0.0.0:0'
				})
			)
		).toMatchObject({
			state: 'degraded',
			detail: 'Camera stream degraded; recovering'
		});
	});

	it('identifies battery cameras and sleeping state strictly from health evidence', () => {
		expect(isBatteryCamera(null)).toBe(false);
		expect(isBatterySleeping(null)).toBe(false);
		expect(
			isBatteryCamera(
				health('healthy', {
					dimensions: {
						battery_configured: false,
						battery_sleeping: null
					} as CameraHealthDimensions
				})
			)
		).toBe(false);
		expect(
			isBatteryCamera(
				health('healthy', {
					dimensions: {
						battery_configured: true,
						battery_sleeping: false
					} as CameraHealthDimensions
				})
			)
		).toBe(true);
		expect(isBatterySleeping(health('stopped', { reason: 'battery_sleeping' }))).toBe(true);
		expect(isBatteryCamera(health('stopped', { reason: 'battery_sleeping' }))).toBe(true);
		expect(
			isBatterySleeping(
				health('stopped', {
					dimensions: { battery_configured: true, battery_sleeping: true } as CameraHealthDimensions
				})
			)
		).toBe(true);
	});

	it('suppresses default http:// UI links for reo-proto UDP cameras unless explicit ports or non-default http(s) web_url exist', () => {
		expect(cameraUiHref(null)).toBeNull();
		expect(cameraUiHref({ ip: '192.0.2.35', backend: 'reo-proto', transport: 'udp' })).toBeNull();
		expect(
			cameraUiHref({
				ip: '192.0.2.35',
				backend: 'reo-proto',
				transport: 'udp',
				web_url: 'http://192.0.2.35',
				ports: { http: null, https: null }
			})
		).toBeNull();
		expect(
			cameraUiHref({
				ip: '192.0.2.35',
				backend: 'reo-proto',
				transport: 'udp',
				web_url: 'http://192.0.2.35',
				ports: { http: 80, https: null }
			})
		).toBe('http://192.0.2.35');
		expect(
			cameraUiHref({
				ip: '192.0.2.35',
				backend: 'reo-proto',
				transport: 'udp',
				web_url: 'https://cam.local'
			})
		).toBe('https://cam.local');
		expect(
			cameraUiHref({
				ip: '192.0.2.35',
				backend: 'reo-proto',
				transport: 'udp',
				web_url: 'javascript:alert(1)'
			})
		).toBeNull();
		expect(cameraUiHref({ ip: '192.0.2.10', backend: 'retina', transport: 'tcp' })).toBe(
			'http://192.0.2.10'
		);
		expect(cameraUiHref({ ip: 'fd00::10', backend: 'retina', transport: 'tcp' })).toBe(
			'http://[fd00::10]'
		);
	});
});
