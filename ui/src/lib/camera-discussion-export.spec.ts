import { describe, expect, it } from 'vitest';
import {
	buildCameraDiscussionDraft,
	buildGitHubDiscussionUrl,
	formatCameraDiscussionMarkdown,
	sanitizeRtspUrlForDiscussion
} from './camera-discussion-export';
import type { CameraHealth, CameraListItem, CameraSettings } from './types';

function makeReolinkCamera(): CameraListItem {
	return {
		id: '192.168.1.42',
		ip: '192.168.1.42',
		name: 'Front Porch',
		manufacturer: 'Reolink',
		model: 'RLC-811A',
		firmware_version: 'v3.1.0.2356',
		serial_number: 'SENSITIVE-SERIAL-999',
		mac_address: 'AA:BB:CC:DD:EE:FF',
		is_reolink: true,
		backend: 'reo-proto',
		transport: 'tcp',
		capabilities: {
			ptz: false,
			audio: true,
			events: true,
			recording: true,
			analytics: true,
			imaging: true,
			two_way_audio: true
		},
		profiles: [
			{
				name: 'main',
				stream: 'main',
				encoding: 'H265',
				resolution: '3840x2160',
				framerate: 25,
				audio: { encoding: 'AAC', sample_rate: 16000, bitrate_kbps: 64 }
			}
		]
	};
}

function makeReolinkSettings(): CameraSettings {
	return {
		id: '192.168.1.42',
		ip: '192.168.1.42',
		display_name: 'Front Porch',
		manufacturer_override: null,
		username_configured: true,
		password_configured: true,
		onvif_port: null,
		http_port: null,
		main_rtsp_url: 'rtsp://admin:SuperSecretPass@192.168.1.42:554/h264Preview_01_main',
		sub_rtsp_url: 'rtsp://admin:SuperSecretPass@192.168.1.42:554/h264Preview_01_sub',
		uid_configured: true,
		backend: 'reo-proto',
		transport: 'tcp',
		record_generic_motion_events: false,
		recording_mode: 'event-boost',
		event_recording_duration_secs: 30,
		health: 'healthy',
		model: 'RLC-811A'
	};
}

function makeHealthyCameraHealth(): CameraHealth {
	return {
		id: '192.168.1.42',
		ip: '192.168.1.42',
		name: 'Front Porch',
		manufacturer: 'Reolink',
		model: 'RLC-811A',
		firmware_version: 'v3.1.0.2356',
		backend: 'reo-proto',
		transport: 'tcp',
		state: 'healthy',
		lifecycle: 'running',
		last_error: null,
		configured_profiles: [],
		streams: [{ type: 'video_main', frames: 120, updated_at_ms: 1000, report_age_ms: 10 }],
		dimensions: {
			configured: true,
			expected: true,
			configured_video_streams: 2,
			connected_video_streams: 2,
			reporting_video_streams: 2,
			fresh_video_streams: 2,
			decodable_video_streams: 2,
			configured_video_stream_ids: ['main', 'sub'],
			connected_video_stream_ids: ['main', 'sub'],
			reporting_video_stream_ids: ['main', 'sub'],
			fresh_video_stream_ids: ['main', 'sub'],
			decodable_video_stream_ids: ['main', 'sub'],
			transport_connected: true,
			latest_report_at_ms: 1000,
			report_age_ms: 10,
			frames_fresh: true,
			decodable: true,
			recent_reconnects: 0,
			recent_drops: 0,
			recent_errors: 0,
			recording_requested: true,
			recording_video_streams: 1,
			recording_streams_progressing: 1,
			recording_video_stream_ids: ['sub'],
			recording_progressing_stream_ids: ['sub'],
			recording_progressing: true,
			recording_progress_age_ms: 10,
			session_duration_ms: 60_000,
			recorded_main_duration_ms: 0,
			recorded_sub_duration_ms: 60_000,
			recorded_total_duration_ms: 60_000,
			battery_configured: false,
			battery_registered: null,
			battery_last_seen_age_ms: null,
			battery_wake_pending_age_ms: null,
			battery_sleeping: false
		}
	};
}

