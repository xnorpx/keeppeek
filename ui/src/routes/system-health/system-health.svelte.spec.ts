import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import type { ServerHealthResponse } from '$lib/types';

const healthFixture = vi.hoisted(() => ({
	value: null as ServerHealthResponse | null
}));

const livePeerState = vi.hoisted(() => ({
	sessionId: '17291408265213001001' as string | null,
	tracks: {
		'cam-1': {
			trackId: 'cam-1-main',
			cameraId: '192.168.1.28',
			status: 'playing',
			requestedQuality: 'high',
			activeStream: 'main'
		}
	}
}));

vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$lib/control-context', () => ({
	useControlClient: () => ({
		getHealth: vi.fn(async () => healthFixture.value)
	})
}));
vi.mock('$lib/stream-peer-context', () => ({
	useLivePeer: () => livePeerState
}));
vi.mock('$lib/shell-health-context', () => ({
	useShellHealthPublisher: () => vi.fn()
}));

import SystemHealthPage from './+page.svelte';

function createMultiSessionHealth(): ServerHealthResponse {
	return {
		status: 'degraded',
		health_contract_version: 1,
		generated_at_ms: Date.UTC(2026, 10, 29, 6, 0, 0),
		uptime_seconds: 3_600,
		version: '0.4.1',
		totals: {
			configured_cameras: 2,
			connected_cameras: 2,
			fresh_cameras: 2,
			decodable_cameras: 2,
			recording_requested_cameras: 2,
			recording_cameras: 2,
			unknown_cameras: 0,
			configured_video_streams: 2,
			connected_video_streams: 2,
			fresh_video_streams: 2,
			decodable_video_streams: 2,
			recording_requested_video_streams: 2,
			recording_video_streams: 2,
			ingress_fps: 30,
			ingress_bitrate_bps: 4_000_000,
			frames: 100_000,
			keyframes: 2_000,
			drops: 3,
			errors: 0,
			reconnects: 0
		},
		system: {
			host_name: 'keeppeek-host',
			os_name: 'Windows',
			os_version: '11',
			kernel_version: null,
			architecture: 'x86_64',
			system_uptime_seconds: 7_200,
			boot_time_seconds: 1_700_000_000,
			logical_cores: 8,
			physical_cores: 4,
			cpu_brand: 'Test CPU',
			system_cpu_percent: 22,
			process: {
				pid: 1001,
				name: 'keeppeek',
				executable: null,
				working_directory: null,
				cpu_percent: 12,
				cpu_capacity_percent: 12,
				cpu_core_equivalents: 1,
				resident_memory_bytes: 512_000_000,
				memory_capacity_percent: 4,
				virtual_memory_bytes: 1_024_000_000,
				started_at_seconds: 1_700_000_000,
				uptime_seconds: 3_600,
				tasks: 16,
				read_bytes_per_second: 0,
				write_bytes_per_second: 0,
				total_read_bytes: 0,
				total_written_bytes: 0
			},
			memory: {
				total_bytes: 16_000_000_000,
				used_bytes: 4_000_000_000,
				available_bytes: 12_000_000_000,
				total_swap_bytes: 0,
				used_swap_bytes: 0
			},
			load: { one_minute: 0.4, five_minutes: 0.3, fifteen_minutes: 0.2 },
			cpus: [{ name: 'CPU 0', usage_percent: 22, frequency_mhz: 3_200 }],
			network_egress_bps: 4_000_000,
			networks: [],
			disks: [
				{
					name: 'recordings',
					kind: 'SSD',
					file_system: 'NTFS',
					mount_point: 'E:\\recordings',
					total_bytes: 1_000_000_000_000,
					available_bytes: 600_000_000_000,
					used_bytes: 400_000_000_000,
					removable: false,
					stores_recordings: true
				}
			],
			temperatures: []
		},
		storage: {
			medium_term_path: 'E:\\medium',
			long_term_path: 'E:\\long',
			paths_are_same: false,
			short_term_seconds: 120,
			medium_term_seconds: 1800,
			flush_interval_seconds: 60,
			write_buffer_bytes: 8192,
			long_term_max_bytes: 500_000_000_000,
			catalog_bytes: 1_048_576,
			catalog: null,
			demand: { active_streams: 2, total_viewers: 2, leased_streams: 2, streams: [] }
		},
		webrtc: {
			active_sessions: 2,
			adaptive_sessions: 2,
			browser_sessions: 2,
			browser_tracks: 2,
			fixed_sessions: 0,
			active_main: 2,
			active_sub: 0,
			requested_auto: 0,
			requested_high: 2,
			requested_low: 0,
			estimated_bitrate_min_bps: 2_000_000,
			estimated_bitrate_avg_bps: 3_000_000,
			estimated_bitrate_max_bps: 4_000_000,
			source_bitrate_bps: 4_000_000,
			published_frames: 12_000,
			published_bytes: 50_000_000,
			delivered_frames: 11_997,
			written_frames: 11_997,
			queue_capacity: 64,
			queued_frames: 2,
			queue_depth_max: 6,
			queue_high_water: 6,
			queue_drops: 0,
			queue_discarded_frames: 0,
			queue_recovery_drops: 0,
			session_queues: [
				{
					session_id: Number.MAX_SAFE_INTEGER,
					session_id_key: '17291408265213001001',
					track_id: null,
					camera_ip: '192.168.1.28',
					stream: 'main',
					depth: 2,
					high_water: 5,
					written_frames: 5_000,
					full_drops: 0,
					discarded_frames: 0,
					recovery_drops: 0
				},
				{
					session_id: Number.MAX_SAFE_INTEGER,
					session_id_key: '17291408265213001002',
					track_id: null,
					camera_ip: '192.168.1.29',
					stream: 'main',
					depth: 1,
					high_water: 4,
					written_frames: 6_997,
					full_drops: 0,
					discarded_frames: 0,
					recovery_drops: 0
				}
			],
			sources: []
		},
		cameras: [
			{
				id: '192.168.1.28',
				ip: '192.168.1.28',
				name: 'Front Gate',
				manufacturer: 'Reolink',
				model: 'RLC-810A',
				firmware_version: null,
				state: 'healthy',
				lifecycle: 'running',
				last_error: null,
				configured_profiles: [
					{
						name: 'main',
						stream: 'main',
						encoding: 'H264',
						resolution: '1920x1080',
						framerate: 25
					}
				],
				streams: [
					{
						type: 'main',
						fps: 25,
						expected_fps: 25,
						updated_at_ms: Date.UTC(2026, 10, 29, 6, 0, 0),
						report_age_ms: 100
					}
				]
			},
			{
				id: '192.168.1.29',
				ip: '192.168.1.29',
				name: 'Driveway',
				manufacturer: 'Reolink',
				model: 'RLC-810A',
				firmware_version: null,
				state: 'degraded',
				detail: 'Recent ingress frames dropped',
				lifecycle: 'running',
				last_error: 'Frame drops detected',
				configured_profiles: [
					{
						name: 'main',
						stream: 'main',
						encoding: 'H264',
						resolution: '1920x1080',
						framerate: 25
					}
				],
				streams: [
					{
						type: 'main',
						fps: 21,
						expected_fps: 25,
						drops: 3,
						errors: 0,
						updated_at_ms: Date.UTC(2026, 10, 29, 6, 0, 0),
						report_age_ms: 200
					}
				]
			}
		],
		issues: [
			{
				severity: 'warning',
				scope: 'camera',
				message: 'Driveway dropped 3 frames'
			}
		]
	};
}

