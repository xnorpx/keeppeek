<script lang="ts">
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import { useCapabilityState } from '$lib/capability-context';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { onMount, tick, untrack } from 'svelte';
	import CameraConfigurationEditor from '$lib/components/CameraConfigurationEditor.svelte';
	import CameraCatalogEvidence from '$lib/components/CameraCatalogEvidence.svelte';
	import CameraDiscussionExportDialog from '$lib/components/CameraDiscussionExportDialog.svelte';
	import CameraOverview from '$lib/components/CameraOverview.svelte';
	import DoorbellSettingsPanel from '$lib/components/DoorbellSettingsPanel.svelte';
	import RecordedAudioSettings from '$lib/components/RecordedAudioSettings.svelte';
	import PrivacyScheduleEditor from '$lib/components/PrivacyScheduleEditor.svelte';
	import PrivacyStatus from '$lib/components/PrivacyStatus.svelte';
	import RemoveCameraDialog from '$lib/components/RemoveCameraDialog.svelte';
	import { Button } from '$lib/components/ui/button/index.js';
	import MobileCameraPage, {
		type MobileCameraMode,
		type MobileRecentEvent
	} from '$lib/components/MobileCameraPage.svelte';
	import { canToggleHardwareSleep, hardwareSleepPrivacyPatch } from '$lib/camera-control';
	import { recoverRemoveCameraError } from '$lib/camera-inventory';
	import { bestCatalogCameraMatch, firstHttpCameraCatalogSource } from '$lib/camera-wizard';
	import { alignCameraDetections, detectionLabel } from '$lib/detections';
	import {
		cameraUiHref as resolveCameraUiHref,
		isBatteryCamera as isBatteryCameraHealth,
		isBatterySleeping,
		presentPeekRecordingDiagnostics
	} from '$lib/peek-camera';
	import {
		dashboardBatteryPreference,
		defaultPlaybackPreferences,
		loadPlaybackPreferences,
		savePlaybackPreferences,
		withDashboardBatteryPreference
	} from '$lib/playback-preferences';
	import { useControlClient } from '$lib/control-context';
	import { ConfigurationRequestError } from '$lib/configuration-error';
	import { presentCameraTalkback } from '$lib/talkback';
	import { useLivePeer } from '$lib/stream-peer-context';
	import type {
		CameraCatalogCamera,
		CameraCatalogInfo,
		CameraDetailsResponse,
		CameraHealth,
		CameraListItem,
		CameraSettings,
		CameraSettingsUpdate,
		ConfigurationSnapshot,
		MotionDetection,
		PrivacySchedulePatch,
		RecordedAudioSettings as RecordedAudioConfiguration,
		StreamHealth
	} from '$lib/types';
	import ArrowLeftIcon from '@lucide/svelte/icons/arrow-left';
	import CheckIcon from '@lucide/svelte/icons/check';
	import ChevronLeftIcon from '@lucide/svelte/icons/chevron-left';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import FileTextIcon from '@lucide/svelte/icons/file-text';
	import MoonIcon from '@lucide/svelte/icons/moon';
	import PencilIcon from '@lucide/svelte/icons/pencil';
	import PlayIcon from '@lucide/svelte/icons/play';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import RotateCcwIcon from '@lucide/svelte/icons/rotate-ccw';
	import SettingsIcon from '@lucide/svelte/icons/settings-2';
	import SunIcon from '@lucide/svelte/icons/sun';
	import Trash2Icon from '@lucide/svelte/icons/trash-2';
	import XIcon from '@lucide/svelte/icons/x';

	const REFRESH_INTERVAL_MS = 5_000;
	const numberFormatter = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
	const compactFormatter = new Intl.NumberFormat(undefined, {
		notation: 'compact',
		maximumFractionDigits: 1
	});
	const appearance = useOptionalAppearanceState();
	const livePeer = useLivePeer();
	const controlClient = useControlClient();
	const serverCapabilities = useCapabilityState();
	let preRecordingSupported = $derived(
		serverCapabilities.supports('keeppeek.recording.pre-roll.v1')
	);

	let details = $state.raw<CameraDetailsResponse | null>(null);
	let cameraSettings = $state.raw<CameraSettings | null>(null);
	let configurationSnapshot = $state.raw<ConfigurationSnapshot | null>(null);
	let serverHealth = $state.raw<CameraHealth | null>(null);
	let recentEvents = $state.raw<MobileRecentEvent[]>([]);
	let error = $state<string | null>(null);
	let configurationError = $state<string | null>(null);
	let configurationStatus = $state<string | null>(null);
	let editingConfiguration = $state(false);
	let exportDiscussionOpen = $state(false);
	let editingPrivacy = $state(false);
	let savingConfiguration = $state(false);
	let savingRecordedAudio = $state(false);
	let savingPrivacy = $state(false);
	let privacyError = $state<string | null>(null);
	let motionError = $state<string | null>(null);
	let loading = $state(true);
	let refreshing = $state(false);
	let testingConnection = $state(false);
	let connectionTestResult = $state<string | null>(null);
	let updatingMotion = $state(false);
	let updatingDetections = $state<Record<string, boolean>>({});
	let detectionErrors = $state<Record<string, string>>({});
	let editingManufacturer = $state(false);
	let manufacturerDraft = $state('');
	let manufacturerError = $state<string | null>(null);
	let updatingManufacturer = $state(false);
	let confirmRemoveOpen = $state(false);
	let removingCamera = $state(false);
	let removeCameraError = $state<string | null>(null);
	let removeSequence = 0;
	let catalogUrl = $state<string | null>(null);
	let catalogMatch = $state.raw<CameraCatalogCamera | null>(null);
	let catalogInfo = $state.raw<CameraCatalogInfo | null>(null);
	let mobileViewport = $state(false);
	let mobileMode = $state<MobileCameraMode>('live');
	let catalogLookupSequence = 0;
	let activeSection = $state('overview');
	let administrator = $state(false);
	let cameraId = $derived(
		page.url.searchParams.get('camera')?.trim() || page.url.searchParams.get('id')?.trim() || ''
	);
	let camera = $derived(details?.camera ?? null);
	let liveHealth = $derived(serverHealth ?? details?.health ?? null);
	let effectiveConfiguration = $derived(
		configurationSnapshot?.cameras.find((candidate) => candidate.camera.id === cameraId) ?? null
	);
	let privacySchedule = $derived(effectiveConfiguration?.privacy ?? null);
	let privacyStatus = $derived(
		liveHealth?.privacy ?? effectiveConfiguration?.privacy_status ?? null
	);
	let privacyActive = $derived(privacyStatus?.active === true);
	let playbackPreferences = $state.raw(defaultPlaybackPreferences());
	let isBatteryCamera = $derived(isBatteryCameraHealth(liveHealth));
	let canToggleHardwarePrivacySleep = $derived(
		administrator && !isBatteryCamera && canToggleHardwareSleep(camera, privacyActive)
	);
	let batterySleeping = $derived(
		isBatteryCamera && dashboardBatteryPreference(playbackPreferences, cameraId) === 'sleeping'
	);
	let cameraUiHref = $derived(resolveCameraUiHref(camera));
	let previewAvailable = $derived(
		camera !== null &&
			liveHealth !== null &&
			privacyStatus?.active !== true &&
			!batterySleeping &&
			liveHealth.state !== 'offline' &&
			liveHealth.configured_profiles.length > 0
	);
	let previewStream = $derived.by<'main' | 'sub'>(() => {
		const profiles = liveHealth?.configured_profiles.length
			? liveHealth.configured_profiles
			: (camera?.profiles ?? []);
		return (
			profiles.find((profile) => profile.stream === 'sub' && profile.encoding === 'h264')?.stream ??
			profiles.find((profile) => profile.encoding === 'h264')?.stream ??
			profiles.at(-1)?.stream ??
			'main'
		);
	});
	type LivePreview = { cameraId: string; stream: 'main' | 'sub'; offset: number };
	let livePreview = $state.raw<LivePreview | null>(null);
	let activePreviewStream = $derived.by<'main' | 'sub'>(() => {
		if (livePreview?.cameraId === cameraId) return livePreview.stream;
		const track = livePeer.track(cameraId);
		const activeVariant = track?.liveQuality?.activeVariantId;
		if (activeVariant === 'main' || activeVariant === 'sub') return activeVariant;
		if (track?.confirmedVideoVariant) return track.confirmedVideoVariant;
		if (track?.status === 'live') return track.activeStream;
		return previewStream;
	});
	let liveAudioStreams = $derived(
		(liveHealth?.streams ?? []).filter(
			(stream) =>
				stream.type.toLowerCase().startsWith('audio') || stream.codec?.toLowerCase() === 'aac'
		)
	);
	let configuredAudioProfiles = $derived(
		(camera?.profiles ?? []).filter(
			(profile) => profile.audio !== null && profile.audio !== undefined
		)
	);
	let hasAudio = $derived(
		camera?.capabilities?.audio === true ||
			configuredAudioProfiles.length > 0 ||
			liveAudioStreams.length > 0
	);
	let listenMuted = $state(false);
	let talkbackSupported = $derived(
		livePeer.canUseMicrophone &&
			(livePeer.cameraAudioAssets?.[cameraId]?.twoWayAudio === true ||
				camera?.capabilities?.two_way_audio === true)
	);
	let talkbackEvaluation = $derived(
		presentCameraTalkback(camera?.capabilities, livePeer.cameraAudioAssets?.[cameraId])
	);
	let talkbackActive = $derived(
		typeof livePeer.isTalkbackActiveFor === 'function'
			? livePeer.isTalkbackActiveFor(cameraId)
			: livePeer.talkbackActive
	);
	let talkbackError = $derived(livePeer.talkbackError);
	let doorbellCapabilities = $derived(
		livePeer.cameraAudioAssets?.[cameraId]?.doorbell ??
			(camera?.capabilities?.doorbell
				? {
						autoReply: camera.capabilities.doorbell.auto_reply,
						doorbellVolumes: camera.capabilities.doorbell.doorbell_volumes,
						buttonSound: camera.capabilities.doorbell.button_sound,
						doorbellLed: camera.capabilities.doorbell.doorbell_led,
						chimeSettings: camera.capabilities.doorbell.chime_settings,
						hardwiredChime: camera.capabilities.doorbell.hardwired_chime
					}
				: undefined)
	);
	let doorbellQuickReplies = $derived(
		livePeer.cameraAudioAssets?.[cameraId]?.quickReplies ??
			(camera?.quick_replies ?? []).map((asset) => ({
				id: asset.asset_id,
				label: asset.display_name
			}))
	);
	let doorbellChimes = $derived(
		livePeer.cameraAudioAssets?.[cameraId]?.chimes ??
			(camera?.chimes ?? []).map((asset) => ({
				id: asset.asset_id,
				label: asset.display_name
			}))
	);
	async function toggleTalkback(): Promise<void> {
		if (!camera) return;
		if (talkbackActive) {
			await livePeer.stopTalkback();
		} else {
			await livePeer.startTalkback({ sourceId: camera.id });
		}
	}
	const previewLifetime = $derived({
		cameraId,
		available: previewAvailable,
		controller: new AbortController()
	});
	$effect.pre(() => {
		const { controller } = previewLifetime;
		return () => controller.abort();
	});
	$effect(() => {
		if (
			livePreview &&
			(!previewAvailable ||
				livePreview.cameraId !== cameraId ||
				livePeer.track(livePreview.cameraId)?.restoredSavedTiming)
		)
			livePreview = null;
	});
	function toggleBatterySleep(): void {
		if (!cameraId || !isBatteryCamera) return;
		const nextPreference = batterySleeping ? 'live' : 'sleeping';
		playbackPreferences = withDashboardBatteryPreference(
			playbackPreferences,
			cameraId,
			nextPreference
		);
		try {
			savePlaybackPreferences(window.localStorage, playbackPreferences);
		} catch {
			// Keep in-memory state when localStorage is unavailable.
		}
	}

	function cameraPlan(id: string, preview: LivePreview | null) {
		return {
			cameraId: id,
			quality: 'auto' as const,
			audio: !listenMuted && hasAudio,
			...(preview?.cameraId === id
				? { variantId: preview.stream, liveAudioPreviewOffsetMs: preview.offset }
				: {})
		};
	}
	let livePlans = $derived(
		previewAvailable && camera?.id === cameraId ? [cameraPlan(cameraId, livePreview)] : []
	);
	async function previewLiveAudio(stream: 'main' | 'sub', offset: number | null) {
		if (!camera) throw new Error('The live camera is unavailable.');
		if (
			offset === null &&
			(!previewAvailable || !livePeer.sessionId || !livePeer.track(camera.id)?.subscribed)
		) {
			livePeer.cancelDisconnectedPreview(camera.id);
			livePreview = null;
			return;
		}
		if (!previewAvailable) throw new Error('The live camera is unavailable.');
		const id = camera.id;
		const lifetime = previewLifetime;
		const previous = livePreview;
		const candidate = offset === null ? null : { cameraId: id, stream, offset };
		try {
			void livePeer
				.resumeAudioPlayback()
				.catch((error) => console.warn('Audio playback could not resume', error));
			await livePeer.configure([cameraPlan(id, candidate)]);
			if (lifetime.controller.signal.aborted || lifetime !== previewLifetime) return;
			if (!previewAvailable) throw new Error('The live camera is unavailable.');
			if (offset !== null && livePeer.track(id)?.liveAudioPreviewOffsetMs !== offset)
				throw new Error('Reconnect the camera before previewing timing.');
			livePreview = candidate;
		} catch (cause) {
			if (!lifetime.controller.signal.aborted && lifetime === previewLifetime) {
				livePreview = previous;
				await livePeer.configure(livePlans).catch((restoreError) => {
					console.warn('Unable to restore the previous camera preview', restoreError);
				});
			}
			throw cause;
		}
	}
	let recordingDiagnostics = $derived(presentPeekRecordingDiagnostics(liveHealth));
	let capabilityItems = $derived.by(() => {
		const capabilities = camera?.capabilities;
		if (!capabilities) return [];
		const items: { label: string; value: string; supported: boolean; title?: string }[] = [
			{ label: 'PTZ', value: capabilities.ptz ? 'yes' : 'no', supported: capabilities.ptz },
			{ label: 'Audio', value: capabilities.audio ? 'yes' : 'no', supported: capabilities.audio },
			{
				label: 'Events',
				value: capabilities.events ? 'yes' : 'no',
				supported: capabilities.events
			},
			{
				label: 'On-camera recording',
				value: capabilities.recording ? 'yes' : 'no',
				supported: capabilities.recording
			},
			{
				label: 'Analytics',
				value: capabilities.analytics ? 'yes' : 'no',
				supported: capabilities.analytics
			},
			{
				label: 'Imaging',
				value: capabilities.imaging ? 'yes' : 'no',
				supported: capabilities.imaging
			},
			{
				label: 'Talkback',
				value: talkbackEvaluation.label,
				supported: talkbackEvaluation.status === 'supported',
				title: talkbackEvaluation.reason
			}
		];
		if (liveHealth?.dimensions?.recording_requested) {
			const recording = recordingDiagnostics.state === 'recording';
			items.push({
				label: 'Server recording',
				value: recording ? 'yes' : 'no',
				supported: recording
			});
		}
		return items;
	});

	onMount(() => {
		try {
			playbackPreferences = loadPlaybackPreferences(window.localStorage);
		} catch {
			playbackPreferences = defaultPlaybackPreferences();
		}
		const closeAccessState =
			typeof controlClient.onAccessState === 'function'
				? controlClient.onAccessState((state) => {
						administrator = state.session?.role === 'administrator';
						if (!administrator) {
							removeSequence += 1;
							confirmRemoveOpen = false;
							removingCamera = false;
							removeCameraError = null;
						}
					})
				: () => {};
		const releasePeer = livePeer.hold();
		const media = window.matchMedia('(max-width: 767px)');
		const update = () => (mobileViewport = media.matches);
		update();
		media.addEventListener('change', update);
		return () => {
			closeAccessState();
			media.removeEventListener('change', update);
			releasePeer();
		};
	});

	$effect(() => {
		if (loading || !details || mobileViewport) return;
		const sectionIds = [
			'overview',
			'configuration',
			'privacy',
			'connection',
			'events',
			'streams',
			'audio',
			'advanced'
		];
		const targets = sectionIds
			.map((id) => document.getElementById(id))
			.filter((el): el is HTMLElement => el !== null);
		if (targets.length === 0) return;

		const observer = new IntersectionObserver(
			(entries) => {
				for (const entry of entries) {
					if (entry.isIntersecting) {
						activeSection = entry.target.id;
						break;
					}
				}
			},
			{ rootMargin: '-20% 0px -65% 0px', threshold: 0 }
		);
		for (const el of targets) observer.observe(el);
		return () => observer.disconnect();
	});

	$effect(() => {
		if (loading) return;
		const plans = livePlans;
		untrack(() => {
			void livePeer.configure(plans, 'reconcile').catch((cause) => {
				console.error('Unable to configure Camera live preview', cause);
			});
		});
	});

	$effect(() => {
		const id = cameraId;
		if (!id) {
			details = null;
			serverHealth = null;
			error = 'Choose a camera from Peek or Health.';
			loading = false;
			return;
		}

		const controller = new AbortController();
		loading = true;
		error = null;
		motionError = null;
		detectionErrors = {};
		updatingDetections = {};
		manufacturerError = null;
		configurationError = null;
		configurationStatus = null;
		privacyError = null;
		recentEvents = [];
		editingConfiguration = false;
		exportDiscussionOpen = false;
		editingPrivacy = false;
		editingManufacturer = false;
		confirmRemoveOpen = false;
		removingCamera = false;
		removeCameraError = null;
		removeSequence += 1;
		void loadCamera(id, controller.signal);
		const timer = window.setInterval(() => {
			if (document.visibilityState === 'visible') void refreshHealth(id);
		}, REFRESH_INTERVAL_MS);
		return () => {
			controller.abort();
			window.clearInterval(timer);
		};
	});

	async function loadCamera(id: string, signal?: AbortSignal): Promise<boolean> {
		try {
			const [nextDetails, settingsResult, privacyResult] = await Promise.all([
				controlClient.getCameraDetails(id, signal),
				controlClient.getCameraSettings().then(
					(value) => ({ value, error: null }),
					(cause: unknown) => ({
						value: [] as CameraSettings[],
						error: cause instanceof Error ? cause.message : 'Camera configuration is unavailable.'
					})
				),
				controlClient.getConfigurationSnapshot().then(
					(value) => ({ value, error: null }),
					(cause: unknown) => ({
						value: null,
						error: cause instanceof Error ? cause.message : 'Privacy configuration is unavailable.'
					})
				)
			]);
			if (signal?.aborted || id !== cameraId) return false;
			details = nextDetails;
			serverHealth = nextDetails.health;
			cameraSettings =
				settingsResult.value.find(
					(candidate) => candidate.id === id || candidate.ip === nextDetails.camera.ip
				) ?? null;
			configurationSnapshot = privacyResult.value;
			privacyError = privacyResult.error;
			configurationError =
				settingsResult.error ??
				(cameraSettings === null ? 'Camera configuration is unavailable for this source.' : null);
			void loadCatalogReference(nextDetails.camera, id, signal);
			void loadRecentEvents(id, signal);
			error = null;
			return true;
		} catch (cause) {
			if (signal?.aborted || id !== cameraId) return false;
			error = cause instanceof Error ? cause.message : 'Camera information is unavailable.';
			return false;
		} finally {
			if (!signal?.aborted && id === cameraId) loading = false;
		}
	}

	async function loadRecentEvents(id: string, signal?: AbortSignal): Promise<void> {
		if (typeof controlClient.searchEventMetadata !== 'function') return;
		try {
			const endMs = Date.now();
			const page = await controlClient.searchEventMetadata({
				sourceIds: [id],
				streamId: 'main',
				startMs: endMs - 30 * 86_400_000,
				endMs,
				pageSize: 3,
				signal
			});
			if (signal?.aborted || id !== cameraId) return;
			recentEvents = page.hits.map((hit) => ({
				id: hit.eventId,
				kind: hit.eventType,
				start_time_ms: hit.startMs
			}));
		} catch {
			// Keep the fallback notice when event history is unavailable.
		}
	}

	async function loadCatalogReference(
		camera: CameraListItem,
		id: string,
		signal?: AbortSignal
	): Promise<void> {
		const sequence = ++catalogLookupSequence;
		catalogUrl = null;
		catalogMatch = null;
		const model = camera.model?.trim();
		if (!model) return;
		try {
			const [matches, info] = await Promise.all([
				controlClient.searchCameraCatalog(model, {
					limit: 20,
					ip: camera.ip
				}),
				catalogInfo
					? Promise.resolve(catalogInfo)
					: typeof controlClient.getCameraCatalog === 'function'
						? controlClient.getCameraCatalog().catch(() => null)
						: Promise.resolve(null)
			]);
			if (signal?.aborted || id !== cameraId || sequence !== catalogLookupSequence) return;
			const match = bestCatalogCameraMatch(matches, camera.manufacturer, model);
			catalogMatch = match;
			if (info) catalogInfo = info;
			catalogUrl = match ? firstHttpCameraCatalogSource(match.sources) : null;
		} catch {
			if (!signal?.aborted && id === cameraId && sequence === catalogLookupSequence) {
				catalogUrl = null;
				catalogMatch = null;
			}
		}
	}

	async function refreshHealth(id: string) {
		try {
			const nextHealth = await controlClient.getHealth();
			if (id !== cameraId) return;
			serverHealth = nextHealth.cameras.find((candidate) => candidate.id === id) ?? null;
		} catch {
			// Keep the last successful health sample visible during a transient refresh failure.
		}
	}

	async function refreshCamera() {
		if (!cameraId) return;
		refreshing = true;
		await loadCamera(cameraId);
		refreshing = false;
	}

	async function openConfiguration(): Promise<void> {
		if (!cameraSettings) return;
		configurationError = null;
		configurationStatus = null;
		editingConfiguration = true;
		await tick();
		if (!mobileViewport) {
			document.getElementById('configuration')?.scrollIntoView({
				behavior: 'smooth',
				block: 'start'
			});
		}
	}

	function closeConfiguration(): void {
		editingConfiguration = false;
		if (mobileMode === 'settings') mobileMode = 'live';
	}

	function closePrivacy(): void {
		editingPrivacy = false;
	}

	async function openPrivacy(): Promise<void> {
		privacyError = null;
		editingPrivacy = true;
		await tick();
		document.getElementById('privacy')?.scrollIntoView({ behavior: 'smooth', block: 'start' });
	}

	function setMobileMode(mode: MobileCameraMode): void {
		mobileMode = mode;
		if (mode === 'settings') void openConfiguration();
	}

	async function saveConfiguration(update: CameraSettingsUpdate): Promise<void> {
		const target = cameraSettings;
		const id = cameraId;
		if (!target || savingConfiguration) return;
		savingConfiguration = true;
		configurationError = null;
		configurationStatus = null;
		try {
			const result = await controlClient.updateCamera(target.ip, {
				...update,
				expected_configuration_revision: target.configuration_revision
			});
			if (cameraId !== id) return;
			cameraSettings = result.camera;
			configurationStatus = result.restart_required
				? 'Camera settings saved. Restart KeepPeek from System settings to apply them.'
				: 'Camera settings saved.';
			closeConfiguration();
		} catch (cause) {
			if (cameraId !== id) return;
			if (cause instanceof ConfigurationRequestError) {
				const current = await controlClient.getCameraSettings().catch(() => []);
				if (cameraId !== id) return;
				cameraSettings =
					current.find((candidate) => candidate.id === id || candidate.ip === target.ip) ??
					cameraSettings;
			}
			configurationError =
				cause instanceof Error ? cause.message : 'Camera settings were not saved.';
		} finally {
			savingConfiguration = false;
		}
	}

	async function saveRecordedAudio(
		settings: RecordedAudioConfiguration,
		revision: string,
		kind: 'live_audio' | 'recorded_audio' = 'recorded_audio'
	): Promise<CameraSettings> {
		const target = cameraSettings;
		const id = cameraId;
		if (!target || savingRecordedAudio) throw new Error('Camera settings are unavailable.');
		savingRecordedAudio = true;
		try {
			const result = await controlClient.updateCamera(target.ip, {
				[kind]: settings,
				expected_configuration_revision: revision
			});
			if (result.camera.id !== target.id) throw new Error('Unexpected camera settings response.');
			if (cameraId === id) cameraSettings = result.camera;
			return result.camera;
		} catch (cause) {
			if (cause instanceof ConfigurationRequestError && cameraId === id) {
				const current = await controlClient.getCameraSettings().catch(() => []);
				if (cameraId === id)
					cameraSettings = current.find((entry) => entry.id === target.id) ?? cameraSettings;
			}
			throw cause;
		} finally {
			savingRecordedAudio = false;
		}
	}

	async function toggleHardwareSleep(): Promise<void> {
		const targetCamera = camera;
		const id = cameraId;
		if (!targetCamera || savingPrivacy) return;
		if (!configurationSnapshot) {
			try {
				configurationSnapshot = await controlClient.getConfigurationSnapshot();
			} catch (cause) {
				if (cameraId === id) {
					privacyError =
						cause instanceof Error ? cause.message : 'Configuration snapshot is unavailable.';
				}
				return;
			}
			if (cameraId !== id) return;
		}
		await savePrivacy(hardwareSleepPrivacyPatch(!privacyActive));
	}

	async function savePrivacy(patch: PrivacySchedulePatch): Promise<void> {
		const targetCamera = camera;
		const snapshot = configurationSnapshot;
		const id = cameraId;
		if (!targetCamera || !snapshot || savingPrivacy) return;
		savingPrivacy = true;
		privacyError = null;
		try {
			const plan = await controlClient.planConfigurationChange({
				expected_configuration_revision: snapshot.configuration_revision,
				targets: { mode: 'camera-ids', camera_ids: [targetCamera.id] },
				change: { mode: 'privacy', patch: { schedule: patch } }
			});
			if (cameraId !== id) return;
			if (!plan.valid) {
				throw new Error(
					plan.issues
						.map((issue) => issue.message)
						.filter(Boolean)
						.join(' ') || 'Privacy schedule is invalid.'
				);
			}
			const result = await controlClient.applyConfigurationPlan(
				plan.plan_id,
				plan.configuration_revision
			);
			if (cameraId !== id) return;
			configurationSnapshot = result.snapshot;
			editingPrivacy = false;
			configurationStatus = 'Privacy schedule saved. Server enforcement updated.';
			await refreshHealth(targetCamera.id);
		} catch (cause) {
			if (cameraId === id) {
				privacyError = cause instanceof Error ? cause.message : 'Privacy schedule was not saved.';
			}
		} finally {
			savingPrivacy = false;
		}
	}

	async function testConnection(): Promise<void> {
		if (!cameraId || testingConnection) return;
		testingConnection = true;
		connectionTestResult = null;
		const succeeded = await loadCamera(cameraId);
		connectionTestResult = succeeded
			? `Connection verified · ${serverHealth?.state ?? details?.health?.state ?? 'health unavailable'}`
			: `Connection failed · ${error ?? 'camera information unavailable'}`;
		testingConnection = false;
	}

	async function updateMotion(enabled: boolean) {
		const targetId = camera?.id;
		if (!targetId || updatingMotion) return;
		updatingMotion = true;
		motionError = null;
		try {
			const motionDetection = await controlClient.setMotionDetection(targetId, enabled);
			if (details?.camera.id === targetId && cameraId === targetId) {
				details = { ...details, motion_detection: motionDetection };
			}
		} catch (cause) {
			if (cameraId === targetId) {
				motionError =
					cause instanceof Error ? cause.message : 'Camera motion setting was not updated.';
			}
		} finally {
			if (cameraId === targetId) {
				updatingMotion = false;
			}
		}
	}

	function handleMotionChange(event: Event) {
		void updateMotion((event.currentTarget as HTMLInputElement).checked);
	}

	async function updateDetection(detectionType: string, enabled: boolean) {
		const targetId = camera?.id;
		if (!targetId || updatingDetections[detectionType]) return;
		updatingDetections = { ...updatingDetections, [detectionType]: true };
		const nextErrors = { ...detectionErrors };
		delete nextErrors[detectionType];
		detectionErrors = nextErrors;
		try {
			const motionDetection = await controlClient.setMotionDetection(
				targetId,
				enabled,
				detectionType
			);
			if (details?.camera.id === targetId && cameraId === targetId) {
				details = { ...details, motion_detection: motionDetection };
			}
		} catch (cause) {
			if (cameraId === targetId) {
				detectionErrors = {
					...detectionErrors,
					[detectionType]:
						cause instanceof Error
							? cause.message
							: `${detectionLabel(detectionType)} detection was not updated.`
				};
			}
		} finally {
			if (cameraId === targetId) {
				updatingDetections = { ...updatingDetections, [detectionType]: false };
			}
		}
	}

	function handleDetectionChange(detectionType: string, event: Event) {
		void updateDetection(detectionType, (event.currentTarget as HTMLInputElement).checked);
	}

	function editManufacturer() {
		if (!camera) return;
		manufacturerDraft = camera.manufacturer ?? '';
		manufacturerError = null;
		editingManufacturer = true;
	}

	function cancelManufacturerEdit() {
		editingManufacturer = false;
		manufacturerError = null;
	}

	function openRemoveCamera(): void {
		if (!administrator || !cameraSettings || removingCamera) return;
		removeCameraError = null;
		confirmRemoveOpen = true;
	}

	function cancelRemoveCamera(): void {
		if (removingCamera) return;
		confirmRemoveOpen = false;
		removeCameraError = null;
	}

	async function confirmRemoveCamera(): Promise<void> {
		const target = cameraSettings;
		const activeCameraId = cameraId;
		if (!administrator || !target || removingCamera) return;
		const sequence = ++removeSequence;
		removingCamera = true;
		removeCameraError = null;
		try {
			await controlClient.removeCamera(target.ip, target.configuration_revision);
			if (sequence !== removeSequence || cameraId !== activeCameraId || !administrator) return;
			confirmRemoveOpen = false;
			await goto(resolve('/cameras'));
		} catch (cause) {
			if (sequence !== removeSequence || cameraId !== activeCameraId) return;
			if (!administrator) {
				confirmRemoveOpen = false;
				removeCameraError = null;
				return;
			}
			const outcome = await recoverRemoveCameraError(
				cause,
				() => controlClient.getCameraSettings(),
				target.configuration_revision
			);
			if (sequence !== removeSequence || cameraId !== activeCameraId || !administrator) {
				if (!administrator) {
					confirmRemoveOpen = false;
					removeCameraError = null;
				}
				return;
			}
			if (outcome.refreshedSettings !== null) {
				cameraSettings =
					outcome.refreshedSettings.find(
						(candidate) => candidate.id === activeCameraId || candidate.ip === target.ip
					) ??
					(outcome.conflictRevision
						? { ...target, configuration_revision: outcome.conflictRevision }
						: target);
			} else if (outcome.conflictRevision) {
				cameraSettings = { ...target, configuration_revision: outcome.conflictRevision };
			}
			removeCameraError = outcome.message;
		} finally {
			if (sequence === removeSequence && cameraId === activeCameraId) removingCamera = false;
		}
	}

	function applyManufacturer(manufacturer: string | null) {
		const current = details;
		if (!current || current.camera.id !== camera?.id) return;
		details = { ...current, camera: { ...current.camera, manufacturer } };
	}

	async function saveManufacturer(manufacturer: string | null) {
		if (!camera || updatingManufacturer) return;
		const currentCamera = camera;
		const id = cameraId;
		updatingManufacturer = true;
		manufacturerError = null;
		try {
			const updated = await controlClient.setCameraManufacturer(currentCamera.id, manufacturer);
			if (cameraId !== id) return;
			applyManufacturer(updated);
			editingManufacturer = false;
			void loadCatalogReference({ ...currentCamera, manufacturer: updated }, currentCamera.id);
		} catch (cause) {
			if (cameraId === id) {
				manufacturerError =
					cause instanceof Error ? cause.message : 'Manufacturer override was not saved.';
			}
		} finally {
			updatingManufacturer = false;
		}
	}

	function handleManufacturerKeydown(event: KeyboardEvent) {
		if (event.key === 'Enter') {
			event.preventDefault();
			void saveManufacturer(manufacturerDraft);
		} else if (event.key === 'Escape') {
			cancelManufacturerEdit();
		}
	}

	function formatBitrate(kbps: number | null | undefined): string {
		if (kbps === null || kbps === undefined) return '—';
		return `${numberFormatter.format(kbps)} kbps`;
	}

	function formatBytes(bytes: number | null | undefined): string {
		if (bytes === null || bytes === undefined) return '—';
		if (bytes < 1_000) return `${bytes} B`;
		const units = ['kB', 'MB', 'GB', 'TB'];
		let value = bytes / 1_000;
		let unit = 0;
		while (value >= 1_000 && unit < units.length - 1) {
			value /= 1_000;
			unit += 1;
		}
		return `${value.toFixed(value >= 100 ? 0 : value >= 10 ? 1 : 2)} ${units[unit]}`;
	}

	function formatFrameSize(kilobytes: number | null | undefined): string {
		return kilobytes && kilobytes > 0 ? formatBytes(kilobytes * 1_000) : '—';
	}

	function formatAge(milliseconds: number | null | undefined): string {
		if (milliseconds === null || milliseconds === undefined) return '—';
		if (milliseconds < 1_000) return 'now';
		if (milliseconds < 60_000) return `${Math.round(milliseconds / 1_000)}s`;
		return `${Math.round(milliseconds / 60_000)}m`;
	}

	function streamLabel(stream: StreamHealth): string {
		if (stream.type === 'video_main') return 'Main video';
		if (stream.type === 'video_sub') return 'Sub video';
		if (stream.type === 'audio') return 'Audio';
		return stream.type.replaceAll('_', ' ');
	}

	function isAudioStream(stream: StreamHealth): boolean {
		return stream.type === 'audio' || stream.type.toLowerCase().startsWith('audio');
	}

	function stateClass(health: CameraHealth | null): string {
		if (isBatterySleeping(health)) return 'bg-muted-foreground';
		const state = health?.state;
		if (state === 'healthy') return 'bg-emerald-500';
		if (state === 'starting') return 'bg-sky-500';
		if (state === 'degraded' || state === 'stale') return 'bg-amber-500';
		return 'bg-red-500';
	}

	function portSummary(): string {
		if (!camera?.ports) return 'Unavailable';
		const ports = [
			camera.ports.http && `HTTP ${camera.ports.http}`,
			camera.ports.https && `HTTPS ${camera.ports.https}`,
			camera.ports.rtsp && `RTSP ${camera.ports.rtsp}`,
			camera.ports.onvif && `ONVIF ${camera.ports.onvif}`
		].filter(Boolean);
		return ports.length > 0 ? ports.join(' · ') : 'Unavailable';
	}

	function motionSummary(motionDetection: MotionDetection): string {
		if (motionDetection.enabled === true) return 'Enabled';
		if (motionDetection.enabled === false) return 'Disabled';
		return motionDetection.supported ? 'State unavailable' : 'Not reported';
	}