describe('camera discussion export', () => {
	it('builds a sanitized Hardware discussion post with zero private IPs, secrets, or serial numbers', () => {
		const draft = buildCameraDiscussionDraft(
			makeReolinkCamera(),
			makeHealthyCameraHealth(),
			makeReolinkSettings()
		);
		const markdown = formatCameraDiscussionMarkdown(draft);

		expect(draft.cameraName).toBe('Reolink RLC-811A');
		expect(draft.protocol).toBe('reo-proto (TCP)');
		expect(draft.status).toBe('working');
		expect(markdown).toContain('Camera: Reolink RLC-811A');
		expect(markdown).toContain('Protocol: reo-proto (TCP)');
		expect(markdown).toContain('Status: working');
		expect(markdown).toContain('Firmware: v3.1.0.2356');
		expect(markdown).toContain('- [x] Live video');
		expect(markdown).toContain('- [x] Recording');
		expect(markdown).toContain('- [x] Audio');
		expect(markdown).toContain('- [x] Native AI / motion events');
		expect(markdown).toContain('- [x] Browser Talk');
		expect(markdown).toContain('- [ ] PTZ');
		expect(markdown).toContain('Not working: none');
		expect(markdown).toContain('[cameras.reolink_rlc_811a]');
		expect(markdown).toContain('ip = "<camera_ip>"');
		expect(markdown).toContain('username = "{secret:CAMERA_USERNAME}"');
		expect(markdown).toContain('password = "{secret:CAMERA_PASSWORD}"');
		expect(markdown).toContain('uid = "95270001EXAMPLE0"');
		expect(markdown).toContain(
			'main_rtsp_url = "rtsp://{secret:CAMERA_USERNAME|url}:{secret:CAMERA_PASSWORD|url}@<camera_ip>:554/h264Preview_01_main"'
		);

		expect(markdown).not.toContain('192.168.1.42');
		expect(markdown).not.toContain('SuperSecretPass');
		expect(markdown).not.toContain('SENSITIVE-SERIAL-999');
		expect(markdown).not.toContain('AA:BB:CC:DD:EE:FF');
	});

	it('formats partial and not-working status and explicit not-working feature lists', () => {
		const draft = buildCameraDiscussionDraft(makeReolinkCamera(), null, makeReolinkSettings());
		draft.status = 'partial';
		draft.features.ptz = 'not-working';
		draft.features['browser-talk'] = 'not-working';
		draft.notes = 'Talkback drops on 10.0.0.15.';

		const markdown = formatCameraDiscussionMarkdown(draft);
		expect(markdown).toContain('Status: partial');
		expect(markdown).toContain('Not working: PTZ, Browser Talk');
		expect(markdown).toContain('Notes: Talkback drops on <camera_ip>.');
		expect(markdown).not.toContain('10.0.0.15');
	});

	it('scrubs RTSP credentials and hosts while preserving stream path and query', () => {
		expect(
			sanitizeRtspUrlForDiscussion('rtsp://user1:p@ss@10.20.30.40:554/cam/realmonitor?channel=1')
		).toBe(
			'rtsp://{secret:CAMERA_USERNAME|url}:{secret:CAMERA_PASSWORD|url}@<camera_ip>:554/cam/realmonitor?channel=1'
		);
		expect(sanitizeRtspUrlForDiscussion('rtsp://cam.local:554/stream1')).toBe(
			'rtsp://<camera_ip>:554/stream1'
		);
	});

	it('builds a pre-filled Hardware discussion URL and omits body when exceeding URL budget', () => {
		const draft = buildCameraDiscussionDraft(
			makeReolinkCamera(),
			makeHealthyCameraHealth(),
			makeReolinkSettings()
		);
		const prefill = buildGitHubDiscussionUrl(draft);
		expect(prefill.bodyIncluded).toBe(true);
		const parsed = new URL(prefill.url);
		expect(parsed.origin + parsed.pathname).toBe(
			'https://github.com/xnorpx/keeppeek/discussions/new'
		);
		expect(parsed.searchParams.get('category')).toBe('hardware');
		expect(parsed.searchParams.get('title')).toBe('Reolink RLC-811A');
		expect(parsed.searchParams.get('body')).toContain('ip = "<camera_ip>"');

		const oversized = buildGitHubDiscussionUrl(draft, 'x'.repeat(10_000));
		expect(oversized.bodyIncluded).toBe(false);
		expect(new URL(oversized.url).searchParams.get('body')).toBeNull();
	});

	it('prefills talkback method and codec in discussion notes when evaluated', () => {
		const camera = makeReolinkCamera();
		camera.capabilities = {
			...camera.capabilities!,
			talkback: {
				status: 'supported',
				method: 'reolink_baichuan',
				duplex: 'full_duplex',
				codec: 'ADPCM 16 kHz',
				label: 'Talkback · Reolink Baichuan (ADPCM 16 kHz, full-duplex)',
				reason: 'Reolink Baichuan ADPCM 16 kHz (full-duplex)'
			}
		};
		const draft = buildCameraDiscussionDraft(
			camera,
			makeHealthyCameraHealth(),
			makeReolinkSettings()
		);
		expect(draft.notes).toBe('Talkback: Talkback · Reolink Baichuan (ADPCM 16 kHz, full-duplex)');
	});
});
