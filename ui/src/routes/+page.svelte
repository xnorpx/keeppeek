<script lang="ts">
	import { resolve } from '$app/paths';
	import { afterNavigate, goto, onNavigate } from '$app/navigation';
	import { navigating, page } from '$app/state';
	import { onMount, tick, untrack } from 'svelte';
	import type { CameraHealth, CameraListItem, LiveQuality } from '$lib/types';
	import { useControlClient } from '$lib/control-context';
	import { usePeekViewState } from '$lib/peek-view-context.svelte';
	import { useLivePeer } from '$lib/stream-peer-context';
	import { useShellHealthPublisher } from '$lib/shell-health-context';
	import type { LivePeerPlan } from '$lib/stream-peer.svelte';
	import type { GridTileVisibility } from '$lib/grid-visibility';
	import { emitTimelinePerformanceEvent } from '$lib/timeline-observability';
	import { videoFrameIsVisible } from '$lib/video-visibility';
	import {
		GridStreamScheduler,
		type GridStreamGrant,
		type GridTileAdmission,
		type GridTileDemand
	} from '$lib/grid-stream-scheduler';
	import CameraPtzControl from '$lib/components/CameraPtzControl.svelte';
	import LiveVideo from '$lib/components/LiveVideo.svelte';
	import {
		canToggleHardwareSleep,
		hardwareSleepPrivacyPatch,
		presentCameraControl
	} from '$lib/camera-control';
	import PeekCameraTile from '$lib/components/PeekCameraTile.svelte';
	import PeekDashboardSwitcher from '$lib/components/PeekDashboardSwitcher.svelte';
	import PeekWallSettings from '$lib/components/PeekWallSettings.svelte';
	import {
		defaultPeekWallPreferences,
		effectiveWallStreamLimit,
		maximumWallStreams,
		type PeekWallPreferences
	} from '$lib/peek-wall-preferences';
	import {
		isBatteryCamera as isBatteryCameraHealth,
		peekCameraStateColorClass,
		presentPeekCamera,
		presentPeekRecordingDiagnostics
	} from '$lib/peek-camera';
	import { isKeyboardTypingTarget } from '$lib/keyboard-shortcuts';
	import { attachFocusModalityTracking, shouldRestoreWallFocus } from '$lib/focus-modality';
	import { selectPeekLayout, type PeekLayout } from '$lib/peek-layout';
	import {
		browserSupportsLiveEncoding,
		focusedLiveCompatibilityNotice,
		selectRecordedStream
	} from '$lib/recorded-playback-policy';
	import {
		canUseFocusedNetworkAuto,
		matchesFocusedLiveFrame,
		type FocusedLiveFrame
	} from '$lib/focused-live-policy';
	import {
		dashboardBatteryPreference,
		defaultPlaybackPreferences,
		focusedLivePreference,
		loadPlaybackPreferences,
		savePlaybackPreferences,
		withDashboardBatteryPreference,
		withFocusedLivePreference,
		withMediaPreferences,
		type FocusedLivePreference
	} from '$lib/playback-preferences';
	import { Skeleton } from '$lib/components/ui/skeleton/index.js';
	import { Button } from '$lib/components/ui/button/index.js';
	import ArrowLeftIcon from '@lucide/svelte/icons/arrow-left';
	import CameraIcon from '@lucide/svelte/icons/camera';
	import GaugeIcon from '@lucide/svelte/icons/gauge';
	import Grid2X2Icon from '@lucide/svelte/icons/grid-2x2';
	import HistoryIcon from '@lucide/svelte/icons/history';
	import MaximizeIcon from '@lucide/svelte/icons/maximize';
	import MinimizeIcon from '@lucide/svelte/icons/minimize';
	import MoonIcon from '@lucide/svelte/icons/moon';
	import MoveIcon from '@lucide/svelte/icons/move';
	import PlayIcon from '@lucide/svelte/icons/play';
	import RadioIcon from '@lucide/svelte/icons/radio';
	import Volume2Icon from '@lucide/svelte/icons/volume-2';
	import VolumeXIcon from '@lucide/svelte/icons/volume-x';
	import XIcon from '@lucide/svelte/icons/x';

	type Props = {
		view?: 'dashboard' | 'viewer';
	};

	let { view = 'dashboard' }: Props = $props();

	const qualityOptions: ReadonlyArray<{ value: FocusedLivePreference; label: string }> = [
		{ value: 'auto', label: 'Auto' },
		{ value: 'high', label: 'High' },
		{ value: 'low', label: 'Low' },
		{ value: 'main', label: 'Main' },
		{ value: 'sub', label: 'Sub' }
	];
	const wallRevealTimeoutMs = 1_500;
	const wallFirstFrameSettleMs = 180;
	const healthRefreshIntervalMs = 5_000;
	const batterySnapshotIntervalMs = 600_000;
	const backgroundWarmDurationMs = 5 * 60 * 1_000;
	const backgroundPulseIntervalMs = 1_000;
	const backgroundPulseMaximumDurationMs = 750;
	const transitionFrameMaxDimension = 1_280;
	const cameraFrameMaxDimension = 640;
	const lastViewerCameraKey = 'keeppeek.viewer.last-camera';
	const controlClient = useControlClient();
	const peekViewState = usePeekViewState();
	const livePeer = useLivePeer();
	const publishShellHealth = useShellHealthPublisher();
	const gridScheduler = new GridStreamScheduler({
		subscriptionSlots: maximumWallStreams,
		decoderSlots: maximumWallStreams
	});
	const legacyRootCameraId =
		page.url.pathname === resolve('/') ? (page.url.searchParams.get('camera')?.trim() ?? '') : '';
	const initialRequestedCameraId = page.url.searchParams.get('camera')?.trim() ?? '';

	let serverHealth = $derived(peekViewState.serverHealth);
	let cameras = $derived(peekViewState.cameras);

	let previewStreams = $derived(
		new Map(
			cameras.map(
				(camera) =>
					[
						camera.id,
						selectRecordedStream(camera, {
							preference: 'low',
							isEncodingSupported: browserSupportsLiveEncoding
						}).selectedStream
					] as const
			)
		)
	);
	let error = $derived(peekViewState.error);
	let loading = $derived(!peekViewState.loaded);
	let layoutRegistry = $derived(peekViewState.layoutRegistry);
	let activeLayout = $derived<PeekLayout | null>(
		layoutRegistry?.layouts.find((layout) => layout.id === layoutRegistry?.activeLayoutId) ?? null
	);
	let layoutError = $derived(peekViewState.layoutError);
	let transition = $derived(peekViewState.transition);
	let layoutSaving = $state(false);
	let focusedCameraId: string | null = $state(null);
	let lastViewerCameraId = '';
	let viewerSelectionReady = $state(initialRequestedCameraId.length > 0);
	let broadcastTalkbackActive = $derived(livePeer.talkbackActive);
	let broadcastTalkbackError = $derived(livePeer.talkbackError);
	let broadcastTalkbackGroup = $state('');
	let requestedCameraId = $derived(page.url.searchParams.get('camera')?.trim() ?? '');
	let requestedPtzOpen = $derived(page.url.searchParams.get('ptz') === '1');
	let focusPtzOpen = $state(false);
	let focusQuality = $state<FocusedLivePreference>('auto');
	let playbackPreferences = $state.raw(defaultPlaybackPreferences());
	let focusedAudioMuted = $derived(playbackPreferences.media.muted);
	let focusedAudioAutoplayBlocked = $state(false);
	let focusSurfaceElement = $state<HTMLElement | null>(null);
	let focusFullscreen = $state(false);
	let overlayEscapePending = false;

	function cameraHasAudioCapability(camera: CameraListItem, health: CameraHealth | null): boolean {
		if (health?.streams.some((candidate) => candidate.type.includes('audio'))) return true;
		if (camera.capabilities !== undefined) return camera.capabilities.audio;
		return true;
	}

	function formatTalkbackGroupLabel(group: { id: string; label: string }): string {
		const raw = group.label.trim();
		if (!raw) return 'Camera group';
		const formatted = raw.replace(/[-_]+/g, ' ').replace(/\b\w/g, (ch) => ch.toUpperCase());
		return formatted.toLowerCase() === 'cameras' ? 'Cameras group' : formatted;
	}

	function toggleFocusAudioMute(): void {
		if (!focusedCameraHasAudio) return;
		if (focusedAudioAutoplayBlocked) {
			focusedAudioAutoplayBlocked = false;
			if (focusedAudioMuted) {
				playbackPreferences = withMediaPreferences(playbackPreferences, { muted: false });
				savePlaybackPreferences(window.localStorage, playbackPreferences);
			}
			void livePeer.resumeAudioPlayback();
			const focusedAudio = focusSurfaceElement?.querySelector<HTMLAudioElement>('audio');
			if (focusedAudio && focusedAudio.srcObject) {
				focusedAudio.muted = false;
				void focusedAudio.play().catch(() => {
					focusedAudioAutoplayBlocked = true;
				});
			}
			scheduleLivePlanReconcile();
			return;
		}
		const nextMuted = !focusedAudioMuted;
		playbackPreferences = withMediaPreferences(playbackPreferences, { muted: nextMuted });
		savePlaybackPreferences(window.localStorage, playbackPreferences);
		if (!nextMuted) {
			void livePeer.resumeAudioPlayback();
		}
		scheduleLivePlanReconcile();
	}

	async function toggleFocusFullscreen(): Promise<void> {
		const target = focusSurfaceElement;
		if (!target) return;
		try {
			if (document.fullscreenElement) {
				await document.exitFullscreen();
			} else if (typeof target.requestFullscreen === 'function') {
				await target.requestFullscreen();
			}
		} catch {
			// Browser permission denial leaves the inline focused stage active.
		}
	}

	function hasOpenFocusOverlay(): boolean {
		return (
			document.querySelector(
				'[data-web-rtc-diagnostics][data-state="open"], [data-bits-popover-content][data-state="open"], dialog[open], [role="dialog"], [data-live-video-camera-controls] details[open]'
			) !== null
		);
	}

	async function toggleBroadcastTalkback(): Promise<void> {
		try {
			if (broadcastTalkbackActive) {
				await livePeer.stopTalkback();
			} else if (broadcastTalkbackGroup) {
				await livePeer.startTalkback({ groupId: broadcastTalkbackGroup });
			} else {
				await livePeer.startTalkback({ all: true });
			}
		} catch {
			// The peer keeps the actionable error for the status message below.
		}
	}
	let wallDraft = $state.raw<{
		layoutId: string;
		revision: string;
		preferences: PeekWallPreferences;
	} | null>(null);
	let wallSaving = $state(false);
	let wallSaveError = $state<string | null>(null);
	let administrator = $state(false);
	let nonAdministratorUser = $state(false);
	let awaitingInitialHealth = $derived(
		!peekViewState.loaded || (serverHealth === null && !nonAdministratorUser)
	);
	let wallEditable = $derived(administrator && activeLayout?.display !== undefined);
	let wallPreferences = $derived(
		wallDraft && wallDraft.layoutId === activeLayout?.id
			? wallDraft.preferences
			: (activeLayout?.display ?? defaultPeekWallPreferences())
	);
	let wallDirty = $derived(
		JSON.stringify(wallPreferences) !==
			JSON.stringify(activeLayout?.display ?? defaultPeekWallPreferences())
	);
	let tileAdmissions = $state.raw<Record<string, GridTileAdmission>>({});
	let focusFallbackVariant = $state<'main' | 'sub' | null>(null);
	let focusFallbackAttempted = false;
	let focusPreviewPresented = $state(false);
	let focusRuntimeNotice = $state<string | null>(null);
	let livePlans = $state.raw<LivePeerPlan[]>([]);
	let livePlansReady = $state(false);
	let tileVisibility = $state.raw<Record<string, GridTileVisibility>>({});
	let componentActive = true;
	let screenActive = $state(true);
	let controlConnected = $state(false);
	let schedulerTimer: number | null = null;
	let livePlanReconcileScheduled = false;
	let wallCapacity = $derived(effectiveWallStreamLimit(wallPreferences.streamLimit));
	let activeStreamCount = $derived(
		Object.values(livePeer.tracks).filter((track) => track.subscribed).length
	);
	let visibleStreamCount = $derived(
		awaitingInitialHealth
			? 0
			: cameras.filter(
					(camera) =>
						camera.profiles.length > 0 &&
						previewStreams.get(camera.id) !== null &&
						!isBatterySleepingOnWall(camera.id) &&
						(tileVisibility[camera.id]?.visibleFraction ?? 0) > 0
				).length
	);
	let backgroundStreamRate = $state<'full' | '1fps'>('full');
	let backgroundPulseCameraIds = $state.raw<ReadonlySet<string>>(new Set());
	let backgroundWarmTimer: ReturnType<typeof setTimeout> | null = null;
	let backgroundPulseTimer: ReturnType<typeof setInterval> | null = null;
	let backgroundPulseEndTimer: ReturnType<typeof setTimeout> | null = null;
	let wallFrameCameraIds = $state.raw<ReadonlySet<string>>(new Set());
	let wallTargetCameraIds = $state.raw<readonly string[]>([]);
	let wallRevealState = $state<'staging' | 'cached' | 'frames' | 'timeout'>(
		peekViewState.wallRevealed ? 'frames' : 'staging'
	);
	let wallRevealTimer: ReturnType<typeof setTimeout> | null = null;
	let wallSettleTimer: ReturnType<typeof setTimeout> | null = null;
	let healthRefreshInFlight = false;
	let focusReturnPending = $state(false);
	let wallRevealed = $derived(wallRevealState !== 'staging');
	// Reuse the ready wall as soon as navigation starts, before route loading completes.
	let cameraViewActive = $derived(
		view === 'viewer' &&
			(navigating.to?.url.pathname !== resolve('/') || wallRevealState === 'staging')
	);
	let focusedCamera = $derived(
		focusedCameraId === null
			? null
			: (cameras.find((camera) => camera.id === focusedCameraId) ?? null)
	);
	let focusedTrack = $derived(focusedCameraId === null ? null : livePeer.track(focusedCameraId));
	let focusedVariantSelection = $derived.by(() => {
		if (!focusedCamera) return null;
		return selectRecordedStream(focusedCamera, {
			requestedStream: focusQuality === 'main' || focusQuality === 'sub' ? focusQuality : null,
			preference: focusQuality,
			isEncodingSupported: browserSupportsLiveEncoding
		});
	});
	let focusedNetworkAuto = $derived(
		canUseFocusedNetworkAuto(focusedCamera, {
			preference: focusQuality,
			previewPresented: focusPreviewPresented,
			fallbackStream: focusFallbackVariant,
			isEncodingSupported: browserSupportsLiveEncoding
		})
	);
	let focusedVariant = $derived(
		focusFallbackVariant ?? focusedVariantSelection?.selectedStream ?? 'main'
	);
	let focusedPresentedVariant = $derived(
		focusedNetworkAuto ? (focusedTrack?.activeStream ?? focusedVariant) : focusedVariant
	);
	let effectiveFocusQuality = $derived<LiveQuality>(
		focusQuality === 'main' || focusQuality === 'sub' ? 'auto' : focusQuality
	);
	let focusCompatibilityNotice = $derived.by(() => {
		const selection = focusedVariantSelection;
		if (!selection) return null;
		return focusedLiveCompatibilityNotice(selection, focusQuality, focusStreamLabel);
	});
	let focusNotice = $derived(focusRuntimeNotice ?? focusCompatibilityNotice);
	let cameraHealthById = $derived(
		new Map((serverHealth?.cameras ?? []).map((camera) => [camera.id, camera]))
	);
	let focusedCameraHasAudio = $derived(
		focusedCamera !== null &&
			cameraHasAudioCapability(focusedCamera, cameraHealthById.get(focusedCamera.id) ?? null)
	);
	let focusAudioVisuallyMuted = $derived(focusedAudioMuted || focusedAudioAutoplayBlocked);
	let togglingPrivacyCameraId = $state<string | null>(null);
	let focusedPrivacyActive = $derived(
		focusedCamera !== null && cameraHealthById.get(focusedCamera.id)?.privacy?.active === true
	);
	let focusedHardwareSleepAvailable = $derived(
		administrator &&
			focusedCamera !== null &&
			!isBatteryCamera(focusedCamera.id) &&
			canToggleHardwareSleep(focusedCamera, focusedPrivacyActive)
	);
	let focusedPtzControl = $derived(
		focusedCamera
			? presentCameraControl(focusedCamera, !focusedPrivacyActive)
			: { showPtz: false, commandAvailable: false, reason: null }
	);
	let focusedRecordingDiagnostics = $derived(
		presentPeekRecordingDiagnostics(
			focusedCamera === null ? null : (cameraHealthById.get(focusedCamera.id) ?? null)
		)
	);
	let focusedDiagnosticsStatusClass = $derived(
		peekCameraStateColorClass(
			focusedCamera === null
				? 'unknown'
				: (cameraHealthById.get(focusedCamera.id)?.state ?? 'unknown')
		)
	);

	onNavigate(async ({ from, to }) => {
		const dashboardPath = resolve('/');
		const viewerPath = resolve('/viewer');
		if (!to) {
			stopBackgroundCadence();
			const currentTransition = peekViewState.transition;
			if (currentTransition) peekViewState.finishTransition(currentTransition);
			return;
		}
		const destinationPath = to.url.pathname;
		if (destinationPath !== dashboardPath && destinationPath !== viewerPath) {
			stopBackgroundCadence();
			const currentTransition = peekViewState.transition;
			if (currentTransition) peekViewState.finishTransition(currentTransition);
			return;
		}
		const sourcePath = from?.url.pathname;
		if (sourcePath !== dashboardPath && sourcePath !== viewerPath) {
			const currentTransition = peekViewState.transition;
			if (currentTransition) peekViewState.finishTransition(currentTransition);
			return;
		}
		const destinationCameraId = to.url.searchParams.get('camera')?.trim() || null;
		const sourceCameraId = from?.url.searchParams.get('camera')?.trim() || null;
		if (
			sourcePath === destinationPath &&
			(destinationPath !== viewerPath || sourceCameraId === destinationCameraId)
		) {
			return;
		}
		if (destinationPath === viewerPath) {
			const currentTransition = peekViewState.transition;
			if (currentTransition) peekViewState.finishTransition(currentTransition);
			if (destinationCameraId) {
				const frame = captureCameraFrame(destinationCameraId);
				if (frame) peekViewState.updateCameraFrames({ [destinationCameraId]: frame });
			}
			return;
		}
		if (
			sourcePath === viewerPath &&
			destinationPath === dashboardPath &&
			wallRevealState !== 'staging'
		) {
			const currentTransition = peekViewState.transition;
			if (currentTransition) peekViewState.finishTransition(currentTransition);
			return;
		}
		const cameraFrames = captureCameraFrames();
		peekViewState.updateCameraFrames(cameraFrames);
		const transitionCameraId = destinationCameraId ?? focusedCameraId;
		const dataUrl =
			(transitionCameraId ? cameraFrames[transitionCameraId] : null) ??
			(transitionCameraId ? peekViewState.cameraFrame(transitionCameraId) : null) ??
			captureTransitionFrame(destinationCameraId);
		const currentTransition = peekViewState.transition;
		if (currentTransition) peekViewState.finishTransition(currentTransition);
		if (!dataUrl) return;
		peekViewState.beginTransition({
			dataUrl,
			destination: destinationPath === viewerPath ? 'viewer' : 'dashboard',
			cameraId: destinationCameraId
		});
		await preloadTransitionFrame(dataUrl);
	});
	afterNavigate(({ from, to }) => {
		if (from?.url.pathname !== resolve('/viewer') || to?.url.pathname !== resolve('/')) return;
		if (focusedCameraId === null) focusWallCamera(lastViewerCameraId);
	});
	$effect(() => {
		if (loading || !livePlansReady) return;
		const plans = livePlans;
		untrack(() => {
			void livePeer.configure(plans, 'reconcile').catch((error) => {
				console.error('Unable to configure shared live view', error);
			});
		});
	});

	$effect(() => {
		void focusedCameraId;
		void focusQuality;
		void focusFallbackVariant;
		void focusedNetworkAuto;
		void focusedVariant;
		void focusPreviewPresented;
		void focusedAudioMuted;
		void previewStreams;
		void serverHealth;
		void awaitingInitialHealth;
		void playbackPreferences.dashboardBattery;
		void wallPreferences.streamingMode;
		gridScheduler.setCapacity({ subscriptionSlots: wallCapacity, decoderSlots: wallCapacity });
		scheduleLivePlanReconcile();
	});

	$effect(() => {
		const track = focusedTrack;
		const selection = focusedVariantSelection;
		if (
			focusedCameraId === null ||
			track?.status !== 'unavailable' ||
			focusFallbackAttempted ||
			!selection
		) {
			return;
		}
		const failedStream = focusedNetworkAuto
			? (track.activeStream ?? focusedVariant)
			: focusedVariant;
		const fallback = [selection.selectedStream, ...selection.fallbackStreams].find(
			(candidate) => candidate !== null && candidate !== failedStream
		);
		focusFallbackAttempted = true;
		if (fallback) {
			focusFallbackVariant = fallback;
			focusRuntimeNotice = `${focusStreamLabel(failedStream)} live playback was unavailable. Showing ${focusStreamLabel(fallback)} instead.`;
			return;
		}
		focusRuntimeNotice = `${focusStreamLabel(failedStream)} live playback is unavailable and no compatible fallback was reported.`;
	});

	$effect(() => {
		const requestedExists = cameras.some((camera) => camera.id === requestedCameraId);
		if (!cameraViewActive) {
			if (
				page.url.pathname === resolve('/') &&
				legacyRootCameraId &&
				requestedCameraId === legacyRootCameraId &&
				requestedExists
			) {
				void goto(viewerHref(requestedCameraId), { replace: true });
			}
			return;
		}
		if (!viewerSelectionReady) return;
		const rememberedExists = cameras.some((camera) => camera.id === lastViewerCameraId);
		const cameraId = requestedExists
			? requestedCameraId
			: rememberedExists
				? lastViewerCameraId
				: cameras[0]?.id;
		if (!cameraId) return;
		if (focusedCameraId !== cameraId) activateFocus(cameraId, requestedPtzOpen);
		if (requestedCameraId !== cameraId) {
			void goto(viewerHref(cameraId, requestedPtzOpen), { replace: true, reset: false });
		}
	});

	$effect(() => {
		if (cameraViewActive || focusedCameraId === null || focusReturnPending) return;
		closeFocus();
	});

	type ActiveBatteryEventClip = {
		eventId: string;
		eventType: string;
		startTimeMs: number;
		endTimeMs: number | null;
	};
	let activeBatteryEventClips = $state.raw<Record<string, ActiveBatteryEventClip>>({});

	let sleepingBatteryCameraKey = $derived(
		!cameraViewActive
			? cameras
					.filter(
						(camera) =>
							isBatterySleepingOnWall(camera.id) &&
							cameraHealthById.get(camera.id)?.privacy?.active !== true &&
							presentPeekCamera(camera, cameraHealthById.get(camera.id) ?? null).state !== 'offline'
					)
					.map((camera) => camera.id)
					.join('\n')
			: ''
	);

	async function refreshBatteryCameraSnapshot(cameraId: string): Promise<void> {
		try {
			const snapshot = await controlClient.getCameraSnapshot(cameraId, cameraFrameMaxDimension);
			if (componentActive) {
				peekViewState.updateCameraFrames({ [cameraId]: snapshot.dataUrl });
			}
		} catch {
			// Keep the existing cached frame until the next scheduled refresh or event image.
		}
	}

	$effect(() => {
		const active = screenActive;
		const ready = controlConnected || peekViewState.loaded;
		const key = sleepingBatteryCameraKey;
		if (!active || !ready || key.length === 0) return;

		const cameraIds = key.split('\n');
		let cancelled = false;
		const inFlight = new Set<string>();
		const refreshSnapshots = async () => {
			await Promise.all(
				cameraIds.map(async (cameraId) => {
					if (cancelled || inFlight.has(cameraId)) return;
					inFlight.add(cameraId);
					try {
						await refreshBatteryCameraSnapshot(cameraId);
					} finally {
						inFlight.delete(cameraId);
					}
				})
			);
		};

		void refreshSnapshots();
		const timer = window.setInterval(() => {
			void refreshSnapshots();
		}, batterySnapshotIntervalMs);

		return () => {
			cancelled = true;
			window.clearInterval(timer);
		};
	});

	$effect(() => {
		const active = screenActive;
		const ready = controlConnected || peekViewState.loaded;
		const key = sleepingBatteryCameraKey;
		if (!active || !ready || key.length === 0) return;
		if (typeof controlClient.subscribeEvents !== 'function') return;

		const cameraIds = key.split('\n');
		return controlClient.subscribeEvents({
			sourceIds: cameraIds,
			onEvent: (event) => {
				if (
					!componentActive ||
					!isBatterySleepingOnWall(event.sourceId) ||
					cameraHealthById.get(event.sourceId)?.privacy?.active === true
				) {
					return;
				}
				const hasClipSpan = event.endTimeMs !== null && event.endTimeMs > event.startTimeMs;
				if (!hasClipSpan && event.hasImageAttachment) {
					void refreshBatteryCameraSnapshot(event.sourceId);
				}
				if (hasClipSpan && activeBatteryEventClips[event.sourceId]?.eventId !== event.eventId) {
					activeBatteryEventClips = {
						...activeBatteryEventClips,
						[event.sourceId]: {
							eventId: event.eventId,
							eventType: event.eventType,
							startTimeMs: event.startTimeMs,
							endTimeMs: event.endTimeMs
						}
					};
				}
			}
		});
	});

	onMount(() => {
		try {
			playbackPreferences = loadPlaybackPreferences(window.localStorage);
			lastViewerCameraId = window.localStorage.getItem(lastViewerCameraKey)?.trim() ?? '';
		} catch {
			lastViewerCameraId = '';
		}
		const closeAccessState = controlClient.onAccessState((access) => {
			administrator = access.session?.role === 'administrator';
			nonAdministratorUser = access.session?.role === 'user';
		});
		const closeCapabilities = controlClient.onCapabilities?.((capabilityIds) => {
			controlConnected = capabilityIds.length > 0;
		});
		viewerSelectionReady = true;
		const initialCapacity = wallCapacity;
		gridScheduler.setCapacity({
			subscriptionSlots: initialCapacity,
			decoderSlots: initialCapacity
		});
		emitTimelinePerformanceEvent('DecoderCapacity', {
			decoderSlots: initialCapacity,
			subscriptionSlots: initialCapacity
		});
		const onVisibility = () => {
			const nextActive = document.visibilityState === 'visible';
			const visibilityChanged = nextActive !== screenActive;
			screenActive = nextActive;
			if (!nextActive) {
				if (focusedCameraId !== null) stopBackgroundCadence();
			} else if (visibilityChanged && focusedCameraId !== null) {
				startBackgroundWarmWindow();
			}
			reconcileLivePlans();
		};
		const onCaptureKeydown = (event: KeyboardEvent) => {
			overlayEscapePending =
				event.key === 'Escape' && focusedCameraId !== null && hasOpenFocusOverlay();
		};
		const onFullscreenChange = () => {
			const active = document.fullscreenElement;
			focusFullscreen =
				active !== null &&
				focusSurfaceElement !== null &&
				(active === focusSurfaceElement || focusSurfaceElement.contains(active));
		};
		document.addEventListener('visibilitychange', onVisibility);
		document.addEventListener('keydown', onCaptureKeydown, { capture: true });
		document.addEventListener('fullscreenchange', onFullscreenChange);
		const stopFocusModalityTracking = attachFocusModalityTracking();
		onVisibility();
		void loadDashboard();
		const healthTimer = window.setInterval(() => {
			if (document.visibilityState === 'visible') void refreshHealth();
		}, healthRefreshIntervalMs);
		return () => {
			componentActive = false;
			closeAccessState();
			closeCapabilities?.();
			stopFocusModalityTracking();
			document.removeEventListener('visibilitychange', onVisibility);
			document.removeEventListener('keydown', onCaptureKeydown, { capture: true });
			document.removeEventListener('fullscreenchange', onFullscreenChange);
			window.clearInterval(healthTimer);
			if (schedulerTimer) clearTimeout(schedulerTimer);
			if (wallRevealTimer) clearTimeout(wallRevealTimer);
			if (wallSettleTimer) clearTimeout(wallSettleTimer);
			clearBackgroundCadenceTimers();
		};
	});

	function previewStream(camera: CameraListItem): 'main' | 'sub' {
		return previewStreams.get(camera.id) ?? 'sub';
	}

	function updateWallPreferences(preferences: PeekWallPreferences): void {
		if (!wallEditable || wallSaving || !activeLayout || !layoutRegistry) return;
		wallDraft = {
			layoutId: activeLayout.id,
			revision:
				wallDraft?.layoutId === activeLayout.id ? wallDraft.revision : layoutRegistry.revision,
			preferences
		};
	}

	async function saveWallPreferences(): Promise<void> {
		if (!wallEditable || wallSaving || !wallDirty || !layoutRegistry || !activeLayout) return;
		const draft = wallDraft;
		const layoutId = activeLayout.id;
		const generation = peekViewState.generation;
		const candidate = {
			...layoutRegistry,
			revision: draft?.revision ?? layoutRegistry.revision,
			layouts: layoutRegistry.layouts.map((layout) =>
				layout.id === layoutId ? { ...layout, display: { ...wallPreferences } } : layout
			)
		};
		wallSaving = true;
		wallSaveError = null;
		try {
			const saved = await controlClient.savePeekLayoutRegistry(candidate);
			if (!componentActive || !peekViewState.updateLayoutRegistry(generation, saved)) return;
			if (wallDraft === draft) wallDraft = null;
		} catch (cause) {
			if (componentActive && generation === peekViewState.generation) {
				wallSaveError =
					cause instanceof Error ? cause.message : 'Display settings could not be saved.';
			}
		} finally {
			if (componentActive) wallSaving = false;
		}
	}

	async function discardWallPreferences(): Promise<void> {
		if (wallSaving) return;
		if (!wallSaveError) {
			wallDraft = null;
			return;
		}
		const generation = peekViewState.generation;
		const layoutId = activeLayout?.id;
		wallSaving = true;
		try {
			const loaded = await controlClient.getPeekLayoutRegistry();
			if (layoutId && loaded.layouts.some((layout) => layout.id === layoutId))
				loaded.activeLayoutId = layoutId;
			if (!componentActive || !peekViewState.updateLayoutRegistry(generation, loaded)) return;
			wallDraft = null;
			wallSaveError = null;
		} catch (cause) {
			if (componentActive)
				wallSaveError = cause instanceof Error ? cause.message : 'Dashboard could not be reloaded.';
		} finally {
			if (componentActive) wallSaving = false;
		}
	}

	function tileAdmission(cameraId: string): GridTileAdmission {
		if (!screenActive) return 'hidden';
		if (previewStreams.get(cameraId) === null) return 'unsupported';
		if (livePeer.track(cameraId)?.status === 'unavailable' || livePeer.error) return 'unavailable';
		return tileAdmissions[cameraId] ?? 'queued';
	}

	async function refreshHealth(): Promise<void> {
		if (healthRefreshInFlight) return;
		healthRefreshInFlight = true;
		const generation = peekViewState.generation;
		let healthChanged = false;
		try {
			const health = await controlClient.getHealth();
			const hadHealth = serverHealth !== null;
			const changed =
				!hadHealth ||
				health.cameras.some((camera) => {
					const previous = cameraHealthById.get(camera.id);
					return (
						camera.privacy?.active !== previous?.privacy?.active ||
						(camera.state === 'offline') !== (previous?.state === 'offline') ||
						camera.dimensions?.battery_configured !== previous?.dimensions?.battery_configured ||
						camera.dimensions?.battery_sleeping !== previous?.dimensions?.battery_sleeping
					);
				}) ||
				cameraHealthById.size !== health.cameras.length;
			if (!peekViewState.updateHealth(generation, health)) return;
			publishShellHealth(health);
			healthChanged = changed;
		} catch {
			// Retain the last authoritative snapshot until a later refresh succeeds.
		} finally {
			healthRefreshInFlight = false;
			const retryAdmission =
				livePeer.sessionId !== null &&
				livePlans.some((plan) => plan.active && livePeer.needsAdmission(plan.cameraId));
			if (
				componentActive &&
				generation === peekViewState.generation &&
				(healthChanged || retryAdmission)
			)
				scheduleLivePlanReconcile();
		}
	}

	async function loadDashboard(): Promise<void> {
		const coldStart = !peekViewState.loaded;
		const refresh = peekViewState.refresh(controlClient);
		if (coldStart) {
			const cachedCameras = controlClient.peekCachedCameras?.() ?? [];
			const prewarmPlans: LivePeerPlan[] = cachedCameras.flatMap((camera) => {
				if (camera.profiles.length === 0) return [];
				const isSleepingBattery =
					camera.backend === 'reo-proto' &&
					camera.transport === 'udp' &&
					dashboardBatteryPreference(playbackPreferences, camera.id) === 'sleeping';
				if (isSleepingBattery) return [];
				const variantId = selectRecordedStream(camera, {
					preference: 'low',
					isEncodingSupported: browserSupportsLiveEncoding
				}).selectedStream;
				if (variantId === null) return [];
				return [{ cameraId: camera.id, quality: 'low', active: false, audio: false, variantId }];
			});
			if (prewarmPlans.length > 0) {
				void livePeer.configure(prewarmPlans, 'reconcile').catch(() => undefined);
			}
		} else {
			if (!peekViewState.wallRevealed || transition?.destination === 'dashboard') {
				armWallReveal();
			}
			await tick();
			if (!componentActive) return;
			revealCachedWall();
			reconcileLivePlans();
		}
		await refresh;
		if (!componentActive) return;
		publishShellHealth(peekViewState.serverHealth);
		if (coldStart) armWallReveal();
		await tick();
		if (!componentActive) return;
		reconcileLivePlans();
	}

	function scheduleLivePlanReconcile(): void {
		if (livePlanReconcileScheduled) return;
		livePlanReconcileScheduled = true;
		queueMicrotask(() => {
			livePlanReconcileScheduled = false;
			if (componentActive) reconcileLivePlans();
		});
	}

	function isLiveCameraAvailable(camera: CameraListItem): boolean {
		return (
			camera.profiles.length > 0 &&
			previewStreams.get(camera.id) !== null &&
			!isBatterySleepingOnWall(camera.id) &&
			cameraHealthById.get(camera.id)?.privacy?.active !== true &&
			presentPeekCamera(camera, cameraHealthById.get(camera.id) ?? null).state !== 'offline'
		);
	}

	function armWallReveal(): void {
		wallFrameCameraIds = new Set();
		wallRevealState = 'staging';
		const layoutCameraIds = activeLayout?.items.map((item) => item.cameraId);
		const targetCameras = layoutCameraIds
			? layoutCameraIds
					.map((cameraId) => cameras.find((camera) => camera.id === cameraId))
					.filter((camera): camera is CameraListItem => camera !== undefined)
			: cameras;
		wallTargetCameraIds = awaitingInitialHealth
			? []
			: targetCameras
					.filter(isLiveCameraAvailable)
					.slice(0, wallCapacity)
					.map((camera) => camera.id);
		if (wallRevealTimer) clearTimeout(wallRevealTimer);
		if (wallSettleTimer) clearTimeout(wallSettleTimer);
		wallSettleTimer = null;
		if (wallTargetCameraIds.length === 0) {
			revealWall('frames');
			return;
		}
		wallRevealTimer = setTimeout(() => revealWall('timeout'), wallRevealTimeoutMs);
	}

	function handleWallFrameActivity(cameraId: string, active: boolean): void {
		if (!active || !wallTargetCameraIds.includes(cameraId)) {
			return;
		}
		const ready = new Set(wallFrameCameraIds);
		ready.add(cameraId);
		wallFrameCameraIds = ready;
		if (!wallTargetCameraIds.every((target) => ready.has(target))) {
			if (wallRevealState === 'staging' && ready.size > 0 && wallSettleTimer === null) {
				wallSettleTimer = setTimeout(() => {
					wallSettleTimer = null;
					revealWall('timeout');
				}, wallFirstFrameSettleMs);
			}
			return;
		}
		if (wallSettleTimer) {
			clearTimeout(wallSettleTimer);
			wallSettleTimer = null;
		}
		if (wallRevealState === 'staging') {
			revealWall('frames');
			return;
		}
		if (wallRevealState !== 'frames') wallRevealState = 'frames';
		const currentTransition = peekViewState.transition;
		if (currentTransition?.destination === 'dashboard') {
			peekViewState.finishTransition(currentTransition);
		}
	}

	function revealCachedWall(): void {
		const currentTransition = peekViewState.transition;
		if (
			currentTransition?.destination === 'dashboard' &&
			wallTargetCameraIds.length > 0 &&
			wallTargetCameraIds.every((cameraId) => peekViewState.cameraFrame(cameraId) !== null)
		) {
			revealWall('cached');
		}
	}

	function revealWall(reason: 'cached' | 'frames' | 'timeout'): void {
		if (wallRevealState !== 'staging') return;
		wallRevealState = reason;
		peekViewState.markWallRevealed();
		if (wallRevealTimer) clearTimeout(wallRevealTimer);
		wallRevealTimer = null;
		if (wallSettleTimer) clearTimeout(wallSettleTimer);
		wallSettleTimer = null;
		const currentTransition = peekViewState.transition;
		if (reason !== 'timeout' && currentTransition?.destination === 'dashboard') {
			peekViewState.finishTransition(currentTransition);
		}
		if (focusReturnPending) finishFocusReturn();
	}

	function handleFocusFramePresented(frame: FocusedLiveFrame): void {
		const currentTransition = peekViewState.transition;
		if (focusPreviewPresented && currentTransition?.destination !== 'viewer') return;
		const camera = focusedCamera;
		const track = focusedTrack;
		if (!camera || !track) return;
		const expectedStream = focusedNetworkAuto
			? track.activeStream
			: focusPreviewPresented
				? focusedVariant
				: previewStream(camera);
		const expectedResolution = camera.profiles.find(
			(profile) => profile.stream === expectedStream
		)?.resolution;
		if (
			!matchesFocusedLiveFrame(track, frame, {
				automatic: focusedNetworkAuto,
				stream: expectedStream,
				resolution: expectedResolution
			})
		)
			return;
		const video = document.querySelector<HTMLVideoElement>('[data-peek-focus-stage] video');
		if (!video || !videoFrameIsVisible(video)) return;
		if (!focusPreviewPresented) {
			focusPreviewPresented = true;
			scheduleLivePlanReconcile();
		}
		if (currentTransition?.destination === 'viewer') {
			peekViewState.finishTransition(currentTransition);
		}
	}

	function captureTransitionFrame(destinationCameraId: string | null): string | null {
		const focusedVideo = document.querySelector<HTMLVideoElement>('[data-peek-focus-stage] video');
		const destinationVideo = destinationCameraId
			? document.querySelector<HTMLVideoElement>(
					`[data-peek-camera="${CSS.escape(destinationCameraId)}"] video`
				)
			: null;
		const video =
			focusedVideo ??
			destinationVideo ??
			document.querySelector<HTMLVideoElement>('[data-peek-camera] video');
		if (!video || video.videoWidth <= 0 || video.videoHeight <= 0 || video.readyState < 2) {
			return null;
		}
		return captureVideoFrame(video, transitionFrameMaxDimension, 0.82);
	}

	function captureCameraFrames(): Record<string, string> {
		const candidates = new Map<string, HTMLVideoElement>();
		for (const view of document.querySelectorAll<HTMLElement>('[data-camera-id]')) {
			const cameraId = view.dataset.cameraId;
			const video = view.querySelector<HTMLVideoElement>('video');
			if (!cameraId || !video || video.videoWidth <= 0 || video.videoHeight <= 0) continue;
			const previous = candidates.get(cameraId);
			if (
				previous &&
				previous.videoWidth * previous.videoHeight >= video.videoWidth * video.videoHeight
			) {
				continue;
			}
			candidates.set(cameraId, video);
		}
		return Object.fromEntries(
			[...candidates].flatMap(([cameraId, video]) => {
				const frame = captureVideoFrame(video, cameraFrameMaxDimension, 0.76);
				return frame ? [[cameraId, frame]] : [];
			})
		);
	}

	function captureCameraFrame(cameraId: string): string | null {
		const videos = [
			...document.querySelectorAll<HTMLVideoElement>(
				`[data-camera-id="${CSS.escape(cameraId)}"] video`
			)
		].filter((video) => video.videoWidth > 0 && video.videoHeight > 0);
		const video = videos.toSorted(
			(left, right) => right.videoWidth * right.videoHeight - left.videoWidth * left.videoHeight
		)[0];
		return video ? captureVideoFrame(video, cameraFrameMaxDimension, 0.76) : null;
	}

	async function preloadTransitionFrame(dataUrl: string): Promise<void> {
		const image = new Image();
		image.src = dataUrl;
		if (image.complete && image.naturalWidth > 0) return;
		await image.decode().catch(() => undefined);
	}

	function captureVideoFrame(
		video: HTMLVideoElement,
		maximumDimension: number,
		quality: number
	): string | null {
		if (video.videoWidth <= 0 || video.videoHeight <= 0 || video.readyState < 2) return null;
		const scale = Math.min(1, maximumDimension / Math.max(video.videoWidth, video.videoHeight));
		const canvas = document.createElement('canvas');
		canvas.width = Math.max(1, Math.round(video.videoWidth * scale));
		canvas.height = Math.max(1, Math.round(video.videoHeight * scale));
		const context = canvas.getContext('2d');
		if (!context) return null;
		try {
			context.drawImage(video, 0, 0, canvas.width, canvas.height);
			return canvas.toDataURL('image/jpeg', quality);
		} catch {
			return null;
		}
	}

	function handleTileVisibility(visibility: GridTileVisibility): void {
		tileVisibility = { ...tileVisibility, [visibility.cameraId]: visibility };
		reconcileLivePlans();
	}

	function startBackgroundWarmWindow(): void {
		clearBackgroundCadenceTimers();
		backgroundStreamRate = 'full';
		backgroundPulseCameraIds = new Set();
		backgroundWarmTimer = setTimeout(() => {
			backgroundWarmTimer = null;
			backgroundStreamRate = '1fps';
			pulseBackgroundStreams();
			backgroundPulseTimer = setInterval(pulseBackgroundStreams, backgroundPulseIntervalMs);
		}, backgroundWarmDurationMs);
		scheduleLivePlanReconcile();
	}

	function stopBackgroundCadence(): void {
		clearBackgroundCadenceTimers();
		backgroundStreamRate = 'full';
		backgroundPulseCameraIds = new Set();
	}

	function clearBackgroundCadenceTimers(): void {
		if (backgroundWarmTimer) clearTimeout(backgroundWarmTimer);
		if (backgroundPulseTimer) clearInterval(backgroundPulseTimer);
		if (backgroundPulseEndTimer) clearTimeout(backgroundPulseEndTimer);
		backgroundWarmTimer = null;
		backgroundPulseTimer = null;
		backgroundPulseEndTimer = null;
	}

	function pulseBackgroundStreams(): void {
		if (
			!screenActive ||
			focusedCameraId === null ||
			backgroundStreamRate !== '1fps' ||
			backgroundPulseCameraIds.size > 0 ||
			livePeer.connectionState === 'disconnected' ||
			livePeer.connectionState === 'failed' ||
			livePeer.connectionState === 'closed'
		) {
			return;
		}
		backgroundPulseCameraIds = new Set(
			awaitingInitialHealth
				? []
				: cameras
						.filter((camera) => camera.id !== focusedCameraId && isLiveCameraAvailable(camera))
						.map((camera) => camera.id)
		);
		if (backgroundPulseCameraIds.size === 0) return;
		backgroundPulseEndTimer = setTimeout(finishBackgroundPulse, backgroundPulseMaximumDurationMs);
		scheduleLivePlanReconcile();
	}

	function finishBackgroundPulse(): void {
		backgroundPulseEndTimer = null;
		if (backgroundPulseCameraIds.size === 0) return;
		backgroundPulseCameraIds = new Set();
		scheduleLivePlanReconcile();
	}

	function handleBackgroundFramePresented(cameraId: string): void {
		if (backgroundStreamRate !== '1fps' || !backgroundPulseCameraIds.has(cameraId)) return;
		const remaining = new Set(backgroundPulseCameraIds);
		remaining.delete(cameraId);
		backgroundPulseCameraIds = remaining;
		if (remaining.size === 0 && backgroundPulseEndTimer) {
			clearTimeout(backgroundPulseEndTimer);
			backgroundPulseEndTimer = null;
		}
		scheduleLivePlanReconcile();
	}

	function liveDemand(camera: CameraListItem): GridTileDemand {
		const visibility = tileVisibility[camera.id];
		const focused = !focusReturnPending && focusedCameraId === camera.id;
		const staging = wallRevealState === 'staging' && wallTargetCameraIds.includes(camera.id);
		const backgroundActive =
			focusedCameraId !== null &&
			(backgroundStreamRate === 'full' || backgroundPulseCameraIds.has(camera.id));
		return {
			cameraId: camera.id,
			visibleFraction: focused ? 1 : (visibility?.visibleFraction ?? (staging ? 1 : 0)),
			distanceFromViewportPx: focused
				? 0
				: (visibility?.distanceFromViewportPx ?? Number.POSITIVE_INFINITY),
			viewportExtentPx: visibility?.viewportExtentPx ?? Math.max(1, window.innerHeight),
			focused,
			fullscreen: false,
			selectedForAudio: false,
			screenActive: screenActive && (focusedCameraId === null || focused || backgroundActive),
			mode: 'live'
		};
	}

	function livePlan(
		camera: CameraListItem,
		grants: ReadonlyMap<string, GridStreamGrant>
	): LivePeerPlan {
		const focused = !focusReturnPending && focusedCameraId === camera.id;
		const focusVariant = focusPreviewPresented ? focusedVariant : previewStream(camera);
		const hasAudio = cameraHasAudioCapability(camera, cameraHealthById.get(camera.id) ?? null);
		return {
			cameraId: camera.id,
			quality:
				focused && focusPreviewPresented
					? effectiveFocusQuality
					: (grants.get(camera.id)?.quality ?? 'low'),
			active: screenActive && grants.has(camera.id),
			audio: focused && !focusedAudioMuted && hasAudio,
			variantId:
				focused && focusedNetworkAuto ? undefined : focused ? focusVariant : previewStream(camera)
		};
	}

	function pruneStagingWallTargets(
		grants: ReadonlyMap<string, GridStreamGrant>,
		queued: ReadonlySet<string>
	): void {
		if (
			wallRevealState !== 'staging' ||
			!screenActive ||
			awaitingInitialHealth ||
			Object.keys(tileVisibility).length === 0
		) {
			return;
		}
		// ponytail: Keep cameras queued across 40ms admission batches instead of pruning targets to batch 1.
		const admittedTargets = wallTargetCameraIds.filter((id) => grants.has(id) || queued.has(id));
		if (admittedTargets.length === wallTargetCameraIds.length) return;
		wallTargetCameraIds = admittedTargets;
		if (admittedTargets.every((id) => wallFrameCameraIds.has(id))) {
			revealWall('frames');
		}
	}

	function reconcileLivePlans(): void {
		if (schedulerTimer) {
			clearTimeout(schedulerTimer);
			schedulerTimer = null;
		}
		const availableCameras = awaitingInitialHealth ? [] : cameras.filter(isLiveCameraAvailable);
		const demands = availableCameras.map(liveDemand);
		const nowMs = performance.now();
		const previouslyActive = new Set(
			livePlans.filter((plan) => plan.active).map((plan) => plan.cameraId)
		);
		const schedule = gridScheduler.reconcile(demands, nowMs, wallPreferences.streamingMode);
		const grants = new Map(schedule.grants.map((grant) => [grant.cameraId, grant]));
		const limited = new Set(schedule.limitedCameraIds);
		const queued = new Set(schedule.queuedCameraIds);
		pruneStagingWallTargets(grants, queued);
		tileAdmissions = Object.fromEntries(
			availableCameras.map((camera) => [
				camera.id,
				!screenActive
					? 'hidden'
					: limited.has(camera.id)
						? 'capacity'
						: queued.has(camera.id)
							? 'queued'
							: grants.has(camera.id)
								? 'admitted'
								: 'offscreen'
			])
		);
		livePlans = availableCameras.map((camera) => livePlan(camera, grants));
		livePlansReady = true;
		for (const cameraId of grants.keys()) {
			if (!previouslyActive.has(cameraId)) {
				emitTimelinePerformanceEvent('GridTileAdmitted', { sourceId: cameraId });
			}
		}
		for (const cameraId of previouslyActive) {
			if (!grants.has(cameraId)) {
				emitTimelinePerformanceEvent('GridTileEvicted', { sourceId: cameraId });
			}
		}
		if (schedule.nextReconcileAtMs !== null) {
			schedulerTimer = window.setTimeout(
				reconcileLivePlans,
				Math.max(0, schedule.nextReconcileAtMs - nowMs)
			);
		}
	}

	function cameraLabel(camera: CameraListItem): string {
		return camera.name ?? camera.id;
	}

	function cameraHealth(cameraId: string): CameraHealth | null {
		return cameraHealthById.get(cameraId) ?? null;
	}

	function isBatteryCamera(cameraId: string): boolean {
		const health = cameraHealthById.get(cameraId) ?? null;
		if (health !== null) return isBatteryCameraHealth(health);
		const camera = cameras.find((item) => item.id === cameraId);
		return camera?.backend === 'reo-proto' && camera?.transport === 'udp';
	}

	function isBatterySleepingOnWall(cameraId: string): boolean {
		return (
			isBatteryCamera(cameraId) &&
			dashboardBatteryPreference(playbackPreferences, cameraId) === 'sleeping'
		);
	}

	function clearBatteryEventClip(cameraId: string, eventId?: string): void {
		const active = activeBatteryEventClips[cameraId];
		if (!active) return;
		if (eventId !== undefined && active.eventId !== eventId) return;
		const { [cameraId]: _, ...remaining } = activeBatteryEventClips;
		activeBatteryEventClips = remaining;
	}

	function handleBatteryEventClipEnded(
		cameraId: string,
		eventId: string,
		capturedFrameUrl?: string
	): void {
		if (capturedFrameUrl && componentActive) {
			peekViewState.updateCameraFrames({ [cameraId]: capturedFrameUrl });
		}
		clearBatteryEventClip(cameraId, eventId);
	}

	async function toggleFocusedHardwareSleep(
		targetCamera: CameraListItem,
		sleep: boolean
	): Promise<void> {
		if (!administrator || togglingPrivacyCameraId !== null) return;
		togglingPrivacyCameraId = targetCamera.id;
		focusRuntimeNotice = null;
		try {
			const snapshot = await controlClient.getConfigurationSnapshot();
			const plan = await controlClient.planConfigurationChange({
				expected_configuration_revision: snapshot.configuration_revision,
				targets: { mode: 'camera-ids', camera_ids: [targetCamera.id] },
				change: { mode: 'privacy', patch: { schedule: hardwareSleepPrivacyPatch(sleep) } }
			});
			if (!plan.valid) {
				throw new Error(
					plan.issues
						.map((issue) => issue.message)
						.filter(Boolean)
						.join(' ') || 'Privacy change is invalid.'
				);
			}
			await controlClient.applyConfigurationPlan(plan.plan_id, plan.configuration_revision);
			await refreshHealth();
		} catch (cause) {
			focusRuntimeNotice =
				cause instanceof Error ? cause.message : 'Camera sleep state was not updated.';
		} finally {
			togglingPrivacyCameraId = null;
		}
	}

	function toggleBatterySleep(cameraId: string): void {
		if (!isBatteryCamera(cameraId)) return;
		const nextPreference = isBatterySleepingOnWall(cameraId) ? 'live' : 'sleeping';
		if (nextPreference === 'sleeping') {
			const frame = captureCameraFrame(cameraId);
			if (frame) peekViewState.updateCameraFrames({ [cameraId]: frame });
		} else {
			clearBatteryEventClip(cameraId);
		}
		playbackPreferences = withDashboardBatteryPreference(
			playbackPreferences,
			cameraId,
			nextPreference
		);
		savePlaybackPreferences(window.localStorage, playbackPreferences);
		scheduleLivePlanReconcile();
	}

	function viewerHref(cameraId?: string, openPtz = false): string {
		if (!cameraId) return resolve('/viewer');
		const base = `${resolve('/viewer')}?camera=${encodeURIComponent(cameraId)}`;
		return openPtz ? `${base}&ptz=1` : base;
	}

	function rememberViewerCamera(cameraId: string): void {
		lastViewerCameraId = cameraId;
		window.localStorage.setItem(lastViewerCameraKey, cameraId);
	}

	function activateFocus(cameraId: string, openPtz = false): void {
		clearBatteryEventClip(cameraId);
		const enteringFocus = focusedCameraId === null;
		if (enteringFocus) livePeer.resumeRecovery();
		const capturedFrames = captureCameraFrames();
		if (Object.keys(capturedFrames).length > 0) peekViewState.updateCameraFrames(capturedFrames);
		rememberViewerCamera(cameraId);
		focusReturnPending = false;
		if (wallRevealTimer) clearTimeout(wallRevealTimer);
		wallRevealTimer = null;
		if (wallSettleTimer) clearTimeout(wallSettleTimer);
		wallSettleTimer = null;
		focusedCameraId = cameraId;
		focusPtzOpen = openPtz;
		focusedAudioAutoplayBlocked = false;
		focusQuality = focusedLivePreference(playbackPreferences, cameraId);
		focusFallbackVariant = null;
		focusFallbackAttempted = false;
		focusPreviewPresented = false;
		focusRuntimeNotice = null;
		if (enteringFocus && screenActive) startBackgroundWarmWindow();
		scheduleLivePlanReconcile();
	}

	function openFocus(cameraId: string, openPtz = false): void {
		if (!cameraViewActive) {
			rememberViewerCamera(cameraId);
			void goto(viewerHref(cameraId, openPtz), { reset: false });
			return;
		}
		activateFocus(cameraId, openPtz);
		if (requestedCameraId !== cameraId) {
			void goto(viewerHref(cameraId, openPtz), { reset: false });
		}
	}

	function setFocusQuality(quality: FocusedLivePreference) {
		if (focusQuality === quality) return;
		focusQuality = quality;
		focusFallbackVariant = null;
		focusFallbackAttempted = false;
		focusRuntimeNotice = null;
		if (focusedCameraId) {
			playbackPreferences = withFocusedLivePreference(
				playbackPreferences,
				focusedCameraId,
				quality
			);
			savePlaybackPreferences(window.localStorage, playbackPreferences);
		}
	}

	function closeFocus() {
		if (focusedCameraId === null || focusReturnPending) return;
		const returnToDashboard =
			page.url.pathname === resolve('/viewer') && navigating.to?.url.pathname !== resolve('/');
		if (returnToDashboard) {
			void goto(resolve('/'));
			return;
		}
		if (wallRevealState !== 'staging') {
			finishFocusReturn();
			return;
		}
		focusReturnPending = true;
		armWallReveal();
		scheduleLivePlanReconcile();
	}

	function finishFocusReturn() {
		const previousCameraId = focusedCameraId;
		stopBackgroundCadence();
		if (wallRevealTimer) clearTimeout(wallRevealTimer);
		wallRevealTimer = null;
		if (wallSettleTimer) clearTimeout(wallSettleTimer);
		wallSettleTimer = null;
		focusReturnPending = false;
		focusedCameraId = null;
		focusPtzOpen = false;
		focusedAudioAutoplayBlocked = false;
		focusFallbackVariant = null;
		focusPreviewPresented = false;
		focusRuntimeNotice = null;
		scheduleLivePlanReconcile();
		if (previousCameraId !== null) {
			void tick().then(() => focusWallCamera(previousCameraId));
		}
	}

	function focusWallCamera(cameraId: string): void {
		if (!componentActive || !shouldRestoreWallFocus()) return;
		document.querySelector<HTMLElement>(`[data-peek-focus="${CSS.escape(cameraId)}"]`)?.focus();
	}

	function cameraHref(cameraId: string): string {
		return `${resolve('/camera')}?camera=${encodeURIComponent(cameraId)}`;
	}

	function historyHref(cameraId: string): string {
		return `${resolve('/keep')}?camera=${encodeURIComponent(cameraId)}`;
	}

	function focusStreamLabel(stream: 'main' | 'sub'): string {
		return stream === 'main' ? 'Main' : 'Sub';
	}

	async function selectDashboard(dashboardId: string): Promise<void> {
		if (layoutRegistry === null) return;
		if (dashboardId === layoutRegistry.activeLayoutId) return;
		layoutSaving = true;
		const generation = peekViewState.generation;
		peekViewState.updateLayoutError(generation, null);
		try {
			const savedRegistry = await controlClient.savePeekLayoutRegistry(
				selectPeekLayout(layoutRegistry, dashboardId)
			);
			if (!peekViewState.updateLayoutRegistry(generation, savedRegistry)) return;
			wallDraft = null;
			wallSaveError = null;
			armWallReveal();
			await tick();
			reconcileLivePlans();
		} catch (cause) {
			peekViewState.updateLayoutError(
				generation,
				cause instanceof Error ? cause.message : 'Dashboard selection was not saved.'
			);
		} finally {
			layoutSaving = false;
		}
	}

	function moveGridFocus(event: KeyboardEvent): void {
		const target = event.target;
		if (!(target instanceof HTMLElement)) return;
		const current = target.closest<HTMLElement>('[data-peek-camera]');
		if (!current) return;
		const direction = event.key;
		if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(direction)) return;
		const currentBounds = current.getBoundingClientRect();
		const currentX = currentBounds.left + currentBounds.width / 2;
		const currentY = currentBounds.top + currentBounds.height / 2;
		const candidates = [...document.querySelectorAll<HTMLElement>('[data-peek-focus]')]
			.filter((button) => button !== target)
			.map((button) => {
				const tile = button.closest<HTMLElement>('[data-peek-camera]');
				const bounds = tile?.getBoundingClientRect();
				if (!bounds) return null;
				const deltaX = bounds.left + bounds.width / 2 - currentX;
				const deltaY = bounds.top + bounds.height / 2 - currentY;
				const inDirection =
					(direction === 'ArrowLeft' && deltaX < 0) ||
					(direction === 'ArrowRight' && deltaX > 0) ||
					(direction === 'ArrowUp' && deltaY < 0) ||
					(direction === 'ArrowDown' && deltaY > 0);
				if (!inDirection) return null;
				const primary =
					direction === 'ArrowLeft' || direction === 'ArrowRight'
						? Math.abs(deltaX)
						: Math.abs(deltaY);
				const secondary =
					direction === 'ArrowLeft' || direction === 'ArrowRight'
						? Math.abs(deltaY)
						: Math.abs(deltaX);
				return { button, score: primary + secondary * 2 };
			})
			.filter(
				(candidate): candidate is { button: HTMLElement; score: number } => candidate !== null
			)
			.toSorted((left, right) => left.score - right.score);
		const next = candidates[0]?.button;
		if (!next) return;
		event.preventDefault();
		next.focus();
	}

	function cycleFocusedCamera(direction: -1 | 1): void {
		if (focusedCameraId === null || cameras.length < 2) return;
		const currentIndex = cameras.findIndex((camera) => camera.id === focusedCameraId);
		if (currentIndex < 0) return;
		const nextIndex = (currentIndex + direction + cameras.length) % cameras.length;
		const nextCamera = cameras[nextIndex];
		if (nextCamera) openFocus(nextCamera.id);
	}

	function handleKeydown(event: KeyboardEvent) {
		if (isKeyboardTypingTarget(event.target) || event.metaKey || event.ctrlKey || event.altKey)
			return;
		if (focusedCameraId !== null && (event.key === 'ArrowLeft' || event.key === 'ArrowRight')) {
			event.preventDefault();
			event.stopImmediatePropagation();
			cycleFocusedCamera(event.key === 'ArrowLeft' ? -1 : 1);
			return;
		}
		if (focusedCameraId !== null && (event.key === 'ArrowUp' || event.key === 'ArrowDown')) {
			event.preventDefault();
			event.stopImmediatePropagation();
			closeFocus();
			return;
		}
		if (event.key === 'Escape' && focusedCameraId !== null) {
			const hadOpenOverlay = overlayEscapePending || hasOpenFocusOverlay();
			overlayEscapePending = false;
			if (hadOpenOverlay) {
				const openDetails = document.querySelector<HTMLDetailsElement>(
					'[data-live-video-camera-controls] details[open]'
				);
				if (openDetails) {
					event.preventDefault();
					openDetails.open = false;
				}
				return;
			}
			event.preventDefault();
			closeFocus();
			return;
		}
		if (event.key.toLowerCase() === 'f' && focusedCameraId !== null) {
			event.preventDefault();
			event.stopImmediatePropagation();
			closeFocus();
			return;
		}
		if (
			focusedCameraId === null &&
			!hasOpenFocusOverlay() &&
			!wallSaving &&
			event.key >= '1' &&
			event.key <= '9' &&
			layoutRegistry !== null &&
			!layoutSaving
		) {
			const layout = layoutRegistry.layouts[Number(event.key) - 1];
			if (layout) {
				event.preventDefault();
				void selectDashboard(layout.id);
				return;
			}
		}
		moveGridFocus(event);
		const target = event.target;
		if (!(target instanceof HTMLElement)) return;
		const cameraId = target.closest<HTMLElement>('[data-peek-camera]')?.dataset.peekCamera;
		if (!cameraId) return;
		if (event.key === 'Enter') {
			event.preventDefault();
			openFocus(cameraId);
			return;
		}
		if (event.key.toLowerCase() !== 'f') return;
		event.preventDefault();
		openFocus(cameraId);
	}
