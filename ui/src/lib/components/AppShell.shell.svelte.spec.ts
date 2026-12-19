import { createRawSnippet, tick } from 'svelte';
import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import type { AccessConnectionState, AccessSession } from '$lib/access';
import { mcpAccessCapability } from '$lib/control-client-mcp-access';
import type { CameraHealth, CameraHealthDimensions, ServerHealthResponse } from '$lib/types';

const routeState = vi.hoisted(() => ({
	url: new URL('http://localhost/settings/logs')
}));
const peerHooks = vi.hoisted(() => ({
	emitAccess: (_state: AccessConnectionState) => {},
	emitCapabilities: (_caps: string[]) => {},
	emitMcpState: (_state: {
		enabled: boolean;
		longEnabledWarningActive: boolean;
		longEnabledWarningSilenced: boolean;
	}) => {},
	emitProfile: (_id: string | null, _degraded: number) => {},
	health: null as ServerHealthResponse | null
}));

vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$app/state', () => ({
	page: {
		get url() {
			return routeState.url;
		}
	},
	navigating: {}
}));
vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	afterNavigate: vi.fn(),
	beforeNavigate: vi.fn(),
	onNavigate: vi.fn()
}));
vi.mock('$lib/control-context', () => ({
	setControlClient: () => ({
		onAccessState: (subscribe: typeof peerHooks.emitAccess) => {
			peerHooks.emitAccess = subscribe;
			return () => {};
		},
		onCapabilities: (subscribe: typeof peerHooks.emitCapabilities) => {
			peerHooks.emitCapabilities = subscribe;
			return () => {};
		},
		mcpAccess: {
			onStateChange: (subscribe: typeof peerHooks.emitMcpState) => {
				peerHooks.emitMcpState = subscribe;
				return () => {};
			}
		},
		checkAccess: async () => {},
		closeOnPageHide: () => {},
		getHealth: async () => peerHooks.health,
		getCameras: async () => [],
		runtimeProfiles: {
			watchShellProfile: async (callback: typeof peerHooks.emitProfile) => {
				peerHooks.emitProfile = callback;
				return { close: async () => {} };
			}
		},
		externalAuthentication: { error: null }
	}),
	useControlClient: vi.fn()
}));

import AppShell from './AppShell.svelte';

function adminSession(): AccessSession {
	return {
		id: 'admin-1',
		principalId: 'admin',
		displayName: 'Admin',
		role: 'administrator',
		local: true,
		clientClassification: 'local',
		createdAtMs: 1,
		lastActivityAtMs: 2,
		absoluteExpiresAtMs: 100,
		credentialExpiresAtMs: null
	};
}

function slotSnippet() {
	return createRawSnippet(() => ({
		render: () => '<div>Route content</div>'
	}));
}

function cameraDimensions(overrides: Partial<CameraHealthDimensions> = {}): CameraHealthDimensions {
	return {
		configured: true,
		expected: true,
		configured_video_streams: 1,
		connected_video_streams: 1,
		reporting_video_streams: 1,
		fresh_video_streams: 1,
		decodable_video_streams: 1,
		configured_video_stream_ids: ['main'],
		connected_video_stream_ids: ['main'],
		reporting_video_stream_ids: ['main'],
		fresh_video_stream_ids: ['main'],
		decodable_video_stream_ids: ['main'],
		transport_connected: true,
		latest_report_at_ms: 1_000,
		report_age_ms: 100,
		frames_fresh: true,
		decodable: true,
		recent_reconnects: 0,
		recent_drops: 0,
		recent_errors: 0,
		recording_requested: false,
		recording_video_streams: 0,
		recording_streams_progressing: 0,
		recording_video_stream_ids: [],
		recording_progressing_stream_ids: [],
		recording_progressing: null,
		recording_progress_age_ms: null,
		session_duration_ms: null,
		recorded_main_duration_ms: 0,
		recorded_sub_duration_ms: 0,
		recorded_total_duration_ms: 0,
		battery_configured: false,
		battery_registered: null,
		battery_last_seen_age_ms: null,
		battery_wake_pending_age_ms: null,
		battery_sleeping: null,
		...overrides
	};
}

