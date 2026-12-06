import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../app.css';
import { PeekViewState } from '$lib/peek-view-context.svelte';
import type { CameraListItem, ServerHealthResponse } from '$lib/types';

const mockState = vi.hoisted(() => ({
	url: new URL('http://localhost/viewer?camera=argus-solar'),
	accessRole: null as 'administrator' | 'user' | null,
	cameras: [] as CameraListItem[],
	health: null as ServerHealthResponse | null,
	healthRejectOnce: false,
	configure: vi.fn(async () => undefined),
	getCameraSnapshot: vi.fn(async () => ({
		dataUrl: 'data:image/jpeg;base64,/9j/4AAQ',
		width: 640,
		height: 360,
		capturedAtMs: Date.now(),
		cached: false
	})),
	onEvent: null as
		| null
		| ((event: {
				eventId: string;
				sourceId: string;
				eventType: string;
				startTimeMs: number;
				endTimeMs: number | null;
				hasImageAttachment: boolean;
		  }) => void),
	peekViewState: null as unknown as PeekViewState
}));

vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$app/navigation', () => ({
	afterNavigate: () => {},
	goto: vi.fn(async () => undefined),
	onNavigate: () => {}
}));
vi.mock('$app/state', () => ({
	navigating: { to: null },
	page: {
		get url() {
			return mockState.url;
		}
	}
}));
vi.mock('$lib/control-context', () => ({
	useControlClient: () => ({
		getCameras: vi.fn(async () => mockState.cameras),
		getHealth: vi.fn(async () => {
			if (mockState.healthRejectOnce) {
				mockState.healthRejectOnce = false;
				throw new Error('health temporarily unavailable');
			}
			return mockState.health;
		}),
		getServerCapabilities: vi.fn(async () => ({ capabilityIds: [] })),
		getPeekLayoutRegistry: vi.fn(async () => ({
			contractVersion: 1,
			revision: 'rev-1',
			activeLayoutId: null,
			layouts: []
		})),
		getCameraSnapshot: mockState.getCameraSnapshot,
		subscribeEvents: vi.fn((options: { onEvent: typeof mockState.onEvent }) => {
			mockState.onEvent = options.onEvent;
			return () => {
				mockState.onEvent = null;
			};
		}),
		onAccessState: (
			listener: (access: {
				status: string;
				session: { role: 'administrator' | 'user' } | null;
			}) => void
		) => {
			if (mockState.accessRole !== null) {
				listener({ status: 'authenticated', session: { role: mockState.accessRole } });
			}
			return () => {};
		},
		onCapabilities: () => () => {}
	})
}));
vi.mock('$lib/stream-peer-context', () => ({
	useLivePeer: () => ({
		configure: mockState.configure,
		tracks: {},
		track: () => null,
		attach: () => () => {},
		markPlaying: () => {},
		resumeRecovery: () => {},
		resumeAudioPlayback: vi.fn(async () => undefined),
		sessionId: null,
		estimatedBitrateBps: null,
		connectionState: 'new',
		iceConnectionState: 'new',
		canBroadcastTalkback: false,
		talkbackActive: false,
		talkbackError: null,
		talkbackGroups: [],
		canUseMicrophone: false,
		cameraAudioAssets: {}
	})
}));
vi.mock('$lib/shell-health-context', () => ({
	useShellHealthPublisher: () => () => {}
}));
vi.mock('$lib/peek-view-context.svelte', async (importOriginal) => {
	const actual = await importOriginal<typeof import('$lib/peek-view-context.svelte')>();
	return {
		...actual,
		usePeekViewState: () => mockState.peekViewState
	};
});

import PeekPage from './+page.svelte';