</script>

<svelte:head>
	<title>{cameraViewActive ? 'Peek' : 'Dashboard'} - KeepPeek</title>
</svelte:head>

<svelte:window onkeydown={handleKeydown} />

<div
	data-peek-view
	class="peek-view absolute inset-0 flex min-h-0 min-w-0 flex-col"
	style:--peek-wall-ratio={wallPreferences.tileShape === '4:3' ? 4 / 3 : 16 / 9}
	style:--peek-wall-gap={`${wallPreferences.gapPx}px`}
	style:--peek-wall-radius={`${wallPreferences.cornerRadiusPx}px`}
>
	{#if !cameraViewActive}
		<h1 class="sr-only">Dashboard</h1>
	{/if}
	{#if !cameraViewActive && !loading && (focusedCamera === null || focusReturnPending)}
		<div
			data-peek-wall-toolbar
			class="relative z-30 flex w-full shrink-0 flex-col gap-2 px-3 pt-2.5 pb-2 lg:absolute lg:inset-x-0 lg:top-0 lg:grid lg:h-16 lg:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] lg:items-center lg:gap-3 lg:px-4 lg:py-0"
		>
			<div
				class="grid min-w-0 grid-cols-[minmax(0,1fr)_auto_minmax(2.75rem,1fr)] items-center gap-2 lg:contents"
			>
				<div aria-hidden="true" class="lg:hidden"></div>
				<div class="min-w-0 justify-self-center lg:order-2 lg:col-start-2 lg:justify-self-center">
					<PeekDashboardSwitcher
						placement="toolbar"
						layouts={layoutRegistry?.layouts ?? []}
						{activeLayout}
						busy={layoutSaving || wallSaving}
						onselect={selectDashboard}
					/>
				</div>
				<div class="justify-self-end lg:order-3 lg:col-start-3 lg:justify-self-end">
					<PeekWallSettings
						placement="toolbar"
						preferences={wallPreferences}
						visibleStreams={visibleStreamCount}
						activeStreams={activeStreamCount}
						editable={wallEditable && !layoutSaving}
						dirty={wallDirty}
						saving={wallSaving}
						saveError={wallSaveError ??
							(activeLayout?.display === undefined
								? 'Display settings are unavailable on this server.'
								: null)}
						dashboardName={activeLayout?.name}
						onchange={updateWallPreferences}
						onsave={() => void saveWallPreferences()}
						ondiscard={() => void discardWallPreferences()}
					/>
				</div>
			</div>
			<div class="contents lg:order-1 lg:col-start-1 lg:block lg:min-w-0 lg:justify-self-start">
				{#if livePeer.canBroadcastTalkback || broadcastTalkbackActive}
					<div
						data-peek-talkback-controls
						class="flex min-w-0 flex-wrap items-center gap-2 lg:flex-nowrap"
					>
						{#if livePeer.talkbackGroups.length > 0}
							<label
								class="flex h-11 min-w-0 items-center gap-2 rounded-sm border border-hairline-strong bg-surface/95 px-2.5 text-xs text-foreground shadow-sm lg:h-8"
							>
								<span class="shrink-0 text-text-muted">Target</span>
								<select
									class="h-11 max-w-44 min-w-0 cursor-pointer rounded-sm bg-raised px-2 font-medium text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-60 lg:h-6"
									aria-label="Broadcast talkback target"
									bind:value={broadcastTalkbackGroup}
									disabled={broadcastTalkbackActive}
								>
									<option value="" class="bg-raised text-foreground">All cameras</option>
									{#each livePeer.talkbackGroups as group (group.id)}
										<option value={group.id} class="bg-raised text-foreground">
											{formatTalkbackGroupLabel(group)}
										</option>
									{/each}
								</select>
							</label>
						{/if}
						<Button
							variant={broadcastTalkbackActive ? 'destructive' : 'secondary'}
							class="h-11 shrink-0 rounded-sm border border-hairline-strong shadow-sm lg:h-8"
							disabled={livePeer.sessionId === null}
							aria-label={broadcastTalkbackActive
								? 'Stop broadcast talkback'
								: 'Broadcast talkback'}
							aria-pressed={broadcastTalkbackActive}
							onclick={() => void toggleBroadcastTalkback()}
						>
							<RadioIcon class="size-4" />
							{broadcastTalkbackActive ? 'Stop broadcast' : 'Broadcast talkback'}
						</Button>
					</div>
				{/if}
			</div>
			{#if broadcastTalkbackError}
				<div
					class="flex items-start gap-2 rounded-sm border border-destructive/40 bg-popover/95 px-2.5 py-1.5 text-xs text-destructive shadow-md lg:absolute lg:top-16 lg:left-4 lg:max-w-sm"
					role="alert"
				>
					<span class="min-w-0 flex-1">{broadcastTalkbackError}</span>
					<button
						type="button"
						class="grid size-5 shrink-0 place-items-center rounded-xs hover:bg-destructive/15 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
						aria-label="Dismiss talkback alert"
						onclick={() => livePeer.clearTalkbackError?.()}
					>
						<XIcon class="size-3.5" />
					</button>
				</div>
			{/if}
		</div>
		{#if layoutError}
			<p
				class="absolute top-14 left-1/2 z-30 max-w-sm -translate-x-1/2 rounded-sm border border-destructive/40 bg-popover/95 px-2.5 py-1.5 text-xs text-destructive shadow-lg"
				role="alert"
			>
				{layoutError}
			</p>
		{/if}
	{/if}
	<div
		data-peek-view-content
		class={['peek-view-content', { 'wall-toolbar-space': !cameraViewActive }]}
	>
		{#if loading}
			<div data-peek-layout-loading class="size-full" role="status" aria-label="Loading live view"
			></div>
		{:else if error}
			<div
				class="rounded-md border border-destructive/40 bg-destructive/10 px-4 py-3 text-sm text-destructive"
				role="alert"
			>
				{error}
			</div>
		{:else if cameras.length === 0}
			<div class="grid size-full min-h-64 place-items-center border-y px-6 py-8 text-center">
				<div class="max-w-sm">
					<CameraIcon class="mx-auto mb-4 size-8 text-muted-foreground" aria-hidden="true" />
					<svelte:element
						this={cameraViewActive ? 'h1' : 'h2'}
						class="text-lg font-semibold text-foreground"
					>
						{administrator ? 'No cameras yet' : 'No cameras available'}
					</svelte:element>
					<p class="mt-2 text-sm text-muted-foreground">
						{administrator
							? 'Add your first camera to start viewing and recording.'
							: 'Ask your administrator for access.'}
					</p>
					{#if administrator}
						<Button href={resolve('/cameras/new')} class="mt-5 min-h-11 rounded-sm">
							Add camera
						</Button>
					{/if}
				</div>
			</div>
		{:else}
			<div class="grid size-full min-h-0 md:flex-1">
				{#if focusedCamera}
					<section
						bind:this={focusSurfaceElement}
						data-background-stream-rate={backgroundStreamRate}
						data-focused-live-preference={focusQuality}
						data-focused-live-selected-variant={focusedPresentedVariant}
						data-focused-live-fallback-variant={focusFallbackVariant ?? undefined}
						data-peek-focus-return={focusReturnPending ? 'waiting' : undefined}
						class="focus-surface relative z-10 col-start-1 row-start-1 h-full min-h-0 overflow-hidden bg-background"
						aria-label={`${cameraLabel(focusedCamera)} focus`}
						aria-busy={focusReturnPending}
					>
						<div
							data-peek-focus-stage
							data-peek-focus-history
							class="focus-stage group absolute inset-0 overflow-hidden bg-ground text-foreground"
						>
							{#key focusedCamera.id}
								{#if focusedPrivacyActive}
									<div class="flex size-full flex-col overflow-hidden bg-surface">
										<div class="z-20 flex shrink-0 flex-wrap items-center gap-2 p-2">
											<button
												type="button"
												class="inline-flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline-strong bg-surface/95 px-2.5 text-[11px] font-medium text-foreground shadow-sm hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0"
												onclick={closeFocus}
											>
												<ArrowLeftIcon class="size-3.5" />
												Dashboard
											</button>
											<!-- eslint-disable svelte/no-navigation-without-resolve -->
											<a
												href={cameraHref(focusedCamera.id)}
												class="inline-flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline-strong bg-surface/95 px-2.5 text-[11px] font-medium text-foreground shadow-sm hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0"
											>
												<CameraIcon class="size-3.5" />
												Camera
											</a>
											<!-- eslint-enable svelte/no-navigation-without-resolve -->
										</div>
										<div class="grid min-h-0 flex-1 place-items-center px-6 pb-24 text-center">
											<div class="space-y-3">
												<div class="space-y-2">
													<RadioIcon class="mx-auto size-6 text-primary-soft" />
													<p class="text-lg font-semibold">Privacy active</p>
													<p class="text-sm text-text-muted">
														Server media delivery is blocked for this camera.
													</p>
												</div>
												{#if focusedHardwareSleepAvailable}
													<button
														type="button"
														data-peek-focus-privacy-sleep-toggle={focusedCamera.id}
														disabled={togglingPrivacyCameraId === focusedCamera.id}
														class="inline-flex min-h-9 items-center gap-1.5 rounded-sm bg-primary px-3.5 text-xs font-semibold text-on-primary hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50"
														onclick={() => void toggleFocusedHardwareSleep(focusedCamera, false)}
													>
														<PlayIcon class="size-3.5" />
														{togglingPrivacyCameraId === focusedCamera.id
															? 'Waking…'
															: 'Wake camera'}
													</button>
												{/if}
											</div>
										</div>
									</div>
								{:else if isBatterySleepingOnWall(focusedCamera.id)}
									{const sleepingFrame = $derived(peekViewState.cameraFrame(focusedCamera.id))}
									{const sleepingCameraId = $derived(focusedCamera.id)}
									<div
										data-peek-focus-sleeping={sleepingCameraId}
										class="relative flex size-full flex-col overflow-hidden bg-surface"
									>
										<div class="z-20 flex shrink-0 flex-wrap items-center gap-2 p-2">
											<button
												type="button"
												class="inline-flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline-strong bg-surface/95 px-2.5 text-[11px] font-medium text-foreground shadow-sm hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0"
												onclick={closeFocus}
											>
												<ArrowLeftIcon class="size-3.5" />
												Dashboard
											</button>
											<div class="focus-controls pointer-events-auto">
												<div
													class="focus-mode-options rounded-sm border border-hairline-strong bg-surface/95 p-px text-foreground shadow-sm"
												>
													<span
														class="flex h-7 items-center justify-center gap-1 rounded-xs bg-primary px-2 text-[11px] font-medium text-on-primary"
														aria-current="page"
													>
														<MoonIcon class="size-3.5" />
														Sleeping
													</span>
													<!-- eslint-disable svelte/no-navigation-without-resolve -->
													<a
														href={historyHref(sleepingCameraId)}
														data-sveltekit-preload-code="hover"
														class="flex h-7 items-center justify-center gap-1 rounded-xs px-2 text-[11px] font-medium text-text-muted hover:bg-raised hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
													>
														<HistoryIcon class="size-3.5" />
														History
													</a>
													<!-- eslint-enable svelte/no-navigation-without-resolve -->
												</div>
												<button
													type="button"
													data-peek-focus-battery-toggle={sleepingCameraId}
													class="flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm bg-primary px-3 text-[11px] font-semibold text-on-primary shadow-sm hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0"
													aria-label={`Wake ${cameraLabel(focusedCamera)} live stream`}
													onclick={() => toggleBatterySleep(sleepingCameraId)}
												>
													<PlayIcon class="size-3.5" />
													<span>Wake</span>
												</button>
												<!-- eslint-disable svelte/no-navigation-without-resolve -->
												<a
													href={cameraHref(sleepingCameraId)}
													class="inline-flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline-strong bg-surface/95 px-2.5 text-[11px] font-medium text-foreground shadow-sm hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0"
												>
													<CameraIcon class="size-3.5" />
													Camera
												</a>
												<!-- eslint-enable svelte/no-navigation-without-resolve -->
											</div>
										</div>
										<div
											class="relative grid min-h-0 flex-1 place-items-center px-6 pb-24 text-center"
										>
											{#if sleepingFrame}
												<img
													src={sleepingFrame}
													alt=""
													class="pointer-events-none absolute inset-0 size-full bg-video object-contain"
												/>
												<div class="pointer-events-none absolute inset-0 bg-black/45"></div>
											{/if}
											<div
												class="relative z-10 space-y-2 rounded-md border border-hairline-strong bg-surface/90 px-5 py-4 shadow-md backdrop-blur-sm"
											>
												<MoonIcon class="mx-auto size-6 text-text-muted" />
												<p class="text-base font-semibold text-foreground">
													{cameraLabel(focusedCamera)} is sleeping
												</p>
												<p class="text-xs text-text-muted">
													Sleeping to save battery. Wake to view the live stream.
												</p>
												<button
													type="button"
													class="mt-1 inline-flex min-h-9 items-center gap-1.5 rounded-sm bg-primary px-3.5 text-xs font-semibold text-on-primary hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
													onclick={() => toggleBatterySleep(sleepingCameraId)}
												>
													<PlayIcon class="size-3.5" />
													Wake live stream
												</button>
											</div>
										</div>
									</div>
								{:else}
									<LiveVideo
										cameraId={focusedCamera.id}
										cameraName={cameraLabel(focusedCamera)}
										audioEnabled={!focusedAudioMuted && focusedCameraHasAudio}
										onaudioautoplayblocked={(blocked) => {
											focusedAudioAutoplayBlocked = blocked;
										}}
										digitalZoom
										{focusedControls}
										stream={focusPreviewPresented
											? focusedPresentedVariant
											: previewStream(focusedCamera)}
										quality={effectiveFocusQuality}
										fallbackFrameUrl={peekViewState.cameraFrame(focusedCamera.id)}
										diagnosticsLabel={cameraLabel(focusedCamera)}
										diagnosticsStatusClass={focusedDiagnosticsStatusClass}
										diagnosticsRecording={focusedRecordingDiagnostics}
										cameraHref={cameraHref(focusedCamera.id)}
										onframepresented={handleFocusFramePresented}
										onvisibilitychange={handleTileVisibility}
										class="size-full min-h-0 overflow-hidden"
									/>
								{/if}
							{/key}
							{#if focusedCamera && focusPtzOpen && focusedPtzControl.showPtz && !focusedPrivacyActive && !isBatterySleepingOnWall(focusedCamera.id)}
								<div
									data-peek-focus-ptz-panel={focusedCamera.id}
									class="pointer-events-auto absolute right-3 bottom-14 z-30 md:bottom-12"
								>
									<CameraPtzControl
										cameraId={focusedCamera.id}
										commandAvailable={focusedPtzControl.commandAvailable}
										reason={focusedPtzControl.reason}
										variant="overlay"
										onclose={() => {
											focusPtzOpen = false;
										}}
									/>
								</div>
							{/if}
						</div>

						{#snippet focusedControls()}
							<div class="focus-controls pointer-events-auto">
								<div
									class="focus-mode-options rounded-sm border border-hairline-strong bg-surface/95 p-px text-foreground shadow-sm"
								>
									<span
										class="flex h-7 items-center justify-center gap-1 rounded-xs bg-primary px-2 text-[11px] font-medium text-on-primary"
										aria-current="page"
									>
										<RadioIcon class="size-3.5" />
										Live
									</span>
									<!-- eslint-disable svelte/no-navigation-without-resolve -->
									<a
										href={historyHref(focusedCamera.id)}
										data-sveltekit-preload-code="hover"
										class="flex h-7 items-center justify-center gap-1 rounded-xs px-2 text-[11px] font-medium text-text-muted hover:bg-raised hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
									>
										<HistoryIcon class="size-3.5" />
										History
									</a>
									<!-- eslint-enable svelte/no-navigation-without-resolve -->
								</div>
								<div
									class="focus-quality-options rounded-sm border border-hairline-strong bg-surface/95 p-px text-foreground shadow-sm"
									role="group"
									aria-label="Live quality ceiling"
								>
									{#each qualityOptions as option (option.value)}
										<button
											type="button"
											class="min-h-11 min-w-11 rounded px-2 text-[11px] font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-7 md:min-h-0 md:min-w-0 md:px-2 {focusQuality ===
											option.value
												? 'bg-primary text-on-primary'
												: 'text-text-muted hover:bg-raised hover:text-foreground'}"
											aria-pressed={focusQuality === option.value}
											onclick={() => setFocusQuality(option.value)}
										>
											{option.label}
										</button>
									{/each}
								</div>
								<div
									class="focus-utility-options flex items-center gap-0.5 rounded-sm border border-hairline-strong bg-surface/95 p-px text-foreground shadow-sm"
									role="group"
									aria-label="Viewer playback controls"
								>
									<button
										type="button"
										disabled={!focusedCameraHasAudio}
										class="grid w-[var(--focused-media-control-size)] place-items-center rounded-xs text-text-muted hover:bg-raised hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-40"
										aria-label={!focusedCameraHasAudio
											? 'Camera audio unavailable'
											: focusAudioVisuallyMuted
												? 'Unmute camera audio'
												: 'Mute camera audio'}
										aria-pressed={focusedCameraHasAudio && focusAudioVisuallyMuted}
										title={!focusedCameraHasAudio
											? 'Camera reports no audio'
											: focusedAudioAutoplayBlocked
												? 'Click to unmute audio'
												: focusedAudioMuted
													? 'Unmute audio'
													: 'Mute audio'}
										onclick={toggleFocusAudioMute}
									>
										{#if !focusedCameraHasAudio || focusAudioVisuallyMuted}
											<VolumeXIcon class="size-3.5" />
										{:else}
											<Volume2Icon class="size-3.5" />
										{/if}
									</button>
									<button
										type="button"
										class="grid w-[var(--focused-media-control-size)] place-items-center rounded-xs text-text-muted hover:bg-raised hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
										aria-label={focusFullscreen ? 'Exit fullscreen' : 'Enter fullscreen'}
										aria-pressed={focusFullscreen}
										title={focusFullscreen ? 'Exit fullscreen' : 'Fullscreen'}
										onclick={() => void toggleFocusFullscreen()}
									>
										{#if focusFullscreen}
											<MinimizeIcon class="size-3.5" />
										{:else}
											<MaximizeIcon class="size-3.5" />
										{/if}
									</button>
								</div>
								{#if isBatteryCamera(focusedCamera.id)}
									<button
										type="button"
										data-peek-focus-battery-toggle={focusedCamera.id}
										class="flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline-strong bg-surface/95 px-2.5 text-[11px] font-medium text-foreground shadow-sm hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0"
										aria-label={`Put ${cameraLabel(focusedCamera)} to sleep to save battery`}
										title="Sleep to save battery"
										onclick={() => toggleBatterySleep(focusedCamera.id)}
									>
										<MoonIcon class="size-3.5" />
										<span>Sleep</span>
									</button>
								{/if}
								{#if focusedHardwareSleepAvailable && !focusedPrivacyActive}
									<button
										type="button"
										data-peek-focus-privacy-sleep-toggle={focusedCamera.id}
										disabled={togglingPrivacyCameraId === focusedCamera.id}
										class="flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline-strong bg-surface/95 px-2.5 text-[11px] font-medium text-foreground shadow-sm hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50 md:h-8 md:min-h-0"
										aria-label={`Put ${cameraLabel(focusedCamera)} to sleep`}
										title="Put camera to sleep"
										onclick={() => void toggleFocusedHardwareSleep(focusedCamera, true)}
									>
										<MoonIcon class="size-3.5" />
										<span
											>{togglingPrivacyCameraId === focusedCamera.id ? 'Sleeping…' : 'Sleep'}</span
										>
									</button>
								{/if}
								{#if backgroundStreamRate === '1fps'}
									<button
										type="button"
										class="flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline-strong bg-surface/95 px-2.5 text-[11px] font-medium text-foreground shadow-sm hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0"
										aria-label="Increase background FPS"
										title="Increase background FPS for five minutes"
										onclick={startBackgroundWarmWindow}
									>
										<GaugeIcon class="size-3.5" />
										Increase FPS
									</button>
								{/if}
								{#if focusedCamera && focusedPtzControl.showPtz && !focusedPrivacyActive && !isBatterySleepingOnWall(focusedCamera.id)}
									<button
										type="button"
										data-peek-focus-ptz-toggle={focusedCamera.id}
										aria-pressed={focusPtzOpen}
										aria-label={focusPtzOpen ? 'Hide PTZ controls' : 'Show PTZ controls'}
										title={focusPtzOpen ? 'Hide PTZ controls' : 'PTZ controls'}
										class="flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border px-2.5 text-[11px] font-medium shadow-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0 {focusPtzOpen
											? 'border-primary bg-primary text-on-primary'
											: 'border-hairline-strong bg-surface/95 text-foreground hover:bg-raised'}"
										onclick={() => {
											focusPtzOpen = !focusPtzOpen;
										}}
									>
										<MoveIcon class="size-3.5" />
										PTZ
									</button>
								{/if}
								{#if focusNotice}
									<span
										class="focus-layout-status rounded-sm border border-activity/40 bg-surface/95 px-2 py-1 text-xs text-activity shadow-sm"
										role="status"
									>
										{focusNotice}
									</span>
								{/if}
							</div>
						{/snippet}

						<div data-peek-focus-options class="pointer-events-none absolute inset-0 z-30">
							<aside
								class="focus-camera-options pointer-events-auto rounded-md border border-hairline-strong bg-surface/90 p-1.5 text-foreground shadow-lg backdrop-blur-md"
								aria-label="Camera filmstrip"
							>
								{#each cameras as camera (camera.id)}
									<article
										data-focus-camera-option={camera.id}
										class="focus-camera-option {camera.id === focusedCamera.id
											? 'ring-2 ring-primary'
											: 'ring-1 ring-hairline-strong'}"
									>
										{#if cameraHealthById.get(camera.id)?.privacy?.active === true}
											<div class="grid size-full place-items-center bg-surface text-center">
												<span class="text-2xs font-medium text-primary-soft">PRIVACY ACTIVE</span>
											</div>
										{:else if isBatterySleepingOnWall(camera.id)}
											{const sleepingFrame = $derived(peekViewState.cameraFrame(camera.id))}
											{#if sleepingFrame}
												<img src={sleepingFrame} alt="" class="size-full bg-video object-contain" />
											{:else}
												<div class="grid size-full place-items-center bg-surface px-1 text-center">
													<span class="text-2xs font-medium text-text-muted">Sleeping</span>
												</div>
											{/if}
										{:else}
											<LiveVideo
												cameraId={camera.id}
												cameraName={cameraLabel(camera)}
												stream={previewStream(camera)}
												audioEnabled={false}
												showDiagnostics={false}
												showQueuedOverlay={false}
												standbyLabel={cameraLabel(camera)}
												showTalkbackError={false}
												fallbackFrameUrl={peekViewState.cameraFrame(camera.id)}
												onframepresented={(frame) => {
													if (frame.status === 'live' && frame.stream === previewStream(camera)) {
														handleBackgroundFramePresented(camera.id);
													}
												}}
												onvisibilitychange={handleTileVisibility}
												class="size-full overflow-hidden"
											/>
										{/if}
										<button
											type="button"
											class="absolute inset-0 z-30 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
											aria-label={`Focus ${cameraLabel(camera)}`}
											aria-pressed={camera.id === focusedCamera.id}
											onclick={() => openFocus(camera.id)}
										></button>
									</article>
								{/each}
							</aside>
						</div>
					</section>
				{/if}
				<div
					data-peek-wall
					data-streaming-mode={wallPreferences.streamingMode}
					data-stream-capacity={wallCapacity}
					data-active-streams={activeStreamCount}
					data-peek-wall-state={wallRevealed ? 'ready' : 'staging'}
					data-peek-wall-reveal={wallRevealState === 'staging' ? undefined : wallRevealState}
					data-peek-wall-ready-count={wallFrameCameraIds.size}
					data-peek-wall-target-count={wallTargetCameraIds.length}
					class="peek-wall-frame relative col-start-1 row-start-1 {activeLayout
						? 'md:h-full md:min-h-0'
						: ''} {focusedCamera === null ? '' : 'pointer-events-none opacity-0'}"
					aria-busy={!wallRevealed}
					aria-hidden={focusedCamera !== null}
				>
					<div
						data-peek-wall-content
						data-peek-layout-id={activeLayout?.id}
						inert={!wallRevealed || focusedCamera !== null}
						class="layout-wall grid grid-cols-2 gap-2.5 transition-[opacity,transform] duration-150 ease-out motion-reduce:transform-none motion-reduce:transition-none md:grid-cols-3 {activeLayout
							? 'saved-layout'
							: '2xl:grid-cols-4'} {wallRevealed
							? 'translate-y-0 opacity-100'
							: 'pointer-events-none translate-y-1.5 opacity-0'}"
					>
						{#if activeLayout}
							{#each activeLayout.items as item, cameraIndex (item.cameraId)}
								{const camera = $derived(
									cameras.find((candidate) => candidate.id === item.cameraId)
								)}
								<div
									class="layout-tile wall-tile-slot min-w-0 {cameraIndex === 0
										? 'col-span-2 md:col-span-1'
										: ''}"
									style={`--layout-column:${item.column} / span ${item.columnSpan};--layout-row:${item.row} / span ${item.rowSpan}`}
								>
									{#if camera}
										<PeekCameraTile
											{camera}
											tileShape={wallPreferences.tileShape}
											mediaFit={wallPreferences.mediaFit}
											cornerRadiusPx={wallPreferences.cornerRadiusPx}
											admission={tileAdmission(camera.id)}
											health={cameraHealth(camera.id)}
											stream={previewStream(camera)}
											fallbackFrameUrl={peekViewState.cameraFrame(camera.id)}
											batteryCamera={isBatteryCamera(camera.id)}
											batterySleeping={isBatterySleepingOnWall(camera.id)}
											onbatterysleeptoggle={toggleBatterySleep}
											activeEventClip={activeBatteryEventClips[camera.id] ?? null}
											oneventclipended={handleBatteryEventClipEnded}
											mobileFeatured={cameraIndex === 0}
											onframepresented={handleBackgroundFramePresented}
											onframeactivitychange={handleWallFrameActivity}
											onvisibilitychange={focusedCamera === null ? handleTileVisibility : undefined}
											onfocus={openFocus}
											onfocusptz={(cameraId) => openFocus(cameraId, true)}
										/>
									{:else}
										<article
											data-peek-missing-camera={item.cameraId}
											class="grid size-full min-h-28 place-items-center rounded-lg border border-dashed border-hairline-strong bg-surface p-4 text-center"
										>
											<div class="space-y-1">
												<CameraIcon class="mx-auto size-5 text-text-faint" />
												<p class="text-xs font-medium">Camera unavailable</p>
												<p class="font-mono text-2xs text-text-muted">{item.cameraId}</p>
											</div>
										</article>
									{/if}
								</div>
							{/each}
						{:else}
							{#each cameras as camera, cameraIndex (camera.id)}
								<div
									class="wall-tile-slot min-w-0 {cameraIndex === 0
										? 'col-span-2 md:col-span-1'
										: ''}"
								>
									<PeekCameraTile
										{camera}
										tileShape={wallPreferences.tileShape}
										mediaFit={wallPreferences.mediaFit}
										cornerRadiusPx={wallPreferences.cornerRadiusPx}
										admission={tileAdmission(camera.id)}
										health={cameraHealth(camera.id)}
										stream={previewStream(camera)}
										fallbackFrameUrl={peekViewState.cameraFrame(camera.id)}
										batteryCamera={isBatteryCamera(camera.id)}
										batterySleeping={isBatterySleepingOnWall(camera.id)}
										onbatterysleeptoggle={toggleBatterySleep}
										activeEventClip={activeBatteryEventClips[camera.id] ?? null}
										oneventclipended={handleBatteryEventClipEnded}
										mobileFeatured={cameraIndex === 0}
										onframepresented={handleBackgroundFramePresented}
										onframeactivitychange={handleWallFrameActivity}
										onvisibilitychange={focusedCamera === null ? handleTileVisibility : undefined}
										onfocus={openFocus}
										onfocusptz={(cameraId) => openFocus(cameraId, true)}
									/>
								</div>
							{/each}
						{/if}
					</div>
					<div
						data-peek-wall-placeholder
						class="layout-wall pointer-events-none absolute inset-0 grid grid-cols-2 gap-2.5 transition-[opacity,transform] duration-150 ease-out motion-reduce:transform-none motion-reduce:transition-none md:grid-cols-3 {activeLayout
							? 'saved-layout'
							: '2xl:grid-cols-4'} {wallRevealed
							? '-translate-y-3 opacity-0'
							: 'translate-y-0 opacity-100'}"
						aria-hidden="true"
					>
						{#if activeLayout}
							{#each activeLayout.items as item, cameraIndex (item.cameraId)}
								<div
									class="layout-tile wall-tile-slot min-w-0 {cameraIndex === 0
										? 'col-span-2 md:col-span-1'
										: ''}"
									style={`--layout-column:${item.column} / span ${item.columnSpan};--layout-row:${item.row} / span ${item.rowSpan}`}
								>
									<Skeleton class="size-full min-h-28 rounded-lg" />
								</div>
							{/each}
						{:else}
							{#each cameras as camera, cameraIndex (camera.id)}
								<div class="wall-tile-slot {cameraIndex === 0 ? 'col-span-2 md:col-span-1' : ''}">
									<Skeleton class="size-full rounded-lg" />
								</div>
							{/each}
						{/if}
					</div>
				</div>
			</div>
		{/if}
	</div>
	{#if transition}
		<div
			data-peek-transition={transition.destination}
			class="pointer-events-auto absolute inset-0 z-40 grid place-items-center overflow-hidden bg-ground text-foreground"
			aria-busy="true"
		>
			<img
				data-peek-transition-frame
				src={transition.dataUrl}
				alt=""
				class="size-full object-contain"
			/>
			<div
				class="absolute top-3 left-1/2 flex -translate-x-1/2 items-center gap-2 rounded-sm border border-activity/40 bg-surface/95 px-2.5 py-1.5 text-xs font-medium text-activity shadow-md backdrop-blur-md"
				role="status"
				aria-live="polite"
			>
				<span class="size-1.5 rounded-full bg-activity"></span>
				Restoring dashboard
			</div>
		</div>
	{/if}
</div>

<style>
	.layout-wall {
		gap: var(--peek-wall-gap);
	}

	.wall-tile-slot :global([data-slot='skeleton']) {
		border-radius: var(--peek-wall-radius);
	}

	.peek-view :global([data-peek-dashboard-switcher]) {
		max-width: 100%;
	}

	.peek-wall-frame {
		height: 100%;
		min-height: 0;
		overflow: auto;
	}

	.wall-tile-slot {
		width: 100%;
		min-height: 10rem;
		aspect-ratio: var(--peek-wall-ratio, 16 / 9);
	}

	.peek-view-content {
		position: relative;
		display: flex;
		min-height: 0;
		min-width: 0;
		flex: 1;
		flex-direction: column;
		overflow: hidden;
	}

	.wall-toolbar-space {
		padding-top: 0;
	}

	.focus-mode-options,
	.focus-quality-options,
	.focus-utility-options {
		display: flex;
		align-items: center;
	}

	.focus-controls {
		display: flex;
		min-width: 0;
		max-width: 100%;
		flex: 1 1 auto;
		flex-wrap: wrap;
		align-items: center;
		justify-content: flex-start;
		gap: 0.25rem;
	}

	@media (min-width: 48rem) {
		.focus-controls {
			justify-content: center;
			gap: 0.375rem;
		}
	}

	.focus-mode-options > span,
	.focus-mode-options > a,
	.focus-quality-options > button,
	.focus-utility-options > button {
		height: var(--focused-media-control-size);
	}

	.focus-controls > button {
		height: calc(var(--focused-media-control-size) + 4px);
	}

	.focus-camera-options {
		position: absolute;
		bottom: 0.75rem;
		left: 50%;
		display: flex;
		width: max-content;
		max-width: calc(100% - 1.5rem);
		transform: translateX(-50%);
		gap: 0.375rem;
		overflow-x: auto;
		overflow-y: hidden;
	}

	.focus-camera-option {
		position: relative;
		aspect-ratio: 16 / 9;
		width: 8rem;
		flex: none;
		overflow: hidden;
		border-radius: 0.25rem;
	}

	.focus-stage {
		--focused-media-control-size: 2.75rem;
		--focused-media-control-padding: 1px;
		--focused-media-toolbar-height: 3.5rem;
		display: grid;
		place-items: center;
	}

	.focus-layout-status {
		max-width: 12rem;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	@media (min-width: 48rem) and (pointer: fine) {
		.focus-stage {
			--focused-media-control-size: 1.75rem;
			--focused-media-control-padding: 1px;
			--focused-media-toolbar-height: 3rem;
		}

		.focus-controls {
			flex-wrap: nowrap;
			white-space: nowrap;
		}
	}

	@media (min-width: 64rem) {
		.wall-toolbar-space {
			padding-top: 4rem;
		}

		.focus-controls {
			gap: 0.5rem;
		}
	}

	@media (pointer: coarse) {
		.focus-stage {
			--focused-media-control-size: 2.75rem;
			--focused-media-toolbar-height: 4rem;
		}
	}

	@media (max-width: 47.999rem) {
		.focus-camera-option {
			width: 7rem;
		}
	}

	@media (min-width: 48rem) {
		.wall-tile-slot {
			min-height: 0;
		}

		.peek-wall-frame:has(.saved-layout) {
			container-type: size;
		}

		.layout-wall.saved-layout {
			width: min(100cqw, calc(100cqh * var(--peek-wall-ratio)));
			height: min(100cqh, calc(100cqw / var(--peek-wall-ratio)));
			margin-inline: auto;
			grid-template-columns: repeat(12, minmax(0, 1fr));
			grid-template-rows: repeat(12, minmax(0, 1fr));
		}

		.layout-wall.saved-layout .layout-tile {
			aspect-ratio: auto;
			grid-column: var(--layout-column);
			grid-row: var(--layout-row);
		}

		.layout-wall.saved-layout .layout-tile :global([data-peek-camera]) {
			width: 100%;
			height: 100%;
			aspect-ratio: auto;
		}
	}
</style>
