import { page, userEvent } from 'vitest/browser';
import { createSubscriber } from 'svelte/reactivity';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import { ConfigurationRequestError } from '$lib/configuration-error';
import { ConfigurationErrorCode } from '$lib/proto/webrtc_pb';
import type { CameraDetailsResponse, CameraSettings } from '$lib/types';

const mockState = vi.hoisted(() => ({
	cameraId: 'argus-solar',
	accessRole: null as 'administrator' | 'user' | null,
	details: null as CameraDetailsResponse | null,
	settings: [] as CameraSettings[],
	getCameraDetails: null as null | ((id: string) => Promise<CameraDetailsResponse | null>),
	setCameraManufacturer: null as null | ((id: string, m: string | null) => Promise<string | null>),
	subscribeUrl: null as null | (() => void),
	notifyUrl: null as null | (() => void),
	goto: vi.fn(async () => undefined),
	removeCamera: vi.fn(async (_ip: string, _expectedRevision?: string): Promise<void> => undefined),
	accessListeners: new Set<
		(state: { status: string; session: { role: 'administrator' | 'user' } | null }) => void
	>(),
	track: null as null | {
		cameraId: string;
		status: 'queued' | 'connecting' | 'live' | 'unavailable';
		activeStream: 'main' | 'sub';
		confirmedVideoVariant?: 'main' | 'sub';
		liveQuality?: { activeVariantId?: string };
		subscribed: boolean;
		requestedQuality: 'auto' | 'high' | 'low';
		requestedVariantId: 'main' | 'sub' | null;
		pendingStream: 'main' | 'sub' | null;
		stream: MediaStream | null;
		audioStream: MediaStream | null;
		receiver: RTCRtpReceiver | null;
		audioReceiver: RTCRtpReceiver | null;
		trackId: string;
		audioTrackId: string;
		estimatedBitrateBps: number | null;
	},
	configure: vi.fn(async () => undefined),
	planConfigurationChange: vi.fn(async (_request: unknown) => ({
		plan_id: 'plan-sleep-1',
		configuration_revision: 'rev-1',
		expires_at_ms: Date.now() + 60_000,
		authoritative_target_count: 1,
		targets: [],
		changes: [],
		issues: [],
		impact: 'reconnect_camera',
		valid: true,
		apply_semantics: 'Privacy policy changes are applied immediately.'
	})),
	applyConfigurationPlan: vi.fn(async (_planId: string, _expectedRevision: string) => ({
		plan_id: 'plan-sleep-1',
		configuration_committed: true,
		activations: [],
		impact: 'reconnect_camera',
		snapshot: {
			contract_version: 1,
			configuration_revision: 'rev-2',
			defaults: {},
			cameras: [],
			templates: [],
			limits: {
				maximum_templates: 10,
				maximum_template_name_bytes: 64,
				maximum_template_description_bytes: 256,
				maximum_plan_targets: 50,
				maximum_import_bytes: 65536
			},
			domains: [],
			privacy_default: null
		}
	})),
	setMotionDetection: vi.fn(
		async (_sourceId: string, enabled: boolean, detectionType?: string) => ({
			supported: true,
			controllable: true,
			enabled,
			error: null,
			...(detectionType
				? {
						detections: [
							{
								detection_type: detectionType,
								supported: true,
								controllable: true,
								enabled,
								error: null
							}
						]
					}
				: {})
		})
	)
}));

function setMockCameraId(nextId: string): void {
	mockState.cameraId = nextId;
	mockState.notifyUrl?.();
}