function cameraSnapshot(id: string, overrides: Partial<CameraHealth> = {}): CameraHealth {
	return {
		id,
		ip: '192.168.1.20',
		name: id,
		manufacturer: 'Reolink',
		model: 'Argus',
		firmware_version: null,
		backend: 'reo-proto',
		transport: 'udp',
		state: 'healthy',
		reason: 'healthy',
		detail: 'Healthy',
		dimensions: cameraDimensions(),
		lifecycle: 'connected',
		last_error: null,
		configured_profiles: [],
		streams: [],
		...overrides
	};
}

function sleepingBatteryCamera(id: string): CameraHealth {
	return cameraSnapshot(id, {
		state: 'stopped',
		reason: 'battery_sleeping',
		detail: 'Battery camera is registered and sleeping',
		lifecycle: null,
		dimensions: cameraDimensions({
			transport_connected: false,
			battery_configured: true,
			battery_registered: true,
			battery_sleeping: true
		})
	});
}

function offlineCamera(
	id: string,
	dimensionsOverrides: Partial<CameraHealthDimensions> = {}
): CameraHealth {
	return cameraSnapshot(id, {
		state: 'offline',
		reason: 'transport_disconnected',
		dimensions: cameraDimensions({ transport_connected: false, ...dimensionsOverrides })
	});
}

function emptyHealthTotals(): ServerHealthResponse['totals'] {
	return {
		configured_cameras: 0,
		connected_cameras: 0,
		fresh_cameras: 0,
		decodable_cameras: 0,
		recording_requested_cameras: 0,
		recording_cameras: 0,
		unknown_cameras: 0,
		configured_video_streams: 0,
		connected_video_streams: 0,
		fresh_video_streams: 0,
		decodable_video_streams: 0,
		recording_requested_video_streams: 0,
		recording_video_streams: 0,
		ingress_fps: 0,
		ingress_bitrate_bps: 0,
		frames: 0,
		keyframes: 0,
		drops: 0,
		errors: 0,
		reconnects: 0
	};
}

function emptySystemHealth(): ServerHealthResponse['system'] {
	return {
		host_name: null,
		os_name: null,
		os_version: null,
		kernel_version: null,
		architecture: 'x86_64',
		system_uptime_seconds: 100,
		boot_time_seconds: 1,
		logical_cores: 4,
		physical_cores: 4,
		cpu_brand: null,
		system_cpu_percent: 1,
		process: {
			pid: 1,
			name: null,
			executable: null,
			working_directory: null,
			cpu_percent: null,
			cpu_capacity_percent: null,
			cpu_core_equivalents: null,
			resident_memory_bytes: null,
			memory_capacity_percent: null,
			virtual_memory_bytes: null,
			started_at_seconds: null,
			uptime_seconds: null,
			tasks: null,
			read_bytes_per_second: null,
			write_bytes_per_second: null,
			total_read_bytes: null,
			total_written_bytes: null
		},
		memory: {
			total_bytes: 1024,
			used_bytes: 256,
			available_bytes: 768,
			total_swap_bytes: 0,
			used_swap_bytes: 0
		},
		load: { one_minute: 0, five_minutes: 0, fifteen_minutes: 0 },
		cpus: [],
		network_egress_bps: 0,
		networks: [],
		disks: [],
		temperatures: []
	};
}

function emptyWebRtcHealth(): ServerHealthResponse['webrtc'] {
	return {
		active_sessions: 0,
		adaptive_sessions: 0,
		browser_sessions: 0,
		browser_tracks: 0,
		fixed_sessions: 0,
		active_main: 0,
		active_sub: 0,
		requested_auto: 0,
		requested_high: 0,
		requested_low: 0,
		estimated_bitrate_min_bps: null,
		estimated_bitrate_avg_bps: null,
		estimated_bitrate_max_bps: null,
		source_bitrate_bps: 0,
		published_frames: 0,
		published_bytes: 0,
		delivered_frames: 0,
		written_frames: 0,
		queue_capacity: 64,
		queued_frames: 0,
		queue_depth_max: 0,
		queue_high_water: 0,
		queue_drops: 0,
		queue_discarded_frames: 0,
		queue_recovery_drops: 0,
		session_queues: [],
		sources: []
	};
}