</script>

<svelte:head>
	<title>{camera ? `${camera.name ?? camera.id} - KeepPeek` : 'Camera - KeepPeek'}</title>
</svelte:head>

<div class="mx-auto max-w-[120rem] md:space-y-6 md:p-4">
	<header class="hidden flex-wrap items-center gap-3 border-b pb-4 md:flex">
		<a
			href={resolve('/')}
			class="grid size-9 place-items-center rounded-md border text-muted-foreground hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
			title="Return to Peek"
		>
			<ArrowLeftIcon class="size-4" />
			<span class="sr-only">Return to Peek</span>
		</a>
		<div class="min-w-0 flex-1">
			<p class="text-[10px] font-semibold text-muted-foreground uppercase">Camera</p>
			<h1 class="truncate text-xl font-semibold">
				{camera?.name ?? camera?.id ?? 'Camera information'}
			</h1>
			{#if camera}
				<p class="mt-0.5 font-mono text-xs text-muted-foreground">{camera.ip}</p>
			{/if}
		</div>
		{#if camera}
			<button
				type="button"
				class="grid size-9 place-items-center rounded-md border text-muted-foreground hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50"
				title="Refresh camera information"
				aria-label="Refresh camera information"
				disabled={refreshing}
				onclick={() => void refreshCamera()}
			>
				<RefreshCwIcon class="size-4 {refreshing ? 'animate-spin' : ''}" />
			</button>
		{/if}
	</header>

	{#if camera}
		<div class="-mt-4 hidden flex-wrap items-center gap-3 text-xs text-muted-foreground md:flex">
			<!-- eslint-disable svelte/no-navigation-without-resolve -->
			{#if cameraUiHref}
				<a
					href={cameraUiHref}
					target="_blank"
					rel="noopener noreferrer"
					class="inline-flex h-8 items-center gap-2 rounded-md border px-3 text-xs font-medium text-foreground hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				>
					<ExternalLinkIcon class="size-3.5" />
					Open camera UI
				</a>
			{/if}
			{#if catalogUrl}
				<a
					href={catalogUrl}
					target="_blank"
					rel="noopener noreferrer"
					aria-label={`Open ${[camera.manufacturer, camera.model].filter(Boolean).join(' ') || 'camera'} on CCTV Database`}
					class="inline-flex h-8 items-center gap-2 rounded-md border px-3 text-xs font-medium text-foreground hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				>
					<ExternalLinkIcon class="size-3.5" />
					CCTV Database
				</a>
			{/if}
			<!-- eslint-enable svelte/no-navigation-without-resolve -->
			<button
				type="button"
				data-camera-discussion-export-trigger
				class="inline-flex h-8 items-center gap-2 rounded-md border px-3 text-xs font-medium text-foreground hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				onclick={() => (exportDiscussionOpen = true)}
			>
				<FileTextIcon class="size-3.5" />
				Export for discussion
			</button>
			{#if isBatteryCamera && privacyStatus?.active !== true}
				<button
					type="button"
					data-camera-battery-toggle={camera.id}
					class="inline-flex h-8 items-center gap-1.5 rounded-md border px-3 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {batterySleeping
						? 'border-primary bg-primary text-on-primary hover:bg-primary/90'
						: 'text-foreground hover:bg-muted'}"
					onclick={toggleBatterySleep}
				>
					{#if batterySleeping}
						<PlayIcon class="size-3.5" />
						Wake camera
					{:else}
						<MoonIcon class="size-3.5" />
						Sleep camera
					{/if}
				</button>
			{/if}
			{#if canToggleHardwarePrivacySleep}
				<button
					type="button"
					data-camera-privacy-sleep-toggle={camera.id}
					disabled={savingPrivacy}
					class="inline-flex h-8 items-center gap-1.5 rounded-md border px-3 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50 {privacyActive
						? 'border-primary bg-primary text-on-primary hover:bg-primary/90'
						: 'text-foreground hover:bg-muted'}"
					onclick={() => void toggleHardwareSleep()}
				>
					{#if privacyActive}
						<PlayIcon class="size-3.5" />
						{savingPrivacy ? 'Waking…' : 'Wake camera'}
					{:else}
						<MoonIcon class="size-3.5" />
						{savingPrivacy ? 'Sleeping…' : 'Sleep camera'}
					{/if}
				</button>
			{/if}
			{#if cameraUiHref}
				<p>The camera UI link works only from a device on the same network as the camera.</p>
			{/if}
		</div>
	{/if}

	{#if configurationStatus}
		<div
			class="mx-4 flex flex-wrap items-center justify-between gap-3 border-y border-primary/30 bg-primary/5 px-3 py-2 text-sm md:mx-0 md:rounded-md md:border"
			role="status"
		>
			<p>{configurationStatus}</p>
			{#if configurationStatus.includes('Restart')}
				<a
					href={`${resolve('/settings')}#appearance`}
					class="text-xs font-semibold text-primary-soft hover:underline focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				>
					Open System settings
				</a>
			{/if}
		</div>
	{/if}

	{#if loading && !details}
		<div class="grid min-h-56 place-items-center border-y text-sm text-muted-foreground">
			Loading camera information
		</div>
	{:else if error && !details}
		<div
			class="border border-destructive/40 bg-destructive/10 px-4 py-3 text-sm text-destructive"
			role="alert"
		>
			{error}
		</div>
	{:else if details && camera}
		<div class="mx-3 md:mx-0">
			<PrivacyStatus status={privacyStatus} />
		</div>
		{#if mobileViewport}
			{#if mobileMode === 'settings'}
				<header
					class="flex h-[52px] items-center justify-between gap-2 border-b border-hairline px-4 md:hidden"
				>
					<div class="flex min-w-0 items-center gap-2">
						<button
							type="button"
							class="-ml-2 grid size-11 shrink-0 place-items-center rounded-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
							aria-label="Back to camera live view"
							onclick={closeConfiguration}
						>
							<ChevronLeftIcon class="size-[18px]" strokeWidth={2} />
						</button>
						<h1 class="truncate text-lg leading-5 font-semibold">
							{camera.name ?? camera.id} · Settings
						</h1>
					</div>
					{#if appearance}
						<button
							type="button"
							class="grid size-11 shrink-0 place-items-center rounded-sm text-text-muted hover:text-text focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
							aria-label={appearance.effectiveTheme === 'dark'
								? 'Switch to light theme'
								: 'Switch to dark theme'}
							title={appearance.effectiveTheme === 'dark'
								? 'Switch to light theme'
								: 'Switch to dark theme'}
							onclick={() => appearance.toggleEffectiveTheme()}
						>
							{#if appearance.effectiveTheme === 'dark'}
								<SunIcon class="size-4" strokeWidth={1.75} />
							{:else}
								<MoonIcon class="size-4" strokeWidth={1.75} />
							{/if}
						</button>
					{/if}
				</header>
				<div id="configuration" class="p-3">
					{#if cameraSettings}
						<CameraConfigurationEditor
							{preRecordingSupported}
							camera={cameraSettings}
							saving={savingConfiguration || savingRecordedAudio}
							error={configurationError}
							oncancel={closeConfiguration}
							onsave={saveConfiguration}
						/>
						{#if hasAudio}
							<div class="mt-4 space-y-4">
								{#key cameraSettings.id}
									<RecordedAudioSettings
										camera={cameraSettings}
										disabled={savingConfiguration || savingPrivacy || savingRecordedAudio}
										onsave={saveRecordedAudio}
									/>
									{#if serverCapabilities.supports('keeppeek.live-audio-timing.v1')}
										<RecordedAudioSettings
											kind="live"
											camera={cameraSettings}
											disabled={savingConfiguration || savingPrivacy || savingRecordedAudio}
											appliedPreview={livePeer.track(cameraSettings.id)?.liveAudioPreviewOffsetMs}
											previewRequested={livePreview?.cameraId === cameraSettings.id}
											onpreview={previewAvailable || livePreview?.cameraId === cameraSettings.id
												? previewLiveAudio
												: undefined}
											onsave={(settings, revision) =>
												saveRecordedAudio(settings, revision, 'live_audio')}
										/>
									{/if}
								{/key}
							</div>
						{/if}
						<div id="privacy" class="mt-4">
							{#if editingPrivacy}
								<PrivacyScheduleEditor
									schedule={privacySchedule}
									statusSource={privacyStatus?.configured_source}
									saving={savingPrivacy}
									error={privacyError}
									oncancel={closePrivacy}
									onsave={savePrivacy}
								/>
							{:else}
								<button
									type="button"
									class="w-full rounded-md border border-hairline bg-surface p-4 text-left text-sm font-semibold focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
									onclick={() => void openPrivacy()}
								>
									Edit privacy schedule
								</button>
							{/if}
						</div>
						<div class="mt-4 rounded-sm border border-hairline bg-raised p-3">
							<div class="flex flex-wrap items-center justify-between gap-3">
								<div class="min-w-0 flex-1">
									<h3 class="text-sm font-semibold text-foreground">
										Share camera info for Hardware discussion
									</h3>
									<p class="mt-0.5 text-xs text-text-muted">
										Export a sanitized compatibility report and config snippet with private IPs and
										secrets removed.
									</p>
								</div>
								<Button
									variant="outline"
									size="sm"
									class="max-md:min-h-11"
									onclick={() => (exportDiscussionOpen = true)}
								>
									<FileTextIcon class="size-3.5" />
									Export camera info
								</Button>
							</div>
						</div>
						{@render removeCameraCard()}
					{:else}
						<div class="rounded-md border border-destructive/40 bg-destructive/10 p-4 text-sm">
							<p class="text-destructive" role="alert">
								{configurationError ?? 'Camera configuration is unavailable.'}
							</p>
							<button
								type="button"
								class="mt-3 text-xs font-semibold text-primary-soft"
								onclick={closeConfiguration}
							>
								Back to camera
							</button>
						</div>
					{/if}
				</div>
			{:else}
				{const resolvedDetails = $derived(details)}
				{#if isBatteryCamera && privacyStatus?.active !== true && mobileMode === 'live'}
					<div
						data-mobile-camera-battery
						class="mx-3 mt-2 flex items-center justify-between gap-3 rounded-sm border border-hairline bg-surface px-3 py-2 text-xs md:hidden"
					>
						<div class="flex items-center gap-2 text-text-muted">
							<MoonIcon class="size-3.5 shrink-0" />
							<span>{batterySleeping ? 'Sleeping to save battery' : 'Battery camera awake'}</span>
						</div>
						<button
							type="button"
							data-camera-battery-toggle={camera.id}
							class="inline-flex min-h-9 shrink-0 items-center gap-1.5 rounded-sm px-3 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {batterySleeping
								? 'bg-primary text-on-primary'
								: 'border border-hairline-strong bg-raised text-foreground'}"
							onclick={toggleBatterySleep}
						>
							{#if batterySleeping}
								<PlayIcon class="size-3.5" />
								Wake
							{:else}
								<MoonIcon class="size-3.5" />
								Sleep
							{/if}
						</button>
					</div>
				{/if}
				{#if canToggleHardwarePrivacySleep && mobileMode === 'live'}
					<div
						data-mobile-camera-privacy-sleep
						class="mx-3 mt-2 flex items-center justify-between gap-3 rounded-sm border border-hairline bg-surface px-3 py-2 text-xs md:hidden"
					>
						<div class="flex items-center gap-2 text-text-muted">
							<MoonIcon class="size-3.5 shrink-0" />
							<span>{privacyActive ? 'Camera is asleep' : 'Hardware sleep available'}</span>
						</div>
						<button
							type="button"
							data-camera-privacy-sleep-toggle={camera.id}
							disabled={savingPrivacy}
							class="inline-flex min-h-9 shrink-0 items-center gap-1.5 rounded-sm px-3 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50 {privacyActive
								? 'bg-primary text-on-primary'
								: 'border border-hairline-strong bg-raised text-foreground'}"
							onclick={() => void toggleHardwareSleep()}
						>
							{#if privacyActive}
								<PlayIcon class="size-3.5" />
								{savingPrivacy ? 'Waking…' : 'Wake'}
							{:else}
								<MoonIcon class="size-3.5" />
								{savingPrivacy ? 'Sleeping…' : 'Sleep'}
							{/if}
						</button>
					</div>
				{/if}
				<MobileCameraPage
					{camera}
					health={liveHealth}
					stream={activePreviewStream}
					{previewAvailable}
					{batterySleeping}
					recordingMode={cameraSettings?.recording_mode ?? null}
					privacyActive={privacyStatus?.active === true}
					{catalogUrl}
					{recentEvents}
					commandTransportAvailable
					{listenMuted}
					{talkbackSupported}
					{talkbackActive}
					{talkbackError}
					ontoggletalkback={toggleTalkback}
					ontogglelisten={() => (listenMuted = !listenMuted)}
					mode={mobileMode}
					onmode={setMobileMode}
				>
					{#snippet details()}
						{@render cameraDetailsSections(resolvedDetails)}
					{/snippet}
				</MobileCameraPage>
			{/if}
		{:else}
			<div class="grid gap-4 lg:grid-cols-[10rem_minmax(0,1fr)]" data-desktop-camera-page>
				<aside class="hidden lg:block">
					<div class="sticky top-4 space-y-2">
						<p class="px-3 font-mono text-2xs tracking-caps text-text-faint">ON THIS PAGE</p>
						<nav class="space-y-1 border-l border-hairline py-1" aria-label="Camera sections">
							{#each [['overview', 'Overview'], ['configuration', 'Configuration'], ['privacy', 'Privacy'], ['connection', 'Connection'], ['events', 'Events'], ['streams', 'Streams'], ['audio', 'Audio'], ['advanced', 'Advanced']] as [id, label] (id)}
								<a
									href={`#${id}`}
									aria-current={activeSection === id ? 'location' : undefined}
									class="block border-l-2 px-3 py-2 text-xs transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {activeSection ===
									id
										? 'border-primary font-medium text-foreground'
										: 'border-transparent text-text-muted hover:border-hairline-strong hover:text-foreground'}"
									>{label}</a
								>
							{/each}
						</nav>
					</div>
				</aside>
				<div class="min-w-0 space-y-4">
					{#if batterySleeping && privacyStatus?.active !== true}
						<section
							id="overview"
							data-camera-battery-sleeping={camera.id}
							class="scroll-mt-16 overflow-hidden rounded-md border border-hairline bg-surface"
							aria-labelledby="overview-heading"
						>
							<header class="flex min-h-12 items-center gap-2 border-b border-hairline px-4">
								<MoonIcon class="size-4 shrink-0 text-text-muted" />
								<h2 id="overview-heading" class="shrink-0 text-sm font-semibold">Live preview</h2>
								<span class="min-w-0 truncate text-xs text-text-muted"
									>· {camera.name ?? camera.id}</span
								>
								<span class="ml-auto shrink-0 font-mono text-2xs tracking-caps text-text-faint"
									>SLEEPING</span
								>
							</header>
							<div class="grid aspect-video place-items-center bg-surface px-6 text-center">
								<div class="space-y-3">
									<MoonIcon class="mx-auto size-6 text-text-muted" />
									<div class="space-y-1">
										<p class="text-sm font-semibold text-foreground">Sleeping</p>
										<p class="text-xs text-text-muted">
											Sleeping to save battery. Wake to start a live preview.
										</p>
									</div>
									<button
										type="button"
										class="inline-flex h-8 items-center gap-1.5 rounded-sm bg-primary px-3 text-xs font-semibold text-on-primary hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
										onclick={toggleBatterySleep}
									>
										<PlayIcon class="size-3.5" />
										Wake
									</button>
								</div>
							</div>
						</section>
					{:else}
						<CameraOverview
							{camera}
							health={liveHealth}
							stream={activePreviewStream}
							{previewAvailable}
							{privacyActive}
							canWakePrivacy={canToggleHardwarePrivacySleep}
							wakingPrivacy={savingPrivacy}
							onwakeprivacy={() => void toggleHardwareSleep()}
							{listenMuted}
							commandTransportAvailable
						/>
					{/if}
					{#if editingConfiguration && cameraSettings}
						<div id="configuration">
							<CameraConfigurationEditor
								{preRecordingSupported}
								camera={cameraSettings}
								saving={savingConfiguration || savingRecordedAudio}
								error={configurationError}
								oncancel={closeConfiguration}
								onsave={saveConfiguration}
							/>
						</div>
					{:else}
						<section
							id="configuration"
							class="flex scroll-mt-16 flex-wrap items-center justify-between gap-4 rounded-md border border-hairline bg-surface p-4"
							aria-labelledby="camera-configuration-heading"
						>
							<div>
								<h2 id="camera-configuration-heading" class="text-sm font-semibold">
									Camera configuration
								</h2>
								<p class="mt-1 text-xs text-text-muted">
									Connection, credentials, streams, and recording policy for this camera.
								</p>
							</div>
							<button
								type="button"
								class="inline-flex min-h-11 items-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50 md:h-8 md:min-h-0"
								disabled={!cameraSettings}
								onclick={() => void openConfiguration()}
							>
								<SettingsIcon class="size-3.5" />
								Edit settings
							</button>
						</section>
					{/if}
					<section id="privacy" class="scroll-mt-16">
						{#if editingPrivacy}
							<PrivacyScheduleEditor
								schedule={privacySchedule}
								statusSource={privacyStatus?.configured_source}
								saving={savingPrivacy}
								error={privacyError}
								oncancel={closePrivacy}
								onsave={savePrivacy}
							/>
						{:else}
							<div
								class="flex flex-wrap items-center justify-between gap-4 rounded-md border border-hairline bg-surface p-4"
							>
								<div>
									<h2 class="text-sm font-semibold">Privacy schedule</h2>
									<p class="mt-1 text-xs text-text-muted">
										Server-enforced privacy across every media and control path.
									</p>
								</div>
								<button
									type="button"
									class="inline-flex min-h-11 items-center rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0"
									onclick={() => void openPrivacy()}
								>
									Edit schedule
								</button>
							</div>
						{/if}
					</section>
					{@render cameraDetailsSections(details)}
				</div>
			</div>
		{/if}

		{#snippet cameraDetailsSections(cameraDetails: CameraDetailsResponse)}
			<section
				id="connection"
				class="grid scroll-mt-16 gap-x-8 gap-y-5 rounded-md border border-hairline bg-surface p-4 lg:grid-cols-[minmax(0,1fr)_minmax(18rem,0.7fr)]"
				aria-labelledby="camera-identity-heading"
			>
				<div>
					<div class="mb-3 flex items-center gap-2">
						<span class="size-2 rounded-full {stateClass(liveHealth)}"></span>
						<h2 id="camera-identity-heading" class="text-sm font-semibold capitalize">
							{isBatterySleeping(liveHealth) ? 'Sleeping' : (liveHealth?.state ?? 'Unknown')}
						</h2>
						{#if liveHealth?.lifecycle}
							<span class="text-xs text-muted-foreground">{liveHealth.lifecycle}</span>
						{/if}
					</div>
					<dl class="grid grid-cols-[minmax(0,1fr)_minmax(0,1.4fr)] gap-x-5 gap-y-2 text-xs">
						<dt class="text-muted-foreground">Manufacturer</dt>
						<dd class="flex min-w-0 items-center justify-end gap-1">
							{#if editingManufacturer}
								<input
									class="h-7 min-w-0 flex-1 rounded-md border bg-background px-2 text-right text-xs focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none max-md:min-h-11"
									aria-label="Manufacturer"
									bind:value={manufacturerDraft}
									onkeydown={handleManufacturerKeydown}
								/>
								<button
									type="button"
									class="grid size-7 shrink-0 place-items-center rounded-md border hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50 max-md:min-h-11 max-md:min-w-11"
									title="Save manufacturer"
									aria-label="Save manufacturer"
									disabled={updatingManufacturer}
									onclick={() => void saveManufacturer(manufacturerDraft)}
								>
									<CheckIcon class="size-3.5" />
								</button>
								<button
									type="button"
									class="grid size-7 shrink-0 place-items-center rounded-md border hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50 max-md:min-h-11 max-md:min-w-11"
									title="Cancel manufacturer edit"
									aria-label="Cancel manufacturer edit"
									disabled={updatingManufacturer}
									onclick={cancelManufacturerEdit}
								>
									<XIcon class="size-3.5" />
								</button>
							{:else}
								<span class="min-w-0 truncate">{camera.manufacturer ?? 'Unknown'}</span>
								<button
									type="button"
									class="grid size-7 shrink-0 place-items-center rounded-md border hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none max-md:min-h-11 max-md:min-w-11"
									title="Edit manufacturer"
									aria-label="Edit manufacturer"
									onclick={editManufacturer}
								>
									<PencilIcon class="size-3.5" />
								</button>
								<button
									type="button"
									class="grid size-7 shrink-0 place-items-center rounded-md border hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50 max-md:min-h-11 max-md:min-w-11"
									title="Use camera-reported manufacturer"
									aria-label="Use camera-reported manufacturer"
									disabled={updatingManufacturer}
									onclick={() => void saveManufacturer(null)}
								>
									<RotateCcwIcon class="size-3.5" />
								</button>
							{/if}
						</dd>
						{#if manufacturerError}
							<dt></dt>
							<dd class="text-right text-destructive" role="alert">{manufacturerError}</dd>
						{/if}
						<dt class="text-muted-foreground">Model</dt>
						<dd class="text-right">{camera.model ?? 'Unknown'}</dd>
						<dt class="text-muted-foreground">Firmware</dt>
						<dd class="text-right font-mono">{camera.firmware_version ?? 'Unknown'}</dd>
						<dt class="text-muted-foreground">Serial</dt>
						<dd class="text-right font-mono">{camera.serial_number ?? 'Unknown'}</dd>
						<dt class="text-muted-foreground">Hardware</dt>
						<dd class="text-right font-mono">{camera.hardware_id ?? 'Unknown'}</dd>
						<dt class="text-muted-foreground">Hostname</dt>
						<dd class="text-right">{camera.hostname ?? 'Unknown'}</dd>
						<dt class="text-muted-foreground">MAC address</dt>
						<dd class="text-right font-mono">{camera.mac_address ?? 'Unknown'}</dd>
					</dl>
				</div>
				<div class="border-t pt-5 lg:border-t-0 lg:border-l lg:pt-0 lg:pl-8">
					<div class="mb-3 flex items-center justify-between gap-3">
						<h2 class="text-sm font-semibold">Connection</h2>
						<button
							type="button"
							class="h-8 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50 max-md:min-h-11"
							disabled={testingConnection}
							onclick={() => void testConnection()}
						>
							{testingConnection ? 'Testing…' : 'Test connection'}
						</button>
					</div>
					<dl class="grid grid-cols-[minmax(0,1fr)_minmax(0,1.4fr)] gap-x-5 gap-y-2 text-xs">
						<dt class="text-muted-foreground">Backend</dt>
						<dd class="text-right font-mono">{camera.backend ?? 'Unknown'}</dd>
						<dt class="text-muted-foreground">Configured transport</dt>
						<dd class="text-right font-mono uppercase">{camera.transport ?? 'Unknown'}</dd>
						<dt class="text-muted-foreground">Known service ports</dt>
						<dd class="text-right font-mono">{portSummary()}</dd>
						<dt class="text-muted-foreground">Last stream report</dt>
						<dd class="text-right font-mono">
							{liveHealth?.streams.length
								? formatAge(Math.max(...liveHealth.streams.map((stream) => stream.report_age_ms)))
								: 'Unavailable'}
						</dd>
					</dl>
					{#if liveHealth?.last_error}
						<p
							class="mt-4 border-l-2 border-amber-500 px-3 py-1.5 text-xs text-amber-800 dark:text-amber-300"
						>
							{liveHealth.last_error}
						</p>
					{/if}
					{#if connectionTestResult}
						<p class="mt-3 font-mono text-2xs text-text-muted" role="status">
							{connectionTestResult}
						</p>
					{/if}
				</div>
			</section>

			{#if catalogMatch}
				<CameraCatalogEvidence
					camera={catalogMatch}
					{catalogInfo}
					statusLabel="DATABASE MATCH"
					footerLabel="EMBEDDED CAMERA DATABASE"
				/>
			{/if}

			<section
				id="events"
				class="scroll-mt-16 rounded-md border border-hairline bg-surface p-4"
				aria-labelledby="motion-heading"
			>
				<div class="flex flex-wrap items-center justify-between gap-4">
					<div>
						<h2 id="motion-heading" class="text-sm font-semibold">Motion detection</h2>
						<p class="mt-0.5 text-xs text-muted-foreground">
							{motionSummary(cameraDetails.motion_detection)}
						</p>
					</div>
					{#if cameraDetails.motion_detection.controllable}
						<label class="flex items-center gap-2 text-sm font-medium">
							<input
								type="checkbox"
								role="switch"
								class="size-4 accent-emerald-600 disabled:cursor-not-allowed"
								checked={cameraDetails.motion_detection.enabled ?? false}
								disabled={updatingMotion || cameraDetails.motion_detection.enabled === null}
								onchange={handleMotionChange}
							/>
							<span>{updatingMotion ? 'Updating' : 'Enabled'}</span>
						</label>
					{/if}
				</div>
				{#if cameraDetails.motion_detection.error || motionError}
					<p
						class="mt-3 border-l-2 border-destructive px-3 py-1.5 text-xs text-destructive"
						role="alert"
					>
						{motionError ?? cameraDetails.motion_detection.error}
					</p>
				{/if}
				<div class="mt-4 grid gap-2 border-t border-hairline pt-4 lg:grid-cols-4 sm:grid-cols-2">
					{#each alignCameraDetections(cameraDetails.motion_detection, cameraDetails.camera.event_types) as item (item.detection_type)}
						{const label = $derived(detectionLabel(item.detection_type))}
						{const busy = $derived(Boolean(updatingDetections[item.detection_type]))}
						{const itemError = $derived(detectionErrors[item.detection_type] ?? item.error)}
						{const statusText = $derived(
							!item.supported
								? 'Not available'
								: !item.controllable
									? 'Events only'
									: busy
										? 'Updating'
										: item.enabled === true
											? 'Enabled'
											: item.enabled === false
												? 'Disabled'
												: 'Available'
						)}
						<div
							data-detection-type={item.detection_type}
							data-detection-supported={item.supported}
							class="flex items-center justify-between gap-3 rounded-sm border border-hairline px-3 py-2 {item.supported
								? 'bg-raised'
								: 'bg-muted/30 opacity-45'}"
						>
							<div class="min-w-0">
								<p
									class="truncate text-xs font-medium {item.supported
										? 'text-foreground'
										: 'text-text-faint'}"
								>
									{label}
								</p>
								<p class="truncate text-[11px] text-text-faint">
									{itemError ?? statusText}
								</p>
							</div>
							<label
								class="inline-flex shrink-0 items-center justify-center max-md:-mr-2 max-md:size-11"
							>
								<input
									type="checkbox"
									role="switch"
									aria-label={`${label} detection`}
									aria-disabled={!item.controllable}
									title={!item.supported
										? `${label} detection is not available on this camera`
										: !item.controllable
											? `${label} detection is managed on the camera`
											: undefined}
									class="size-4 shrink-0 accent-emerald-600 disabled:cursor-not-allowed disabled:opacity-50"
									checked={item.enabled ?? false}
									disabled={!item.controllable || busy}
									onchange={(event) => handleDetectionChange(item.detection_type, event)}
								/>
							</label>
						</div>
					{/each}
				</div>
			</section>

			<section
				id="streams"
				class="scroll-mt-16 rounded-md border border-hairline bg-surface p-4"
				aria-labelledby="profiles-heading"
			>
				<div class="mb-3 flex flex-wrap items-end justify-between gap-3">
					<div>
						<h2 id="profiles-heading" class="text-sm font-semibold"> Configured media profiles </h2>
						<p class="mt-0.5 text-xs text-muted-foreground">
							Reported by the camera during discovery
						</p>
					</div>
					<span class="font-mono text-xs text-muted-foreground"
						>{camera.profiles.length} profiles</span
					>
				</div>
				<div class="overflow-x-auto border-y">
					<table class="w-full min-w-[58rem] text-left text-xs">
						<thead class="bg-muted/40 text-[10px] text-muted-foreground uppercase">
							<tr>
								<th class="px-3 py-2 font-semibold">Profile</th>
								<th class="px-3 py-2 font-semibold">Video</th>
								<th class="px-3 py-2 font-semibold">Rate</th>
								<th class="px-3 py-2 font-semibold">Bitrate / GOP</th>
								<th class="px-3 py-2 font-semibold">Audio</th>
							</tr>
						</thead>
						<tbody class="divide-y">
							{#each camera.profiles as profile (`${profile.stream}-${profile.name}`)}
								<tr>
									<td class="px-3 py-2.5 font-medium capitalize">{profile.stream}</td>
									<td class="px-3 py-2.5"
										><span class="font-mono uppercase">{profile.encoding ?? 'Unknown'}</span> · {profile.resolution ??
											'—'}
										{#if profile.h264_profile}
											<p class="text-[10px] text-muted-foreground">
												Profile {profile.h264_profile}
											</p>
										{/if}
									</td>
									<td class="px-3 py-2.5 font-mono"
										>{profile.framerate
											? `${numberFormatter.format(profile.framerate)} fps`
											: '—'}</td
									>
									<td class="px-3 py-2.5 font-mono"
										>{formatBitrate(profile.bitrate_kbps)} · GOP {profile.gop ?? '—'}</td
									>
									<td class="px-3 py-2.5 font-mono">
										{#if profile.audio}
											{profile.audio.encoding}
											{#if profile.audio.sample_rate}
												· {profile.audio.sample_rate} Hz
											{/if}
											· {formatBitrate(profile.audio.bitrate_kbps)}
										{:else}
											—
										{/if}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			</section>

			<section
				class="rounded-md border border-hairline bg-surface p-4"
				aria-labelledby="live-streams-heading"
			>
				<div class="mb-3 flex flex-wrap items-end justify-between gap-3">
					<div>
						<h2 id="live-streams-heading" class="text-sm font-semibold">Live stream health</h2>
						<p class="mt-0.5 text-xs text-muted-foreground">
							Current backend ingress observations
						</p>
					</div>
					<span class="font-mono text-xs text-muted-foreground"
						>{liveHealth?.streams.length ?? 0} streams</span
					>
				</div>
				{#if liveHealth?.streams.length}
					<div class="overflow-x-auto border-y">
						<table class="w-full min-w-[82rem] text-left text-xs">
							<thead class="bg-muted/40 text-[10px] text-muted-foreground uppercase">
								<tr>
									<th class="px-3 py-2 font-semibold">Stream</th>
									<th class="px-3 py-2 font-semibold">Format</th>
									<th class="px-3 py-2 font-semibold">FPS</th>
									<th class="px-3 py-2 font-semibold">Bitrate</th>
									<th class="px-3 py-2 font-semibold">Max frame</th>
									<th class="px-3 py-2 font-semibold">Frames / bytes</th>
									<th class="px-3 py-2 font-semibold">Keyframes</th>
									<th class="px-3 py-2 font-semibold">Gap / jitter</th>
									<th class="px-3 py-2 font-semibold">Drops / errors</th>
									<th class="px-3 py-2 font-semibold">Reconnects</th>
									<th class="px-3 py-2 font-semibold">Age</th>
								</tr>
							</thead>
							<tbody class="divide-y">
								{#each liveHealth.streams as stream (`${stream.type}-${stream.updated_at_ms}`)}
									<tr>
										<td class="px-3 py-2.5 font-medium">{streamLabel(stream)}</td>
										<td class="px-3 py-2.5"
											><span class="font-mono uppercase">{stream.codec ?? '—'}</span>
											<p class="text-[10px] text-muted-foreground">
												{stream.resolution ?? '—'}
											</p></td
										>
										<td class="px-3 py-2.5 font-mono">
											{#if isAudioStream(stream)}
												{numberFormatter.format(stream.fps ?? 0)}
											{:else}
												{numberFormatter.format(stream.fps ?? 0)} / {numberFormatter.format(
													stream.expected_fps ?? 0
												)}
											{/if}
										</td>
										<td class="px-3 py-2.5 font-mono">{formatBitrate(stream.kbps)}</td>
										<td class="px-3 py-2.5 font-mono">{formatFrameSize(stream.max_frame_kb)}</td>
										<td class="px-3 py-2.5 font-mono"
											>{compactFormatter.format(stream.frames ?? 0)} · {formatBytes(
												stream.bytes
											)}</td
										>
										<td class="px-3 py-2.5 font-mono">
											{#if isAudioStream(stream)}
												<span class="text-muted-foreground">N/A</span>
											{:else}
												{compactFormatter.format(stream.keyframes ?? 0)}
												<p class="text-[10px] text-muted-foreground">
													{numberFormatter.format(stream.kf_fps ?? 0)}/s
												</p>
											{/if}
										</td>
										<td class="px-3 py-2.5 font-mono">
											{#if isAudioStream(stream)}
												<span class="text-muted-foreground">N/A</span>
											{:else}
												{numberFormatter.format(stream.gap_avg_ms ?? 0)} ms
												<p class="text-[10px] text-muted-foreground">
													max {numberFormatter.format(stream.gap_max_ms ?? 0)} ms · p99 {numberFormatter.format(
														stream.jitter_p99_ms ?? 0
													)} ms
												</p>
											{/if}
										</td>
										<td class="px-3 py-2.5 font-mono">
											{#if isAudioStream(stream)}
												<span class="text-muted-foreground">N/A</span>
											{:else}
												{compactFormatter.format(stream.drops ?? 0)} / {compactFormatter.format(
													stream.errors ?? 0
												)}
											{/if}
										</td>
										<td class="px-3 py-2.5 font-mono">
											{#if isAudioStream(stream)}
												<span class="text-muted-foreground">N/A</span>
											{:else}
												{compactFormatter.format(stream.reconnects ?? 0)}
											{/if}
										</td>
										<td class="px-3 py-2.5 font-mono">{formatAge(stream.report_age_ms)}</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{:else}
					<p class="border-y px-3 py-4 text-sm text-muted-foreground">
						No live stream health has been reported.
					</p>
				{/if}
			</section>

			<section
				id="audio"
				class="scroll-mt-16 rounded-md border border-hairline bg-surface p-4"
				aria-labelledby="audio-heading"
			>
				<div class="mb-3 flex items-end justify-between gap-3">
					<div>
						<h2 id="audio-heading" class="text-sm font-semibold">Audio</h2>
						<p class="mt-0.5 text-xs text-text-muted">
							Structural capability and discovered profile evidence
						</p>
					</div>
					<span
						class="font-mono text-2xs tracking-caps {hasAudio ? 'text-healthy' : 'text-text-faint'}"
						>{hasAudio ? 'SUPPORTED' : 'NOT REPORTED'}</span
					>
				</div>
				<div class="grid gap-2 sm:grid-cols-2">
					{#if configuredAudioProfiles.length > 0}
						{#each configuredAudioProfiles as profile (`audio-${profile.stream}-${profile.name}`)}
							<div class="rounded-sm border border-hairline bg-raised p-3 text-xs">
								<p class="font-medium capitalize">{profile.stream} stream</p>
								<p class="mt-1 font-mono text-2xs text-text-muted">
									{profile.audio?.encoding} · {profile.audio?.sample_rate ?? '—'} Hz · {formatBitrate(
										profile.audio?.bitrate_kbps
									)}
								</p>
							</div>
						{/each}
					{:else if liveAudioStreams.length > 0}
						{#each liveAudioStreams as stream (`audio-live-${stream.type}-${stream.updated_at_ms}`)}
							<div class="rounded-sm border border-hairline bg-raised p-3 text-xs">
								<p class="font-medium">{streamLabel(stream)}</p>
								<p class="mt-1 font-mono text-2xs text-text-muted">
									{stream.codec?.toUpperCase() ?? 'AUDIO'} · {formatBitrate(stream.kbps)}
								</p>
							</div>
						{/each}
					{:else}
						<p class="text-xs text-text-muted">No audio profile was reported.</p>
					{/if}
				</div>
				<div
					data-camera-talkback-card
					class="mt-3 rounded-sm border border-hairline bg-raised p-3 text-xs"
				>
					<div class="flex flex-wrap items-center justify-between gap-2">
						<p class="font-medium">Talkback</p>
						<span
							class="font-mono text-2xs tracking-caps {talkbackEvaluation.status === 'supported'
								? 'text-healthy'
								: talkbackEvaluation.status === 'pending'
									? 'text-activity'
									: 'text-text-faint'}"
						>
							{talkbackEvaluation.status === 'supported'
								? 'SUPPORTED'
								: talkbackEvaluation.status === 'pending'
									? 'CHECKING'
									: 'NOT SUPPORTED'}
						</span>
					</div>
					<p class="mt-1 font-medium text-foreground">{talkbackEvaluation.label}</p>
					<p class="mt-0.5 font-mono text-2xs text-text-muted">{talkbackEvaluation.reason}</p>
				</div>
				{#if hasAudio && cameraSettings}
					<div class="mt-4 space-y-4">
						{#key cameraSettings.id}
							<RecordedAudioSettings
								camera={cameraSettings}
								disabled={savingConfiguration || savingPrivacy || savingRecordedAudio}
								onsave={saveRecordedAudio}
							/>
							{#if serverCapabilities.supports('keeppeek.live-audio-timing.v1')}
								<RecordedAudioSettings
									kind="live"
									camera={cameraSettings}
									disabled={savingConfiguration || savingPrivacy || savingRecordedAudio}
									appliedPreview={livePeer.track(cameraSettings.id)?.liveAudioPreviewOffsetMs}
									previewRequested={livePreview?.cameraId === cameraSettings.id}
									onpreview={previewAvailable || livePreview?.cameraId === cameraSettings.id
										? previewLiveAudio
										: undefined}
									onsave={(settings, revision) =>
										saveRecordedAudio(settings, revision, 'live_audio')}
								/>
							{/if}
						{/key}
					</div>
				{/if}
				{#if doorbellCapabilities}
					<div class="mt-4">
						<DoorbellSettingsPanel
							{cameraId}
							capabilities={doorbellCapabilities}
							quickReplies={doorbellQuickReplies}
							chimes={doorbellChimes}
							canEdit={administrator}
							ongetdoorbell={(sourceId) => controlClient.getDoorbellSettings(sourceId)}
							onsetdoorbell={(sourceId, update) =>
								controlClient.setDoorbellSettings(sourceId, update)}
							ongetchime={(sourceId, chimeId) => controlClient.getChimeSettings(sourceId, chimeId)}
							onsetchime={(sourceId, update) => controlClient.setChimeSettings(sourceId, update)}
						/>
					</div>
				{/if}
			</section>

			<section
				id="advanced"
				class="scroll-mt-16 rounded-md border border-hairline bg-surface p-4"
				aria-labelledby="capabilities-heading"
			>
				<h2 id="capabilities-heading" class="mb-3 text-sm font-semibold">
					Reported capabilities
				</h2>
				{#if capabilityItems.length}
					<div class="flex flex-wrap gap-2">
						{#each capabilityItems as item (item.label)}
							<span
								title={item.title}
								class="border px-2 py-1 text-xs {item.supported
									? 'border-emerald-500/35 text-emerald-700 dark:text-emerald-300'
									: 'text-muted-foreground'}">{item.label}: {item.value}</span
							>
						{/each}
					</div>
				{:else}
					<p class="text-sm text-muted-foreground">
						Capabilities were not reported by this camera.
					</p>
				{/if}
				<div class="mt-4 rounded-sm border border-hairline bg-raised p-3">
					<div class="flex flex-wrap items-center justify-between gap-3">
						<div class="min-w-0 flex-1">
							<h3 class="text-sm font-semibold text-foreground">
								Share camera info for Hardware discussion
							</h3>
							<p class="mt-0.5 text-xs text-text-muted">
								Export a sanitized compatibility report and config snippet with private IPs and
								secrets removed.
							</p>
						</div>
						<Button
							variant="outline"
							size="sm"
							class="max-md:min-h-11"
							onclick={() => (exportDiscussionOpen = true)}
						>
							<FileTextIcon class="size-3.5" />
							Export camera info
						</Button>
					</div>
				</div>
				{@render removeCameraCard()}
			</section>
		{/snippet}
	{/if}
</div>

{#snippet removeCameraCard()}
	{#if administrator && cameraSettings}
		<div class="mt-4 rounded-sm border border-destructive/30 bg-destructive/5 p-3">
			<div class="flex flex-wrap items-center justify-between gap-3">
				<div class="min-w-0 flex-1">
					<h3 class="text-sm font-semibold text-foreground">Remove camera</h3>
					<p class="mt-0.5 text-xs text-text-muted">
						Stop live ingest and remove this camera from KeepPeek configuration. Existing recordings
						stay on disk.
					</p>
				</div>
				<Button
					variant="destructive"
					size="sm"
					class="max-md:min-h-11"
					data-remove-camera-trigger
					disabled={savingConfiguration || savingPrivacy || savingRecordedAudio || removingCamera}
					onclick={openRemoveCamera}
				>
					<Trash2Icon class="size-3.5" />
					Remove camera
				</Button>
			</div>
		</div>
	{/if}
{/snippet}

{#if exportDiscussionOpen && camera}
	<CameraDiscussionExportDialog
		{camera}
		health={liveHealth}
		settings={cameraSettings}
		onclose={() => (exportDiscussionOpen = false)}
	/>
{/if}

{#if administrator && confirmRemoveOpen && cameraSettings}
	<RemoveCameraDialog
		cameraName={camera?.name ?? cameraSettings.display_name ?? cameraSettings.ip}
		cameraIp={cameraSettings.ip}
		removing={removingCamera}
		error={removeCameraError}
		oncancel={cancelRemoveCamera}
		onconfirm={() => void confirmRemoveCamera()}
	/>
{/if}