vi.mock('$app/navigation', () => ({ goto: mockState.goto }));
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$app/state', () => ({
	page: {
		get url() {
			if (!mockState.subscribeUrl) {
				mockState.subscribeUrl = createSubscriber((update) => {
					mockState.notifyUrl = update;
					return () => {
						if (mockState.notifyUrl === update) mockState.notifyUrl = null;
					};
				});
			}
			mockState.subscribeUrl();
			return new URL(`http://localhost/camera?camera=${encodeURIComponent(mockState.cameraId)}`);
		}
	}
}));
vi.mock('$lib/appearance-context', () => ({
	useOptionalAppearanceState: () => null
}));
vi.mock('$lib/capability-context', () => ({
	useCapabilityState: () => ({ supports: () => true })
}));
vi.mock('$lib/control-context', () => ({
	useControlClient: () => ({
		onAccessState: vi.fn(
			(
				listener: (state: {
					status: string;
					session: { role: 'administrator' | 'user' } | null;
				}) => void
			) => {
				mockState.accessListeners.add(listener);
				listener({
					status: 'authenticated',
					session: mockState.accessRole ? { role: mockState.accessRole } : null
				});
				return () => {
					mockState.accessListeners.delete(listener);
				};
			}
		),
		getCameraDetails: vi.fn(async (id: string) =>
			mockState.getCameraDetails ? mockState.getCameraDetails(id) : mockState.details
		),
		getCameraSettings: vi.fn(async () => mockState.settings),
		removeCamera: mockState.removeCamera,
		setCameraManufacturer: vi.fn(async (id: string, manufacturer: string | null) =>
			mockState.setCameraManufacturer
				? mockState.setCameraManufacturer(id, manufacturer)
				: manufacturer
		),
		getConfigurationSnapshot: vi.fn(async () => ({
			contract_version: 1,
			configuration_revision: 'rev-1',
			defaults: {},
			cameras: [],
			templates: [],
			limits: {
				maximum_templates: 10,
				maximum_template_name_bytes: 64,
				maximum_template_description_bytes: 256,
				maximum_plan_targets: 50,
				maximum_import_bytes: 65536
			},
			domains: [],
			privacy_default: null
		})),
		getHealth: vi.fn(async () => ({
			cameras: mockState.details?.health ? [mockState.details.health] : []
		})),
		searchCameraCatalog: vi.fn(async () => []),
		searchEventMetadata: vi.fn(async () => ({ hits: [] })),
		getPtzPresets: vi.fn(async () => []),
		planConfigurationChange: mockState.planConfigurationChange,
		applyConfigurationPlan: mockState.applyConfigurationPlan,
		setMotionDetection: mockState.setMotionDetection
	})
}));
vi.mock('$lib/stream-peer-context', () => ({
	useLivePeer: () => ({
		hold: () => () => {},
		configure: mockState.configure,
		track: () => mockState.track,
		attach: () => () => {},
		markPlaying: () => {},
		resumeAudioPlayback: vi.fn(async () => undefined),
		sessionId: null,
		estimatedBitrateBps: null,
		connectionState: 'new',
		iceConnectionState: 'new',
		canUseMicrophone: false,
		talkbackActive: false,
		talkbackError: null,
		cameraAudioAssets: {}
	})
}));

import CameraPage from './+page.svelte';

function makeArgusDetails(sleeping: boolean): CameraDetailsResponse {
	return {
		camera: {
			id: 'argus-solar',
			ip: '192.0.2.35',
			name: 'Argus Solar',
			manufacturer: 'Reolink',
			model: 'Argus',
			firmware_version: null,
			is_reolink: true,
			backend: 'reo-proto',
			transport: 'udp',
			web_url: 'http://192.0.2.35',
			ports: { http: null, https: null, rtsp: null, onvif: null },
			capabilities: {
				ptz: false,
				audio: false,
				events: true,
				recording: false,
				analytics: false,
				imaging: false,
				two_way_audio: false
			},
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
		},
		health: {
			id: 'argus-solar',
			ip: '192.0.2.35',
			name: 'Argus Solar',
			manufacturer: 'Reolink',
			model: 'Argus',
			firmware_version: null,
			backend: 'reo-proto',
			transport: 'udp',
			state: sleeping ? 'stopped' : 'healthy',
			reason: sleeping ? 'battery_sleeping' : 'healthy',
			detail: sleeping ? 'Battery camera is registered and sleeping' : undefined,
			lifecycle: sleeping ? null : 'connected',
			last_error: null,
			configured_profiles: [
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
			],
			dimensions: {
				configured: true,
				expected: true,
				configured_video_streams: 2,
				connected_video_streams: sleeping ? 0 : 2,
				reporting_video_streams: sleeping ? 0 : 2,
				fresh_video_streams: sleeping ? 0 : 2,
				decodable_video_streams: sleeping ? 0 : 2,
				configured_video_stream_ids: ['main', 'sub'],
				connected_video_stream_ids: sleeping ? [] : ['main', 'sub'],
				reporting_video_stream_ids: sleeping ? [] : ['main', 'sub'],
				fresh_video_stream_ids: sleeping ? [] : ['main', 'sub'],
				decodable_video_stream_ids: sleeping ? [] : ['main', 'sub'],
				transport_connected: !sleeping,
				latest_report_at_ms: null,
				report_age_ms: null,
				frames_fresh: !sleeping,
				decodable: !sleeping,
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
				battery_sleeping: sleeping
			},
			streams: sleeping
				? []
				: [
						{
							type: 'video_main',
							codec: 'h264',
							resolution: '2560x1440',
							fps: 15,
							expected_fps: 15,
							kbps: 2_000,
							updated_at_ms: 1,
							report_age_ms: 20
						},
						{
							type: 'audio',
							codec: 'aac',
							fps: 44,
							kbps: 64,
							updated_at_ms: 1,
							report_age_ms: 20
						}
					]
		},
		motion_detection: {
			supported: true,
			controllable: false,
			enabled: null,
			error: null
		}
	};
}