function baseHealthSnapshot(overrides: Partial<ServerHealthResponse> = {}): ServerHealthResponse {
	return {
		status: 'healthy',
		health_contract_version: 1,
		generated_at_ms: Date.now(),
		uptime_seconds: 100,
		version: '0.4.1',
		totals: emptyHealthTotals(),
		system: emptySystemHealth(),
		storage: {
			medium_term_path: '',
			long_term_path: '',
			paths_are_same: false,
			short_term_seconds: 60,
			medium_term_seconds: 600,
			flush_interval_seconds: 60,
			write_buffer_bytes: 8192,
			long_term_max_bytes: 0,
			catalog_bytes: null,
			catalog: null,
			demand: { active_streams: 0, total_viewers: 0, leased_streams: 0, streams: [] }
		},
		webrtc: emptyWebRtcHealth(),
		cameras: [],
		issues: [],
		...overrides
	};
}

function railCameraIndicatorCases() {
	const sleepingArgus = sleepingBatteryCamera('argus-solar');
	const connectedWithStaleSleep = cameraSnapshot('argus-awake', {
		state: 'stopped',
		reason: 'battery_sleeping',
		dimensions: cameraDimensions({
			transport_connected: true,
			battery_configured: true,
			battery_sleeping: true
		})
	});
	return [
		{
			configured: 13,
			connected: 12,
			cameras: [sleepingArgus],
			value: '12/13',
			label: 'Cameras connected: 12 of 13 (1 sleeping)',
			tone: 'bg-healthy'
		},
		{
			configured: 1,
			connected: 0,
			cameras: [sleepingArgus],
			value: '0/1',
			label: 'Cameras connected: 0 of 1 (1 sleeping)',
			tone: 'bg-healthy'
		},
		{
			configured: 13,
			connected: 11,
			cameras: [sleepingArgus, offlineCamera('front-door')],
			value: '11/13',
			label: 'Cameras connected: 11 of 13 (1 sleeping)',
			tone: 'bg-activity'
		},
		{
			configured: 13,
			connected: 12,
			cameras: [
				offlineCamera('argus-offline', { battery_configured: true, battery_sleeping: true })
			],
			value: '12/13',
			label: 'Cameras connected: 12 of 13',
			tone: 'bg-activity'
		},
		{
			configured: 2,
			connected: 1,
			cameras: [connectedWithStaleSleep, offlineCamera('front-door')],
			value: '1/2',
			label: 'Cameras connected: 1 of 2',
			tone: 'bg-activity'
		},
		{
			configured: 1,
			connected: 0,
			cameras: [offlineCamera('front-door')],
			value: '0/1',
			label: 'Cameras connected: 0 of 1',
			tone: 'bg-live'
		}
	];
}