describe('/viewer battery Sleep / Wake controls', () => {
	beforeEach(() => {
		vi.useRealTimers();
		window.localStorage.clear();
		mockState.configure.mockClear();
		mockState.getCameraSnapshot.mockClear();
		mockState.healthRejectOnce = false;
		mockState.accessRole = null;
		mockState.onEvent = null;
		mockState.peekViewState = new PeekViewState();
		mockState.url = new URL('http://localhost/viewer?camera=argus-solar');
		mockState.cameras = [
			{
				id: 'argus-solar',
				ip: '192.0.2.35',
				name: 'Argus Solar',
				manufacturer: 'Reolink',
				model: 'Argus',
				firmware_version: null,
				is_reolink: true,
				backend: 'reo-proto',
				transport: 'udp',
				profiles: [
					{
						name: 'mainStream',
						stream: 'main',
						encoding: 'h264',
						resolution: '2560x1440',
						framerate: 15
					},
					{
						name: 'subStream',
						stream: 'sub',
						encoding: 'h264',
						resolution: '640x360',
						framerate: 10
					}
				]
			}
		];
		mockState.health = {
			status: 'healthy',
			health_contract_version: 1,
			generated_at_ms: Date.UTC(2026, 10, 29, 6, 0, 0),
			uptime_seconds: 120,
			version: '0.1.32',
			totals: {
				configured_cameras: 1,
				connected_cameras: 0,
				fresh_cameras: 0,
				decodable_cameras: 0,
				recording_requested_cameras: 0,
				recording_cameras: 0,
				unknown_cameras: 0,
				configured_video_streams: 2,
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
			},
			system: {} as ServerHealthResponse['system'],
			storage: {} as ServerHealthResponse['storage'],
			webrtc: {} as ServerHealthResponse['webrtc'],
			cameras: [
				{
					id: 'argus-solar',
					ip: '192.0.2.35',
					name: 'Argus Solar',
					manufacturer: 'Reolink',
					model: 'Argus',
					firmware_version: null,
					backend: 'reo-proto',
					transport: 'udp',
					state: 'stopped',
					reason: 'battery_sleeping',
					detail: 'Battery camera is registered and sleeping',
					lifecycle: null,
					last_error: null,
					configured_profiles: [],
					dimensions: {
						configured: true,
						expected: true,
						configured_video_streams: 2,
						connected_video_streams: 0,
						reporting_video_streams: 0,
						fresh_video_streams: 0,
						decodable_video_streams: 0,
						configured_video_stream_ids: ['main', 'sub'],
						connected_video_stream_ids: [],
						reporting_video_stream_ids: [],
						fresh_video_stream_ids: [],
						decodable_video_stream_ids: [],
						transport_connected: false,
						latest_report_at_ms: null,
						report_age_ms: null,
						frames_fresh: false,
						decodable: false,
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
						battery_configured: true,
						battery_registered: true,
						battery_last_seen_age_ms: 5_000,
						battery_wake_pending_age_ms: null,
						battery_sleeping: true
					},
					streams: []
				}
			],
			issues: []
		};
	});

	it('renders sleeping placeholder with Wake button in /viewer and allows putting awake battery camera back to Sleep', async () => {
		await page.viewport(1280, 800);
		const view = await render(PeekPage, { props: { view: 'viewer' } });

		await expect.element(page.getByText('Argus Solar is sleeping')).toBeVisible();
		expect(view.container.querySelector('[data-peek-focus-stage] video')).toBeNull();

		await userEvent.click(
			view.container.querySelector('[data-peek-focus-battery-toggle="argus-solar"]')!
		);
		await vi.waitFor(() =>
			expect(view.container.querySelector('[data-peek-focus-stage] video')).not.toBeNull()
		);
		const sleepButton = view.container.querySelector<HTMLButtonElement>(
			'[data-peek-focus-battery-toggle="argus-solar"]'
		)!;
		expect(sleepButton.textContent).toContain('Sleep');

		await userEvent.click(sleepButton);
		await expect.element(page.getByText('Argus Solar is sleeping')).toBeVisible();
		expect(view.container.querySelector('[data-peek-focus-stage] video')).toBeNull();
		expect(document.title).toBe('Peek - KeepPeek');

		await view.unmount();
	});

	it('defers dashboard live subscriptions when initial getHealth rejects and ignores JPEG-only alerts for clip playback', async () => {
		vi.useFakeTimers();
		try {
			await page.viewport(1280, 800);
			mockState.url = new URL('http://localhost/');
			mockState.healthRejectOnce = true;
			const wiredCamera: CameraListItem = {
				...mockState.cameras[0]!,
				id: 'front-gate',
				name: 'Front Gate',
				ip: '192.0.2.10',
				is_reolink: false,
				backend: 'retina',
				transport: 'tcp'
			};
			mockState.cameras = [mockState.cameras[0]!, wiredCamera];
			mockState.health = {
				...mockState.health!,
				cameras: [
					mockState.health!.cameras[0]!,
					{
						...mockState.health!.cameras[0]!,
						id: 'front-gate',
						ip: '192.0.2.10',
						name: 'Front Gate',
						backend: 'retina',
						transport: 'tcp',
						state: 'healthy',
						reason: 'healthy',
						dimensions: {
							...mockState.health!.cameras[0]!.dimensions!,
							battery_configured: false,
							battery_sleeping: null
						}
					}
				]
			};

			const view = await render(PeekPage, { props: { view: 'dashboard' } });
			expect(document.title).toBe('Dashboard - KeepPeek');
			await vi.waitFor(() => expect(mockState.configure).toHaveBeenCalled());
			expect(mockState.configure).toHaveBeenLastCalledWith([], 'reconcile');

			await vi.advanceTimersByTimeAsync(5_000);
			await vi.waitFor(() =>
				expect(mockState.configure).toHaveBeenLastCalledWith(
					[expect.objectContaining({ cameraId: 'front-gate' })],
					'reconcile'
				)
			);

			await vi.waitFor(() => expect(mockState.onEvent).not.toBeNull());
			mockState.getCameraSnapshot.mockClear();
			mockState.onEvent!({
				eventId: 'smtp-jpeg-1',
				sourceId: 'argus-solar',
				eventType: 'person',
				startTimeMs: Date.UTC(2026, 10, 29, 6, 0, 0),
				endTimeMs: null,
				hasImageAttachment: true
			});
			await vi.waitFor(() =>
				expect(mockState.getCameraSnapshot).toHaveBeenCalledWith('argus-solar', 640)
			);
			expect(view.container.querySelector('[data-peek-battery-event-clip]')).toBeNull();

			await view.unmount();
		} finally {
			vi.useRealTimers();
		}
	});

	it('subscribes wired cameras on / for a User without health access while keeping BCUDP cameras sleeping', async () => {
		await page.viewport(1280, 800);
		mockState.url = new URL('http://localhost/');
		mockState.accessRole = 'user';
		mockState.healthRejectOnce = true;
		mockState.health = null;
		const wiredCamera: CameraListItem = {
			...mockState.cameras[0]!,
			id: 'front-gate',
			name: 'Front Gate',
			ip: '192.0.2.10',
			is_reolink: false,
			backend: 'retina',
			transport: 'tcp'
		};
		mockState.cameras = [mockState.cameras[0]!, wiredCamera];

		const view = await render(PeekPage, { props: { view: 'dashboard' } });
		await vi.waitFor(() =>
			expect(mockState.configure).toHaveBeenLastCalledWith(
				[expect.objectContaining({ cameraId: 'front-gate' })],
				'reconcile'
			)
		);

		await view.unmount();
	});
});