function makeArgusSettings(configurationRevision = 'rev-1'): CameraSettings {
	return {
		id: 'argus-solar',
		ip: '192.0.2.35',
		configuration_revision: configurationRevision,
		display_name: 'Argus Solar',
		manufacturer_override: null,
		username_configured: true,
		password_configured: true,
		onvif_port: null,
		http_port: null,
		main_rtsp_url: null,
		sub_rtsp_url: null,
		uid_configured: true,
		backend: 'reo-proto',
		transport: 'udp',
		record_generic_motion_events: false,
		recording_mode: 'event-only',
		event_recording_duration_secs: 15,
		recorded_audio: { default_offset_ms: 0 },
		live_audio: { default_offset_ms: 0 },
		health: 'stopped',
		model: 'Argus'
	};
}

describe('/camera battery sleep, UI link, preview stream, and audio detection', () => {
	beforeEach(() => {
		window.localStorage.clear();
		mockState.configure.mockClear();
		mockState.track = null;
	});

	it('never wakes sleeping battery camera on load, hides Open camera UI for reo-proto UDP, and wakes on explicit click', async () => {
		await page.viewport(1440, 900);
		mockState.cameraId = 'argus-solar';
		mockState.details = makeArgusDetails(true);
		mockState.settings = [
			{
				id: 'argus-solar',
				ip: '192.0.2.35',
				configuration_revision: 'rev-1',
				display_name: 'Argus Solar',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: true,
				backend: 'reo-proto',
				transport: 'udp',
				record_generic_motion_events: false,
				recording_mode: 'event-only',
				event_recording_duration_secs: 15,
				recorded_audio: { default_offset_ms: 0 },
				live_audio: { default_offset_ms: 0 },
				health: 'stopped',
				model: 'Argus'
			}
		];

		const view = await render(CameraPage);

		await expect
			.element(page.getByText('Sleeping to save battery. Wake to start a live preview.'))
			.toBeVisible();
		expect(view.container.querySelector('video')).toBeNull();
		expect(mockState.configure).toHaveBeenCalledWith([], 'reconcile');
		expect(view.container.textContent).not.toContain('Open camera UI');
		const connectionHeading = view.container.querySelector('#camera-identity-heading');
		expect(connectionHeading?.textContent?.trim()).toBe('Sleeping');

		await userEvent.click(page.getByRole('button', { name: 'Wake', exact: true }));
		await vi.waitFor(() => expect(view.container.querySelector('video')).not.toBeNull());
		expect(mockState.configure).toHaveBeenLastCalledWith(
			[expect.objectContaining({ cameraId: 'argus-solar' })],
			'reconcile'
		);

		await view.unmount();
	});

	it('reflects active Main stream in preview header and detects AAC live audio on awake Argus Solar', async () => {
		await page.viewport(1440, 900);
		window.localStorage.setItem(
			'keeppeek-playback-preferences',
			JSON.stringify({
				version: 1,
				recorded: { default: 'auto', cameras: {} },
				focusedLive: { default: 'auto', cameras: {} },
				dashboardBattery: { 'argus-solar': 'live' },
				media: { muted: false, playbackRate: 1, playing: true }
			})
		);
		mockState.cameraId = 'argus-solar';
		mockState.details = makeArgusDetails(false);
		mockState.settings = [
			{
				id: 'argus-solar',
				ip: '192.0.2.35',
				configuration_revision: 'rev-1',
				display_name: 'Argus Solar',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: true,
				backend: 'reo-proto',
				transport: 'udp',
				record_generic_motion_events: false,
				recording_mode: 'event-only',
				event_recording_duration_secs: 15,
				recorded_audio: { default_offset_ms: 0 },
				live_audio: { default_offset_ms: 0 },
				health: 'healthy',
				model: 'Argus'
			}
		];
		mockState.track = {
			cameraId: 'argus-solar',
			trackId: 't1',
			audioTrackId: 'a1',
			status: 'live',
			activeStream: 'main',
			confirmedVideoVariant: 'main',
			liveQuality: { activeVariantId: 'main' },
			subscribed: true,
			requestedQuality: 'auto',
			requestedVariantId: null,
			pendingStream: null,
			stream: null,
			audioStream: null,
			receiver: null,
			audioReceiver: null,
			estimatedBitrateBps: null
		};

		const view = await render(CameraPage);

		const overviewHeader = view.container.querySelector('#overview header');
		expect(overviewHeader?.textContent).toContain('MAIN');
		const audioSection = view.container.querySelector('#audio');
		expect(audioSection?.textContent).toContain('SUPPORTED');
		expect(audioSection?.textContent).not.toContain('NOT REPORTED');
		expect(audioSection?.textContent).toContain('AAC');
		expect(audioSection?.textContent).toContain('Recorded audio synchronization');
		expect(audioSection?.textContent).toContain('Live audio synchronization');

		await view.unmount();
	});

	it('hides Recorded & Live Audio Synchronization forms when camera has no audio', async () => {
		await page.viewport(1440, 900);
		mockState.cameraId = 'empiretech';
		const details = makeArgusDetails(false);
		details.camera = {
			...details.camera,
			id: 'empiretech',
			ip: '192.0.2.115',
			name: 'EmpireTech',
			backend: 'retina',
			transport: 'tcp',
			capabilities: { ...details.camera.capabilities!, audio: false }
		};
		details.health = {
			...details.health!,
			id: 'empiretech',
			ip: '192.0.2.115',
			name: 'EmpireTech',
			backend: 'retina',
			transport: 'tcp',
			dimensions: {
				...details.health!.dimensions!,
				battery_configured: false,
				battery_sleeping: null
			},
			streams: [
				{
					type: 'video_main',
					codec: 'h264',
					resolution: '1920x1080',
					fps: 25,
					expected_fps: 25,
					kbps: 2_000,
					updated_at_ms: 1,
					report_age_ms: 20
				}
			]
		};
		mockState.details = details;
		mockState.settings = [
			{
				id: 'empiretech',
				ip: '192.0.2.115',
				configuration_revision: 'rev-1',
				display_name: 'EmpireTech',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: 80,
				http_port: 80,
				main_rtsp_url: 'rtsp://192.0.2.115/main',
				sub_rtsp_url: 'rtsp://192.0.2.115/sub',
				uid_configured: false,
				backend: 'retina',
				transport: 'tcp',
				record_generic_motion_events: true,
				recording_mode: 'both',
				event_recording_duration_secs: 15,
				recorded_audio: { default_offset_ms: 0 },
				live_audio: { default_offset_ms: 0 },
				health: 'healthy',
				model: 'IPC-T54IR'
			}
		];

		const view = await render(CameraPage);

		const audioSection = view.container.querySelector('#audio');
		expect(audioSection?.textContent).toContain('NOT REPORTED');
		expect(audioSection?.textContent).not.toContain('Recorded audio synchronization');
		expect(audioSection?.textContent).not.toContain('Live audio synchronization');
		await expect.element(page.getByRole('link', { name: 'Open camera UI' })).toBeVisible();

		await view.unmount();
	});

	it('does not treat a wired event-only camera as a battery camera when battery_configured is false', async () => {
		await page.viewport(1440, 900);
		mockState.cameraId = 'wired-event-only';
		const details = makeArgusDetails(false);
		details.camera = {
			...details.camera,
			id: 'wired-event-only',
			ip: '192.0.2.88',
			name: 'Wired Event Camera',
			backend: 'retina',
			transport: 'tcp'
		};
		details.health = {
			...details.health!,
			id: 'wired-event-only',
			ip: '192.0.2.88',
			name: 'Wired Event Camera',
			backend: 'retina',
			transport: 'tcp',
			dimensions: {
				...details.health!.dimensions!,
				battery_configured: false,
				battery_sleeping: null
			}
		};
		mockState.details = details;
		mockState.settings = [
			{
				id: 'wired-event-only',
				ip: '192.0.2.88',
				configuration_revision: 'rev-1',
				display_name: 'Wired Event Camera',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: 80,
				http_port: 80,
				main_rtsp_url: 'rtsp://192.0.2.88/main',
				sub_rtsp_url: 'rtsp://192.0.2.88/sub',
				uid_configured: false,
				backend: 'retina',
				transport: 'tcp',
				record_generic_motion_events: false,
				recording_mode: 'event-only',
				event_recording_duration_secs: 15,
				health: 'healthy',
				model: 'IPC'
			}
		];

		const view = await render(CameraPage);
		await expect.element(page.getByRole('heading', { name: 'Wired Event Camera' })).toBeVisible();
		expect(view.container.querySelector('[data-camera-battery-toggle]')).toBeNull();
		expect(view.container.querySelector('video')).not.toBeNull();

		await view.unmount();
	});

	it('renders all 8 canonical detections, gray-outs unsupported ones, and toggles supported detectors', async () => {
		await page.viewport(1440, 900);
		mockState.cameraId = 'wired-event-only';
		mockState.setMotionDetection.mockClear();
		const details = makeArgusDetails(false);
		details.camera = {
			...details.camera,
			id: 'wired-event-only',
			ip: '192.0.2.88',
			name: 'Tapo Camera',
			backend: 'retina',
			transport: 'tcp',
			is_reolink: false,
			event_types: ['person', 'tamper']
		};
		details.motion_detection = {
			supported: true,
			controllable: true,
			enabled: true,
			error: null,
			detections: [
				{
					detection_type: 'motion',
					supported: true,
					controllable: true,
					enabled: true,
					error: null
				},
				{
					detection_type: 'line_crossing',
					supported: true,
					controllable: true,
					enabled: false,
					error: null
				}
			]
		};
		mockState.details = details;

		const view = await render(CameraPage);
		await expect.element(page.getByRole('heading', { name: 'Tapo Camera' })).toBeVisible();

		const intrusionCard = view.container.querySelector('[data-detection-type="intrusion"]');
		expect(intrusionCard?.getAttribute('data-detection-supported')).toBe('false');
		expect(intrusionCard?.className).toContain('opacity-45');
		const intrusionSwitch = page
			.getByRole('switch', { name: 'Intrusion detection' })
			.element() as HTMLInputElement;
		expect(intrusionSwitch.disabled).toBe(true);

		const lineSwitch = page.getByRole('switch', { name: 'Line crossing detection' });
		await userEvent.click(lineSwitch);
		expect(mockState.setMotionDetection).toHaveBeenCalledWith(
			'wired-event-only',
			true,
			'line_crossing'
		);

		await view.unmount();
	});

	it('hides removal controls from non-administrators and restores focus on cancel for administrators', async () => {
		await page.viewport(1440, 900);
		mockState.cameraId = 'argus-solar';
		mockState.details = makeArgusDetails(false);
		mockState.settings = [makeArgusSettings('rev-1')];
		mockState.removeCamera.mockReset();
		mockState.goto.mockReset();

		mockState.accessRole = 'user';
		const viewerView = await render(CameraPage);
		await expect.element(page.getByRole('heading', { name: 'Argus Solar' })).toBeVisible();
		expect(viewerView.container.querySelector('[data-remove-camera-trigger]')).toBeNull();
		await viewerView.unmount();

		mockState.accessRole = 'administrator';
		const adminView = await render(CameraPage);
		const trigger = page.getByRole('button', { name: 'Remove camera' });
		await expect.element(trigger).toBeVisible();
		await trigger.click();

		const dialog = page.getByRole('dialog');
		await expect.element(dialog).toBeVisible();
		expect(document.activeElement).toBe(dialog.getByRole('button', { name: 'Cancel' }).element());
		await expect.element(page.getByRole('heading', { name: 'Remove Argus Solar?' })).toBeVisible();
		await expect
			.element(
				dialog.getByText('Existing recordings and event history on disk will not be deleted.')
			)
			.toBeVisible();

		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		expect(mockState.removeCamera).not.toHaveBeenCalled();
		expect(document.activeElement).toBe(trigger.element());

		await trigger.click();
		await expect.element(dialog).toBeVisible();
		for (const listener of mockState.accessListeners) {
			listener({ status: 'authenticated', session: { role: 'user' } });
		}
		await expect.element(dialog).not.toBeInTheDocument();
		await adminView.unmount();
	});

	it('handles pending state, 409 revision conflicts, 503 stop errors, and navigates to /cameras when confirmed on desktop and mobile', async () => {
		await page.viewport(1440, 900);
		mockState.cameraId = 'argus-solar';
		mockState.accessRole = 'administrator';
		mockState.details = makeArgusDetails(false);
		mockState.settings = [makeArgusSettings('rev-1')];
		mockState.goto.mockReset();
		mockState.removeCamera.mockReset();
		let releaseFirstAttempt!: () => void;
		mockState.removeCamera
			.mockImplementationOnce(
				() =>
					new Promise<void>((_resolve, reject) => {
						releaseFirstAttempt = () =>
							reject(
								new ConfigurationRequestError('configuration changed before removal', {
									code: ConfigurationErrorCode.CONFLICT,
									currentRevision: 'rev-2',
									issues: []
								})
							);
					})
			)
			.mockRejectedValueOnce(
				new Error('camera stop could not be confirmed; retry removal after its workers retire')
			)
			.mockResolvedValueOnce(undefined);

		const desktopView = await render(CameraPage);
		await page.getByRole('button', { name: 'Remove camera' }).click();
		const dialog = page.getByRole('dialog');
		mockState.settings = [makeArgusSettings('rev-2')];
		await dialog.getByRole('button', { name: 'Remove camera' }).click();
		await expect.element(dialog.getByRole('button', { name: 'Removing camera…' })).toBeDisabled();
		await expect.element(dialog.getByRole('button', { name: 'Cancel' })).toBeDisabled();
		await userEvent.keyboard('{Escape}');
		await userEvent.keyboard('{Escape}');
		await expect.element(dialog).toBeVisible();
		releaseFirstAttempt();
		await expect
			.element(dialog.getByRole('alert'))
			.toHaveTextContent(
				'configuration changed before removal (current revision rev-2) Latest configuration loaded — review and confirm removal again.'
			);
		expect(mockState.removeCamera).toHaveBeenNthCalledWith(1, '192.0.2.35', 'rev-1');

		await dialog.getByRole('button', { name: 'Retry removal' }).click();
		await expect
			.element(dialog.getByRole('alert'))
			.toHaveTextContent(
				'camera stop could not be confirmed; retry removal after its workers retire'
			);
		expect(mockState.removeCamera).toHaveBeenNthCalledWith(2, '192.0.2.35', 'rev-2');
		expect(mockState.goto).not.toHaveBeenCalled();

		await dialog.getByRole('button', { name: 'Retry removal' }).click();
		expect(mockState.removeCamera).toHaveBeenNthCalledWith(3, '192.0.2.35', 'rev-2');
		expect(mockState.goto).toHaveBeenCalledWith('/cameras');
		await desktopView.unmount();

		await page.viewport(390, 844);
		mockState.settings = [makeArgusSettings('rev-1')];
		mockState.goto.mockReset();
		mockState.removeCamera.mockReset();
		mockState.removeCamera.mockResolvedValueOnce(undefined);
		const mobileView = await render(CameraPage);
		await page.getByRole('button', { name: 'Settings', exact: true }).click();
		const mobileTrigger = page.getByRole('button', { name: 'Remove camera' });
		await expect.element(mobileTrigger).toBeVisible();
		await mobileTrigger.click();
		await page.getByRole('dialog').getByRole('button', { name: 'Remove camera' }).click();
		expect(mockState.removeCamera).toHaveBeenCalledWith('192.0.2.35', 'rev-1');
		expect(mockState.goto).toHaveBeenCalledWith('/cameras');
		await mobileView.unmount();
	});

	it('gives mobile detection switches a 44x44px label tap target', async () => {
		await page.viewport(390, 844);
		mockState.accessRole = 'administrator';
		mockState.details = makeArgusDetails(false);
		mockState.settings = [makeArgusSettings('rev-1')];
		const view = await render(CameraPage);
		const switchLocator = page.getByRole('switch', { name: 'Motion detection' });
		await expect.element(switchLocator).toBeVisible();
		const label = (switchLocator.element() as HTMLElement).closest('label');
		expect(label).not.toBeNull();
		const rect = label!.getBoundingClientRect();
		expect(rect.width).toBeGreaterThanOrEqual(44);
		expect(rect.height).toBeGreaterThanOrEqual(44);
		await view.unmount();
	});

	it('discards stale refreshCamera and saveManufacturer failures after switching cameras', async () => {
		await page.viewport(1440, 900);
		mockState.accessRole = 'administrator';
		const cam1 = makeArgusDetails(false);
		const cam2: CameraDetailsResponse = {
			...cam1,
			camera: {
				...cam1.camera,
				id: 'cam-2',
				ip: '192.0.2.36',
				name: 'Back Porch',
				manufacturer: 'Dahua'
			},
			health: cam1.health
				? {
						...cam1.health,
						id: 'cam-2',
						ip: '192.0.2.36',
						name: 'Back Porch',
						manufacturer: 'Dahua'
					}
				: null
		};
		const cam1Refresh = Promise.withResolvers<CameraDetailsResponse | null>();
		const cam1Manufacturer = Promise.withResolvers<string | null>();
		let detailsCalls = 0;
		mockState.getCameraDetails = async (id: string) => {
			detailsCalls += 1;
			if (id === 'argus-solar' && detailsCalls > 1) return cam1Refresh.promise;
			return id === 'cam-2' ? cam2 : cam1;
		};
		mockState.setCameraManufacturer = async () => cam1Manufacturer.promise;
		mockState.settings = [
			makeArgusSettings('rev-1'),
			{ ...makeArgusSettings('rev-2'), id: 'cam-2', ip: '192.0.2.36', display_name: 'Back Porch' }
		];
		setMockCameraId('argus-solar');

		const view = await render(CameraPage);
		await expect.element(page.getByRole('heading', { name: 'Argus Solar' })).toBeVisible();

		await page.getByRole('button', { name: 'Edit manufacturer', exact: true }).click();
		await page.getByRole('button', { name: 'Save manufacturer', exact: true }).click();
		await page.getByRole('button', { name: 'Refresh camera information', exact: true }).click();

		setMockCameraId('cam-2');
		await expect.element(page.getByRole('heading', { name: 'Back Porch' })).toBeVisible();

		cam1Manufacturer.reject(new Error('Stale manufacturer save error'));
		cam1Refresh.reject(new Error('Stale camera details error'));
		await Promise.resolve();
		await Promise.resolve();

		await expect.element(page.getByRole('heading', { name: 'Back Porch' })).toBeVisible();
		expect(view.container.textContent).not.toContain('Stale manufacturer save error');
		expect(view.container.textContent).not.toContain('Stale camera details error');
		mockState.getCameraDetails = null;
		mockState.setCameraManufacturer = null;
		await view.unmount();
	});

	it('exports sanitized camera info for the Hardware discussion thread', async () => {
		await page.viewport(1440, 900);
		mockState.accessRole = 'administrator';
		mockState.details = makeArgusDetails(false);
		mockState.settings = [makeArgusSettings('rev-1')];
		setMockCameraId('argus-solar');

		const view = await render(CameraPage);
		await expect.element(page.getByRole('heading', { name: 'Argus Solar' })).toBeVisible();

		await page.getByRole('button', { name: 'Export for discussion', exact: true }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Export camera info for Hardware discussion' }))
			.toBeVisible();

		const preview = document.querySelector<HTMLElement>('[data-discussion-export-preview]');
		expect(preview).not.toBeNull();
		expect(preview!.textContent).toContain('Camera: Reolink Argus');
		expect(preview!.textContent).toContain('Protocol: Battery / solar push');
		expect(preview!.textContent).toContain('Status: working');
		expect(preview!.textContent).toContain('ip = "<camera_ip>"');
		expect(preview!.textContent).toContain('password = "{secret:CAMERA_PASSWORD}"');
		expect(preview!.textContent).not.toContain('192.0.2.35');

		await page.getByRole('button', { name: 'Not working', exact: true }).first().click();
		await expect.poll(() => preview!.textContent).toContain('Status: not working');

		await page.getByRole('button', { name: 'Close discussion export dialog' }).click();
		await view.unmount();
	});

	it('gates the hardware sleep button on Tapo imaging support or active privacy', async () => {
		await page.viewport(1440, 900);
		mockState.accessRole = 'administrator';
		mockState.planConfigurationChange.mockClear();
		mockState.applyConfigurationPlan.mockClear();
		const baseTapo = (imaging: boolean, privacyActive: boolean): CameraDetailsResponse => ({
			camera: {
				id: '192.0.2.44',
				ip: '192.0.2.44',
				name: 'Tapo C225',
				manufacturer: 'TP-Link',
				model: 'Tapo C225',
				firmware_version: '1.3.2',
				is_reolink: false,
				capabilities: {
					ptz: true,
					audio: true,
					events: true,
					recording: true,
					analytics: false,
					imaging,
					two_way_audio: false
				},
				profiles: [
					{
						name: 'mainStream',
						stream: 'main',
						encoding: 'h264',
						resolution: '2688x1520',
						framerate: 25,
						bitrate_kbps: 2048,
						gop: 25,
						h264_profile: 'Main',
						audio: null
					}
				]
			},
			health: {
				id: '192.0.2.44',
				ip: '192.0.2.44',
				name: 'Tapo C225',
				manufacturer: 'TP-Link',
				model: 'Tapo C225',
				firmware_version: '1.3.2',
				backend: 'retina',
				transport: 'tcp',
				lifecycle: 'connected',
				state: 'healthy',
				reason: 'healthy',
				detail: 'Connected',
				last_error: null,
				configured_profiles: [
					{
						name: 'mainStream',
						stream: 'main',
						encoding: 'h264',
						resolution: '2688x1520',
						framerate: 25,
						bitrate_kbps: 2048,
						gop: 25,
						h264_profile: 'Main',
						audio: null
					}
				],
				streams: [],
				privacy: {
					configured: privacyActive,
					active: privacyActive,
					enabled: privacyActive,
					timezone: 'UTC',
					next_transition_at_ms: null,
					configured_source: privacyActive ? 'camera' : 'none',
					effective_source: privacyActive ? 'camera' : 'none',
					override_expires_at_ms: null,
					override_actor: null,
					override_reason: null,
					blocked_capabilities: privacyActive ? ['live'] : [],
					error: null,
					revision: 1
				}
			},
			motion_detection: { supported: false, controllable: false, enabled: null, error: null }
		});

		// 1. ONVIF-only Tapo (no imaging capability, awake) hides Sleep button.
		mockState.details = baseTapo(false, false);
		mockState.settings = [];
		setMockCameraId('192.0.2.44');
		const hiddenView = await render(CameraPage);
		await expect.element(page.getByRole('heading', { name: 'Tapo C225' })).toBeVisible();
		expect(document.querySelector('[data-camera-privacy-sleep-toggle]')).toBeNull();
		await hiddenView.unmount();

		// 2. Tapo with verified imaging capability shows Sleep button and applies privacy plan.
		mockState.details = baseTapo(true, false);
		const sleepView = await render(CameraPage);
		await expect.element(page.getByRole('heading', { name: 'Tapo C225' })).toBeVisible();
		const sleepButton = page.getByRole('button', { name: 'Sleep camera', exact: true });
		await expect.element(sleepButton).toBeVisible();
		await sleepButton.click();
		await expect.poll(() => mockState.planConfigurationChange.mock.calls.length).toBe(1);
		expect(mockState.planConfigurationChange).toHaveBeenCalledWith(
			expect.objectContaining({
				expected_configuration_revision: 'rev-1',
				targets: { mode: 'camera-ids', camera_ids: ['192.0.2.44'] },
				change: {
					mode: 'privacy',
					patch: {
						schedule: expect.objectContaining({
							operation: 'set',
							value: expect.objectContaining({
								enabled: true,
								keep_camera_connected: false
							})
						})
					}
				}
			})
		);
		await expect.poll(() => mockState.applyConfigurationPlan.mock.calls.length).toBe(1);
		await sleepView.unmount();

		// 3. Camera stuck in privacy mode without imaging still shows Wake buttons.
		mockState.details = baseTapo(false, true);
		const wakeView = await render(CameraPage);
		await expect.element(page.getByRole('heading', { name: 'Tapo C225' })).toBeVisible();
		expect(
			document.querySelector('[data-camera-privacy-sleep-toggle="192.0.2.44"]')
		).not.toBeNull();
		expect(document.querySelector('[data-camera-privacy-wake="192.0.2.44"]')).not.toBeNull();
		await wakeView.unmount();
	});
});