describe('AppShell route headers, active states, and banner contrast', () => {
	it('avoids duplicate More header on /settings/logs and keeps theme toggle reachable on mobile', async () => {
		await page.viewport(390, 844);
		routeState.url = new URL('http://localhost/settings/logs');
		peerHooks.health = null;

		const view = await render(AppShell, { props: { children: slotSnippet() } });
		peerHooks.emitAccess({
			status: 'authenticated',
			session: adminSession(),
			generation: 1,
			message: null
		});
		await tick();

		expect(view.container.querySelector('[data-mobile-settings-header]')).toBeNull();
		const contextHeader = view.container.querySelector<HTMLElement>('[data-shell-context]');
		expect(contextHeader).not.toBeNull();
		const themeButton = contextHeader!.querySelector<HTMLButtonElement>(
			'button[aria-label*="Switch to"]'
		);
		expect(themeButton).not.toBeNull();
		const box = themeButton!.getBoundingClientRect();
		expect(box.width).toBeGreaterThanOrEqual(44);
		expect(box.height).toBeGreaterThanOrEqual(44);
		await view.unmount();
	});

	it('highlights active navigation items and shows accurate route titles on /camera and /activity', async () => {
		await page.viewport(1440, 900);
		peerHooks.health = null;

		routeState.url = new URL('http://localhost/camera');
		const cameraView = await render(AppShell, { props: { children: slotSnippet() } });
		peerHooks.emitAccess({
			status: 'authenticated',
			session: adminSession(),
			generation: 1,
			message: null
		});
		await tick();
		expect(cameraView.container.querySelector('[data-shell-context]')?.textContent).toContain(
			'Camera'
		);
		await expect
			.element(page.getByRole('link', { name: 'Cameras' }))
			.toHaveAttribute('aria-current', 'page');
		await cameraView.unmount();

		routeState.url = new URL('http://localhost/activity');
		const activityView = await render(AppShell, { props: { children: slotSnippet() } });
		peerHooks.emitAccess({
			status: 'authenticated',
			session: adminSession(),
			generation: 2,
			message: null
		});
		await tick();
		expect(activityView.container.querySelector('[data-shell-context]')?.textContent).toContain(
			'Activity'
		);
		await expect
			.element(page.getByRole('link', { name: 'Events' }))
			.toHaveAttribute('aria-current', 'page');
		await activityView.unmount();
	});

	it('renders the Disable MCP warning button with crisp white text and >=44px mobile tap height', async () => {
		await page.viewport(390, 844);
		routeState.url = new URL('http://localhost/camera');
		peerHooks.health = baseHealthSnapshot({
			status: 'degraded',
			issues: [
				{
					severity: 'warning',
					scope: 'mcp',
					message: 'MCP has been enabled for 7 days'
				}
			]
		});

		const view = await render(AppShell, { props: { children: slotSnippet() } });
		peerHooks.emitCapabilities([mcpAccessCapability]);
		peerHooks.emitAccess({
			status: 'authenticated',
			session: adminSession(),
			generation: 3,
			message: null
		});
		await tick();

		const disableButton = page.getByRole('button', { name: 'Disable MCP' });
		await expect.element(disableButton).toBeVisible();
		const styles = getComputedStyle(disableButton.element());
		expect(styles.color).toBe('rgb(255, 255, 255)');
		expect(styles.backgroundColor).toBe('rgb(201, 59, 64)');
		expect(disableButton.element().getBoundingClientRect().height).toBeGreaterThanOrEqual(44);

		peerHooks.health = {
			...peerHooks.health!,
			issues: [
				{
					severity: 'warning',
					scope: 'mcp',
					message: '[mcp].allow_camera_debugging is enabled'
				}
			]
		};
		peerHooks.emitMcpState({
			enabled: true,
			longEnabledWarningActive: false,
			longEnabledWarningSilenced: false
		});
		await tick();
		await expect.element(page.getByText('[mcp].allow_camera_debugging is enabled')).toBeVisible();
		await view.unmount();
	});

	it('separates the active runtime profile name from the degraded suffix in flex layout', async () => {
		routeState.url = new URL('http://localhost/settings/logs');
		const view = await render(AppShell, { props: { children: slotSnippet() } });
		peerHooks.emitAccess({
			status: 'authenticated',
			session: adminSession(),
			generation: 4,
			message: null
		});
		peerHooks.emitProfile('Base', 2);
		await tick();

		const badge = view.container.querySelector<HTMLAnchorElement>(
			'a[href="/settings#runtime-profiles"]'
		);
		expect(badge).not.toBeNull();
		const spans = [...badge!.querySelectorAll<HTMLSpanElement>('span')];
		expect(spans.map((span) => span.textContent)).toEqual(['Base', '· degraded']);
		const gapPx = spans[1]!.getBoundingClientRect().left - spans[0]!.getBoundingClientRect().right;
		expect(gapPx).toBeGreaterThanOrEqual(2);
		await view.unmount();
	});

	it('keeps the rail camera indicator green when unconnected cameras are sleeping battery cameras', async () => {
		await page.viewport(1440, 900);
		routeState.url = new URL('http://localhost/camera');

		for (const [index, entry] of railCameraIndicatorCases().entries()) {
			peerHooks.health = baseHealthSnapshot({
				totals: {
					...emptyHealthTotals(),
					configured_cameras: entry.configured,
					connected_cameras: entry.connected
				},
				cameras: entry.cameras
			});
			const view = await render(AppShell, { props: { children: slotSnippet() } });
			peerHooks.emitAccess({
				status: 'authenticated',
				session: adminSession(),
				generation: 10 + index,
				message: null
			});
			await tick();

			await expect
				.poll(() =>
					view.container
						.querySelector('[data-shell-status-indicator="cameras"]')
						?.textContent?.trim()
				)
				.toBe(entry.value);
			const indicator = view.container.querySelector<HTMLElement>(
				'[data-shell-status-indicator="cameras"]'
			);
			expect(indicator?.getAttribute('aria-label')).toBe(entry.label);
			expect(indicator?.querySelector('span')?.className).toContain(entry.tone);
			await view.unmount();
		}
	});
});