describe('SystemHealthPage 64-bit session keys and responsive overview', () => {
	it('renders multi-session queues clamping above MAX_SAFE_INTEGER without duplicate keys', async () => {
		await page.viewport(1440, 900);
		healthFixture.value = createMultiSessionHealth();

		const view = await render(SystemHealthPage);

		await expect.element(page.getByText('17291408265213001001')).toBeVisible();
		await expect.element(page.getByText('17291408265213001002')).toBeVisible();
		const warningBadge = view.container.querySelector('.font-mono.uppercase');
		expect(warningBadge?.className).not.toContain('opacity-60');

		await userEvent.click(page.getByRole('tab', { name: 'Client' }));
		await expect.element(page.getByText('cam-1-main')).toBeVisible();

		await view.unmount();
	});

	it('exposes the full camera list and health links on mobile', async () => {
		await page.viewport(390, 844);
		healthFixture.value = createMultiSessionHealth();

		const view = await render(SystemHealthPage);
		const mobile = view.container.querySelector<HTMLElement>('[data-mobile-health-overview]');
		expect(mobile).not.toBeNull();
		await expect.element(page.getByRole('heading', { name: 'Cameras' })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Inspect Front Gate diagnosis' }))
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Open Front Gate camera page' }))
			.toBeVisible();
		await view.unmount();
	});
});
