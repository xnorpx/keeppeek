<script lang="ts">
	import { capabilityActions } from '$lib/capability-actions';
	import { afterNavigate, goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { navigating, page } from '$app/state';
	import { onMount, tick, untrack } from 'svelte';
	import { useControlClient } from '$lib/control-context';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import {
		availableCivilDatesFromRanges,
		civilDateForTimestamp,
		civilDayBounds,
		civilPartsAt,
		civilTimeToUtcMs,
		formatCivilDate,
		formatFullTimestamp,
		formatTimeOfDay,
		isUtcTimeZone
	} from '$lib/display-timezone';
	import DisplayTimeZonePill from '$lib/components/DisplayTimeZonePill.svelte';
	import { EVENT_WORKFLOW_CAPABILITY, type EventWorkflowIdentity } from '$lib/event-workflow';
	import { EventWorkflow } from '$lib/event-workflow.svelte';
	import EventDetailDrawer from '$lib/components/EventDetailDrawer.svelte';
	import EventWorkflowNotice from '$lib/components/EventWorkflowNotice.svelte';
	import FocusedMediaViewport from '$lib/components/FocusedMediaViewport.svelte';
	import { RecordedFramePlayer, type ResumePicture } from '$lib/recorded-frame-player.svelte';
	import type { PresentedStoredFrame } from '$lib/stored-frame-step';
	import RecordedPlaybackControls from '$lib/components/RecordedPlaybackControls.svelte';
	import StoredPlaybackNotice from '$lib/components/StoredPlaybackNotice.svelte';
	import RecordedAudioPreview from '$lib/components/RecordedAudioPreview.svelte';
	import type { RecordedAudioTiming } from '$lib/proto/webrtc_pb';
	import KeepMobileControls from '$lib/components/KeepMobileControls.svelte';
	import type {
		EventPreviewHit,
		StoredMediaKeyFramePreview,
		StoredMediaPlayback,
		StoredMediaStartupPhase
	} from '$lib/control-client';
	import {
		decodeEventKeyframeBitmap,
		decodeEventKeyframePreview
	} from '$lib/event-keyframe-preview';
	import { emitTimelinePerformanceEvent } from '$lib/timeline-observability';
	import {
		TimelineRepository,
		type TimelineInterval,
		type TimelineViewport
	} from '$lib/timeline-repository.svelte';
	import { createEventExportRange, exportSelectionKey, type KeepMode } from '$lib/keep-modes';
	import {
		keepMomentSearchParams,
		parseKeepRoute,
		recordingMomentUrl,
		type KeepRoute
	} from '$lib/keep-link';
	import { isKeyboardTypingTarget } from '$lib/keyboard-shortcuts';
	import {
		browserSupportsRecordedEncoding,
		selectRecordedStream,
		type RecordedQualityPreference,
		type RecordedStreamId,
		type RecordedStreamSelection
	} from '$lib/recorded-playback-policy';
	import {
		defaultPlaybackPreferences,
		loadPlaybackPreferences,
		recordedPreference,
		savePlaybackPreferences,
		withMediaPreferences,
		withRecordedPreference
	} from '$lib/playback-preferences';
	import type { CameraListItem, RecordingEvent, RecordingSegment } from '$lib/types';
	import RecordedReviewExport from '$lib/components/RecordedReviewExport.svelte';
	import RecordedReviewWorkspace from '$lib/components/RecordedReviewWorkspace.svelte';
	import { reviewGroupPresets } from '$lib/recorded-review-requests';
	import KeepCameraSwitcher from '$lib/components/KeepCameraSwitcher.svelte';
	import CopyMomentLink from '$lib/components/CopyMomentLink.svelte';
	import KeepExportPanel from '$lib/components/KeepExportPanel.svelte';
	import TimelapseReview from '$lib/components/TimelapseReview.svelte';
	import ColdSeekState from '$lib/components/ColdSeekState.svelte';
	import KeepStories from '$lib/components/KeepStories.svelte';
	import KeepSwimlanes from '$lib/components/KeepSwimlanes.svelte';
	import HorizontalTimeline from '$lib/components/HorizontalTimeline.svelte';
	import OperationalEventDetail from '$lib/components/OperationalEventDetail.svelte';
	import VerticalTimeline from '$lib/components/VerticalTimeline.svelte';
	import { Button } from '$lib/components/ui/button/index.js';
	import { Skeleton } from '$lib/components/ui/skeleton/index.js';
	import ArchiveIcon from '@lucide/svelte/icons/archive';
	import CalendarDaysIcon from '@lucide/svelte/icons/calendar-days';
	import ChevronLeftIcon from '@lucide/svelte/icons/chevron-left';
	import ChevronRightIcon from '@lucide/svelte/icons/chevron-right';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';

	const initialRecordingWindowMs = 30 * 60_000;
	const exactMomentWindowMs = 5 * 60_000;
	const maximumRecordingWindowMs = 86_400_000;
	const cameraSwitchDurationMs = 180;
	const startupPhaseTimeoutMs = 3_000;
	const recordedQualityOptions: ReadonlyArray<{
		value: RecordedQualityPreference;
		label: string;
	}> = [
		{ value: 'auto', label: 'Auto' },
		{ value: 'high', label: 'High' },
		{ value: 'low', label: 'Low' },
		{ value: 'main', label: 'Main exact' },
		{ value: 'sub', label: 'Sub exact' }
	];
	const controlClient = useControlClient();
	const appearance = useOptionalAppearanceState();
	let activeTimeZone = $derived(appearance?.displayTimeZone ?? 'UTC');
	const timelineRepository = new TimelineRepository(controlClient);
	const workflow = new EventWorkflow(controlClient);
	let workflowIdentity = $state.raw<EventWorkflowIdentity | null>(null);
	let selectedWorkflowEvent = $state.raw<RecordingEvent | null>(null);

	let cameras: CameraListItem[] = $state([]);
	let reviewGroups = $derived(reviewGroupPresets(cameras));
	let mode = $state<KeepMode>('timeline');
	let cameraId = $state('');
	let stream = $state<'main' | 'sub'>('main');
	let dates: string[] = $state([]);
	let availabilityRanges = $state.raw<Array<{ startMs: number; endMs: number }> | null>(null);
	let availabilityRangesCameraId = '';
	let recordingDatesPending = false;
	let coverageTopUpController: AbortController | null = null;
	let coverageTopUpVersion = 0;
	let previousActiveTimeZone: string | null = null;
	let selectedDate = $state('');
	let segments: RecordingSegment[] = $state([]);
	let storyModeEvents = $state.raw<RecordingEvent[]>([]);
	let selected = $state<RecordingSegment | null>(null);
	let playheadMs: number | null = $state(null);
	let loading = $state(true);
	let error: string | null = $state(null);
	let playerError: string | null = $state(null);
	let playbackExplicitlyClosed = $state(false);
	let retryPlaybackTarget = $state<{
		cameraId: string;
		segment: RecordingSegment;
		offsetSeconds: number;
		play: boolean;
	} | null>(null);
	let video: HTMLVideoElement | null = $state(null);
	let recordedPlayer = $state<HTMLElement | null>(null);
	let decodedVideoWidth = $state(0);
	let decodedVideoHeight = $state(0);
	let decodedQualityBadge = $derived.by(() => {
		const maxEdge = Math.max(decodedVideoWidth, decodedVideoHeight);
		if (maxEdge <= 0) return null;
		if (maxEdge >= 3800) return '4K';
		if (maxEdge >= 2500) return '2K';
		if (maxEdge >= 1280) return 'HD';
		return 'SD';
	});
	let playbackVolume = $state(1);
	let storedPlayback = $state.raw<StoredMediaPlayback | null>(null);
	let playbackUrl: string | null = $state(null);
	const frames = new RecordedFramePlayer();
	let frameCanvas = $state<HTMLCanvasElement | null>(null);
	type ColdPicture = {
		picture: ResumePicture;
		canvas: HTMLCanvasElement;
		camera: string;
		stream: string;
	};
	let coldPicture = $state.raw<ColdPicture>();
	let frameResume = $state.raw<AbortController>();
	let selectedPicture = $derived(coldPicture?.picture ?? frames.selection);
	$effect(() => {
		const retained = coldPicture;
		const canvas = frameCanvas;
		if (!retained || !canvas || canvas === retained.canvas) return;
		canvas.width = retained.canvas.width;
		canvas.height = retained.canvas.height;
		canvas.getContext('2d')?.drawImage(retained.canvas, 0, 0);
	});

	let playbackAnchorMs = 0;
	let playbackVersion = 0;
	let playbackSourceCommitVersion: number | null = null;
	let playbackPreferences = $state.raw(defaultPlaybackPreferences());
	let playbackMuted = $state(false);
	let playbackNotice = $state<string | null>(null);
	let archivePlayback = $state(false);
	let recordedAudio = $state.raw<RecordedAudioTiming | undefined>();
	let audioPreviewOpen = $state(false);
	let audioPreviewBusy = $state(false);
	let audioPreviewSupported = $state(false);
	let liveAudioSupported = $state(false);
	let playbackAudioUnsubscribe: (() => void) | null = null;
	let requestedPlaybackVariant = $state<RecordedQualityPreference>('auto');
	let selectedPlaybackVariant = $state<RecordedStreamId | null>(null);
	let selectedPlaybackReason = $state('automatic');
	let selectedFallbackStream = $state<RecordedStreamId | null>(null);
	let playbackContentType = $state<string | null>(null);
	let playbackStartupPhase = $state<'idle' | 'opening' | StoredMediaStartupPhase | 'first-frame'>(
		'idle'
	);
	let keepNavigationStartedAtMs = 0;
	let keepFirstSegmentEmitted = false;
	let fallbackStreams = $state.raw<RecordedStreamId[]>([]);
	let rejectedStreams = $state.raw<Array<{ stream: RecordedStreamId; encoding: string }>>([]);
	let fallbackAttempted = false;
	let playbackFailureHandling = false;
	let playbackOpenController: AbortController | null = null;
	let playbackStartupTimer: ReturnType<typeof setTimeout> | null = null;
	let playbackErrorUnsubscribe: (() => void) | null = null;
	let playbackArchiveUnsubscribe: (() => void) | null = null;
	let playbackStartupUnsubscribe: (() => void) | null = null;
	let playbackFrameClockUnsubscribe: (() => void) | null = null;
	let cameraProfilesPromise: Promise<CameraListItem[]> | null = null;
	let playing = $state(false);
	let playbackRate = $state(1);
	let pendingSeekSeconds: number | null = null;
	let pendingPlay = false;
	let loadVersion = 0;
	let shuttleDirection = $state<-1 | 0 | 1>(0);
	let shuttleSpeed = $state(1);
	let timelineFollowRequest = $state(0);
	let exportRangeStartMs: number | null = $state(null);
	let exportRangeEndMs: number | null = $state(null);
	let exportSeedEvent = $state.raw<RecordingEvent | null>(null);
	const exportKey = $derived(exportSelectionKey(cameraId, selected, exportSeedEvent));
	let exportReturnHref = $state<string | null>(null);
	let configuredFrameRates = $state.raw<ReadonlyMap<string, number>>(new Map());
	let recordedStreamsByCamera = $state.raw<ReadonlyMap<string, ReadonlySet<RecordedStreamId>>>(
		new Map()
	);
	let healthAudioByCamera = $state.raw<ReadonlyMap<string, boolean>>(new Map());
	let coldSeekTimestampMs: number | null = $state(null);
	let coldSeekElapsedMs = $state(0);
	let coldSeekStartedAt = 0;
	let recordingLoadController: AbortController | null = null;
	let pendingLoadTargetMs: number | null = null;
	let targetLoadController: AbortController | null = null;
	let targetLoadVersion = 0;
	let recordingCoverage = $state.raw<TimelineInterval[]>([]);
	let latestTimelineViewport = $state.raw<TimelineViewport | null>(null);
	let eventSearchAvailable = $state(false);
	let eventWorkflowAvailable = $state(false);
	let bookmarksAvailable = $state(false);
	let autoStreamSupported = $state(false);
	let stillPreviewUrl = $state<string | null>(null);
	let stillPreviewBitmap = $state.raw<ImageBitmap | null>(null);
	let scrubPreviewCanvas = $state<HTMLCanvasElement | null>(null);
	let selectedOperationalEventId = $state<string | null>(null);
	let previewVersion = 0;
	let previewController: AbortController | null = null;
	const MAX_SCRUB_PREVIEW_CACHE = 96;
	const keyframePreviewCache = new Map<string, string>();
	const scrubBitmapCache = new Map<string, ImageBitmap>();
	const scrubIntervalCache = new Map<
		string,
		Array<{ startMs: number; endMs: number; cacheKey: string }>
	>();
	let scrubInFlightTarget: { cameraId: string; stream: string; requestedMs: number } | null = null;
	let keyFrameUnsubscribe: (() => void) | null = null;
	let scrubbing = $state(false);
	$effect(() => {
		const bitmap = stillPreviewBitmap;
		const canvas = scrubPreviewCanvas;
		if (!bitmap || !canvas) return;
		if (canvas.width !== bitmap.width) canvas.width = bitmap.width;
		if (canvas.height !== bitmap.height) canvas.height = bitmap.height;
		canvas.getContext('2d')?.drawImage(bitmap, 0, 0);
	});
	$effect.pre(() => {
		const element = video;
		const cursor = storedPlayback;
		const url = playbackUrl;
		if (mode !== 'timeline' || scrubbing || !element || !cursor || !url) return;
		return untrack(() => frames.follow(element, cursor));
	});
	let scrubTargetMs: number | null = null;
	let lastScrubbedTargetMs: number | null = null;
	let scrubHitClientCache = false;
	let scrubPump: { version: number; done: Promise<void> } | null = null;
	let scrubVersion = 0;
	let scrubPlayIntent = false;
	let scrubOpenController: AbortController | null = null;
	let ignoreNextPauseEvent = false;
	let mobilePortrait = $state(false);
	type MobilePanel = 'playback' | 'camera-date';
	let mobilePanel = $derived(
		(page.state as { keepMobilePanel?: MobilePanel }).keepMobilePanel ?? null
	);
	let mobileReturnFocus = $state.raw<HTMLElement | null>(null);
	let previousMobilePanel: MobilePanel | null = null;
	$effect(() => {
		const panel = mobilePanel;
		if (previousMobilePanel && !panel) untrack(updateUrl);
		previousMobilePanel = panel;
	});

	function openMobilePanel(panel: MobilePanel): void {
		mobileReturnFocus =
			document.activeElement instanceof HTMLElement ? document.activeElement : null;
		void goto(page.url.href, { state: { ...page.state, keepMobilePanel: panel }, shallow: true });
	}

	function closeMobilePanel(): void {
		if (mobilePanel) history.back();
	}
	let capabilitiesSeen = false;
	let guestRangeSupported = $state(false);
	let reconnectPending = false;
	let interruptedPlayback: {
		camera: string;
		segment: RecordingSegment;
		timestampMs: number;
		play: boolean;
		audioPreview?: number;
		version: number;
	} | null = null;
	let openingAudioPreview: number | undefined;
	let scrubUsesFragmentFallback = false;
	let secondaryLoadsReady = $state(false);
	let secondaryLoadsTimer: number | null = null;
	let cameraSwitchDirection = $state<-1 | 1>(1);
	let cameraSwitchPending = $state(false);
	let cameraSwitchAnimating = $state(false);
	let cameraSwitchFrameUrl = $state<string | null>(null);
	let cameraSwitchVersion = 0;
	let cameraSwitchTimer: number | null = null;
	let routeVersion = 0;
	let routeContext: KeepRoute | null = null;
	let reviewRoute = $state<KeepRoute | null>(null);
	let missingMomentMs = $state<number | null>(null);
	let appliedSearch = '';
	let playbackNoticeVisible = $derived(
		!playbackExplicitlyClosed &&
			(archivePlayback || !!playerError || playbackStartupPhase === 'opening')
	);
	let emptyPlaybackNotice = $derived(
		playbackNoticeVisible &&
			!(decodedVideoWidth > 0 && decodedVideoHeight > 0) &&
			!stillPreviewUrl &&
			!stillPreviewBitmap &&
			!cameraSwitchFrameUrl
	);

	let viewportSegments = $derived(
		timelineRepository.ranges.flatMap((range): RecordingSegment[] => {
			if (
				range.sourceId !== cameraId ||
				(range.streamId !== 'main' && range.streamId !== 'sub') ||
				!selectedDate
			) {
				return [];
			}
			return [recordingSegment(range.streamId, selectedDate, range.startMs, range.endMs)];
		})
	);
	let allSegments = $derived(mergeRecordingSegments([...segments, ...viewportSegments]));
	let playableSegments = $derived(
		segments
			.filter((segment) => segment.stream === stream)
			.toSorted((left, right) => left.start_time_ms - right.start_time_ms)
	);
	let orderedSegments = $derived(
		allSegments
			.filter((segment) => segment.stream === stream)
			.toSorted((left, right) => left.start_time_ms - right.start_time_ms)
	);
	let availableStreams = $derived(new Set(allSegments.map((segment) => segment.stream)));
	let selectedCamera = $derived(cameras.find((camera) => camera.id === cameraId) ?? null);
	let selectedCameraHasAudio = $derived.by(() => {
		const camera = selectedCamera;
		if (!camera) return false;
		if (recordedAudio?.audioPresent === true) return true;
		const healthAudio = healthAudioByCamera.get(camera.id);
		if (healthAudio === true) return true;
		if (camera.profiles.some((profile) => Boolean(profile.audio))) return true;
		if (camera.capabilities !== undefined) return camera.capabilities.audio;
		if (healthAudio === false) return false;
		return true;
	});
	let activeRecordedStream = $derived<RecordedStreamId | null>(
		selected?.stream ?? selectedPlaybackVariant ?? null
	);
	let displayedQualityPreference = $derived(recordedPreference(playbackPreferences, cameraId));
	let effectiveQualityOptions = $derived(
		recordedQualityOptions.map((option) => {
			if (
				(option.value === 'main' || option.value === 'sub') &&
				option.value === displayedQualityPreference &&
				activeRecordedStream !== null &&
				activeRecordedStream !== option.value
			) {
				return {
					...option,
					label: `${option.label} (${streamLabel(activeRecordedStream)})`
				};
			}
			return option;
		})
	);
	let selectedBitrateKbps = $derived(
		selectedCamera?.profiles.find((profile) => profile.stream === stream)?.bitrate_kbps ?? null
	);
	let dayBounds = $derived(selectedDate ? civilDayBounds(selectedDate, activeTimeZone) : null);
	let dayStartMs = $derived(dayBounds?.startMs ?? 0);
	let dayEndMs = $derived(dayBounds?.endMs ?? 0);
	let events = $derived(
		timelineRepository.events
			.filter(
				(event) =>
					event.start_time_ms < dayEndMs &&
					(event.operational
						? (event.end_time_ms ?? dayEndMs) > dayStartMs
						: event.start_time_ms >= dayStartMs)
			)
			.map(withWorkflow)
	);
	let selectedOperationalEvent = $derived(
		events.find((event) => event.id === selectedOperationalEventId && event.operational) ?? null
	);
	let swimlaneAnchorMs = $derived.by(() => {
		if (playheadMs !== null) return playheadMs;
		const latestSegment = orderedSegments.at(-1);
		if (latestSegment !== undefined) return latestSegment.end_time_ms;
		return dayStartMs > 0 ? Math.floor((dayStartMs + dayEndMs) / 2) : Date.now();
	});
	let dateIndex = $derived(dates.indexOf(selectedDate));
	let previousMoment = $derived(
		missingMomentMs === null
			? null
			: (playableSegments.findLast((segment) => segment.end_time_ms <= missingMomentMs!) ?? null)
	);
	let nextMoment = $derived(
		missingMomentMs === null
			? null
			: (playableSegments.find((segment) => segment.start_time_ms > missingMomentMs!) ?? null)
	);
	let olderDate = $derived(dateIndex >= 0 ? (dates[dateIndex + 1] ?? null) : null);
	let newerDate = $derived(dateIndex > 0 ? (dates[dateIndex - 1] ?? null) : null);
	let estimatedFrameIntervalSeconds = $derived.by(() => {
		const frameRate = configuredFrameRates.get(`${cameraId}:${stream}`);
		return frameRate && frameRate > 0 ? 1 / frameRate : null;
	});
	let isLiveDate = $derived(
		selectedDate.length > 0 && selectedDate === civilDateForTimestamp(Date.now(), activeTimeZone)
	);

	$effect(() => {
		const nextTimeZone = activeTimeZone;
		if (previousActiveTimeZone === null) {
			previousActiveTimeZone = nextTimeZone;
			return;
		}
		if (previousActiveTimeZone === nextTimeZone) return;
		const prevTimeZone = previousActiveTimeZone;
		previousActiveTimeZone = nextTimeZone;
		untrack(() => handleDisplayTimeZoneChange(prevTimeZone, nextTimeZone));
	});

	$effect(() => {
		if (coldSeekTimestampMs === null) return;
		const updateElapsed = () => {
			coldSeekElapsedMs = Math.max(0, performance.now() - coldSeekStartedAt);
		};
		updateElapsed();
		const timer = window.setInterval(updateElapsed, 100);
		return () => window.clearInterval(timer);
	});

	$effect(() => {
		if (!secondaryLoadsReady || !isLiveDate || mode !== 'timeline') return;
		const timer = window.setInterval(() => {
			const viewport = latestTimelineViewport;
			if (!viewport) return;
			const refreshStartMs = Math.max(viewport.startMs, viewport.endMs - 5 * 60_000);
			timelineRepository.invalidate(refreshStartMs, viewport.endMs + viewport.bucketMs);
			void loadTimelineViewport(viewport);
		}, 5_000);
		return () => window.clearInterval(timer);
	});

	$effect(() => {
		if (mode === 'timeline' || !recordingDatesPending) return;
		recordingDatesPending = false;
		void discoverRecordingDates(false);
	});

	$effect(() => {
		if (!secondaryLoadsReady || mode !== 'stories' || !cameraId || !selectedDate) {
			storyModeEvents = [];
			return;
		}
		const controller = new AbortController();
		const bounds = civilDayBounds(selectedDate, activeTimeZone);
		const dayStart = bounds.startMs;
		const dayEnd = bounds.endMs;
		const endMs = Math.min(dayEnd, Math.max(dayStart + 1, swimlaneAnchorMs));
		const startMs = Math.max(dayStart, endMs - 6 * 60 * 60_000);
		void controlClient
			.searchEventMetadata({
				sourceIds: [cameraId],
				workflow: workflowIdentity ? {} : undefined,
				streamId: 'main',
				startMs,
				endMs,
				eventTypes: ['story'],
				pageSize: 18,
				signal: controller.signal
			})
			.then((result) => {
				if (!controller.signal.aborted) {
					workflow.hydrate(result.hits.flatMap((hit) => (hit.workflow ? [hit.workflow] : [])));
					storyModeEvents = result.hits.map(recordingEventFromHit);
				}
			})
			.catch(() => {
				if (!controller.signal.aborted) storyModeEvents = [];
			});
		return () => controller.abort();
	});

	$effect(() => {
		if (!workflowIdentity || !secondaryLoadsReady || !cameraId) return;
		const viewport = latestTimelineViewport;
		const targets = timelineRepository.events
			.filter(
				(event) =>
					!event.operational &&
					(!viewport ||
						(event.start_time_ms < viewport.endMs &&
							(event.end_time_ms ?? event.start_time_ms + 1) > viewport.startMs))
			)
			.slice(0, 128)
			.map((event) => ({ sourceId: event.source_id ?? cameraId, eventId: event.id }));
		const controller = new AbortController();
		if (targets.length)
			void workflow.load(targets, false, controller.signal).catch((cause: unknown) => {
				if (!controller.signal.aborted)
					workflow.error =
						cause instanceof Error ? cause.message : 'Event review state could not be loaded.';
			});
		return () => controller.abort();
	});

	$effect(() => {
		if (mode === 'export' || shuttleDirection !== -1 || !selected) return;
		const reverse = () => {
			if (reconnectPending || interruptedPlayback || !storedPlayback) return;
			const current = playheadMs ?? selected?.start_time_ms;
			if (current !== undefined) seekToTimestamp(current - shuttleSpeed * 250, false);
		};
		untrack(reverse);
		const timer = window.setInterval(reverse, 250);
		return () => window.clearInterval(timer);
	});

	onMount(() => {
		keepNavigationStartedAtMs = performance.now();
		const portraitMedia = window.matchMedia('(max-width: 47.999rem) and (orientation: portrait)');
		const updateOrientation = () => (mobilePortrait = portraitMedia.matches);
		updateOrientation();
		portraitMedia.addEventListener('change', updateOrientation);
		const unsubscribeCapabilities = controlClient.onCapabilities((capabilityIds) => {
			guestRangeSupported = capabilityIds.includes(
				capabilityActions.shareRecordingRange.capability
			);
			audioPreviewSupported = capabilityIds.includes('keeppeek.recorded-audio.v1');
			liveAudioSupported = capabilityIds.includes('keeppeek.live-audio-timing.v1');
			eventSearchAvailable = capabilityIds.includes('keeppeek.event-search');
			eventWorkflowAvailable = capabilityIds.includes(EVENT_WORKFLOW_CAPABILITY);
			bookmarksAvailable = capabilityIds.includes('keeppeek.bookmarks.v1');
			autoStreamSupported = capabilityIds.includes('keeppeek.stored-media-auto-stream.v1');
			if (capabilityIds.length === 0) {
				if (capabilitiesSeen) reconnectPending = true;
				return;
			}
			capabilitiesSeen = true;
		});
		const unsubscribeAccess = controlClient.onAccessState((access) => {
			if (access.status === 'checking' && access.session) {
				if (!interruptedPlayback) interruptStoredPlayback();
				reconnectPending = true;
				return;
			}
			if (access.status === 'authenticated' && reconnectPending) {
				reconnectPending = false;
				if (access.cameraSourceIds && !access.cameraSourceIds.includes(cameraId)) {
					interruptedPlayback = null;
					return;
				}
				void resumeStoredPlayback();
				timelineRepository.revalidate();
				if (latestTimelineViewport) void loadTimelineViewport(latestTimelineViewport);
			}
			if (!access.session) {
				interruptedPlayback = null;
				workflow.setActor('');
				workflowIdentity = null;
				selectedWorkflowEvent = null;
			} else if (eventWorkflowAvailable) {
				try {
					workflowIdentity = controlClient.eventWorkflowIdentity();
					workflow.setActor(workflowIdentity.actorId);
				} catch (cause) {
					workflow.error =
						cause instanceof Error ? cause.message : 'Event review identity is unavailable.';
				}
			}
		});
		void initialize();
		return () => {
			routeVersion += 1;
			portraitMedia.removeEventListener('change', updateOrientation);
			unsubscribeCapabilities();
			unsubscribeAccess();
			workflow.setActor('');
			if (secondaryLoadsTimer !== null) window.clearTimeout(secondaryLoadsTimer);
			if (cameraSwitchTimer !== null) window.clearTimeout(cameraSwitchTimer);
			if (cameraSwitchFrameUrl) URL.revokeObjectURL(cameraSwitchFrameUrl);
			previewController?.abort();
			for (const url of keyframePreviewCache.values()) URL.revokeObjectURL(url);
			keyframePreviewCache.clear();
			for (const bitmap of scrubBitmapCache.values()) bitmap.close();
			scrubBitmapCache.clear();
			scrubIntervalCache.clear();
			recordingLoadController?.abort();
			targetLoadController?.abort();
			coverageTopUpController?.abort();
			playbackOpenController?.abort();
			scrubOpenController?.abort();
			clearPlaybackStartupTimer();
			detachPlaybackObservers();
			timelineRepository.dispose();
			loadVersion += 1;
			playbackVersion += 1;
			void closeStoredPlayback();
		};
	});

	afterNavigate(({ from, to }) => {
		if (
			from &&
			from.route.id === '/keep' &&
			to?.route.id === '/keep' &&
			from.url.href !== to.url.href &&
			to.url.search !== appliedSearch
		) {
			void initialize(to.url.search);
		}
	});

	async function initialize(search = window.location.search): Promise<void> {
		cancelFrameResume();
		selectedWorkflowEvent = null;
		const version = ++routeVersion;
		const switchVersion = cameraSwitchVersion;
		appliedSearch = search;
		loadVersion += 1;
		recordingLoadController?.abort();
		targetLoadController?.abort();
		coverageTopUpController?.abort();
		coverageTopUpVersion += 1;
		availabilityRanges = null;
		availabilityRangesCameraId = '';
		loading = true;
		error = null;
		playerError = null;
		playbackNotice = null;
		missingMomentMs = null;
		try {
			const route = parseKeepRoute(search, resolve('/events'));
			routeContext = route;
			reviewRoute = null;
			await selectSegment(null);
			if (version !== routeVersion) return;
			segments = [];
			cameraId = '';
			dates = [];
			if (route.invalid) {
				throw new Error(
					'Invalid recording link. Check the camera, timestamp, date, and stream parameters.'
				);
			}
			playbackPreferences = loadPlaybackPreferences(window.localStorage);
			playbackMuted = playbackPreferences.media.muted;
			playbackRate = playbackPreferences.media.playbackRate;
			mode = route.mode;
			exportReturnHref = route.returnHref;
			exportSeedEvent = null;
			const cachedCameras = controlClient.peekCachedCameras?.() ?? [];
			const rawCamerasPromise = controlClient.getCameras();
			const healthPromise = loadConfiguredFrameRates(version);
			const canUseCachedCameras =
				cachedCameras.length > 0 &&
				(!route.cameraId || cachedCameras.some((camera) => camera.id === route.cameraId));
			cameraProfilesPromise = canUseCachedCameras
				? rawCamerasPromise.catch(() => cachedCameras)
				: rawCamerasPromise;
			if (canUseCachedCameras) {
				void cameraProfilesPromise
					.then((fresh) => {
						if (version === routeVersion && fresh.length > 0) cameras = fresh;
					})
					.catch(() => undefined);
			}
			const nextCameras = canUseCachedCameras ? cachedCameras : await cameraProfilesPromise;
			if (version !== routeVersion) return;
			cameras = nextCameras;
			cameraId = route.cameraId || cameras[0]?.id || '';
			if (route.cameraId && !cameras.some((camera) => camera.id === route.cameraId)) {
				const fallback =
					route.mode === 'timeline'
						? route.review?.cameraIds.find((id) => cameras.some((camera) => camera.id === id))
						: undefined;
				if (!fallback) {
					throw new Error(
						'The requested camera is unavailable or you are not authorized to view it. Select an available camera.'
					);
				}
				cameraId = fallback;
			}
			if (route.streamPreference && cameraId && (!route.cameraId || cameraId === route.cameraId)) {
				playbackPreferences = withRecordedPreference(
					playbackPreferences,
					cameraId,
					route.streamPreference
				);
			}
			if (route.review && route.timestampMs !== null) {
				reviewRoute = { ...route, cameraId };
				return;
			}
			const recordingsPromise = loadRouteRecordings(route, version);
			const routeEventPromise =
				cameraSwitchVersion === switchVersion ? loadRouteEvent(route, version) : Promise.resolve();
			await recordingsPromise;
			if (version !== routeVersion) return;
			await routeEventPromise;
			void healthPromise;
		} catch (cause) {
			if (version === routeVersion)
				error = cause instanceof Error ? cause.message : 'Failed to open Keep';
		} finally {
			if (version === routeVersion) loading = false;
		}
	}

	async function loadConfiguredFrameRates(version: number): Promise<void> {
		const health = await controlClient.getHealth().catch(() => null);
		if (version !== routeVersion) return;
		if (health?.system) {
			appearance?.syncServerTimeZone(health.system.timezone_name ?? null);
		}
		configuredFrameRates = new Map(
			(health?.cameras ?? []).flatMap((camera) =>
				camera.configured_profiles.flatMap((profile) =>
					profile.framerate && profile.framerate > 0
						? [[`${camera.id}:${profile.stream}`, profile.framerate] as const]
						: []
				)
			)
		);
		const recordedMap = new Map<string, ReadonlySet<RecordedStreamId>>();
		const audioMap = new Map<string, boolean>();
		for (const camera of health?.cameras ?? []) {
			if (camera.streams && camera.streams.length > 0) {
				audioMap.set(
					camera.id,
					camera.streams.some(
						(candidate) =>
							candidate.type.toLowerCase().includes('audio') ||
							candidate.codec?.toLowerCase() === 'aac'
					)
				);
			}
			const dimensions = camera.dimensions;
			if (!dimensions || dimensions.recording_video_stream_ids.length === 0) continue;
			const recorded = new Set<RecordedStreamId>();
			if (
				dimensions.recorded_main_duration_ms > 0 ||
				dimensions.recording_video_stream_ids.some((id) => id === 'main' || id.endsWith('/main'))
			) {
				recorded.add('main');
			}
			if (
				dimensions.recorded_sub_duration_ms > 0 ||
				dimensions.recording_video_stream_ids.some((id) => id === 'sub' || id.endsWith('/sub'))
			) {
				recorded.add('sub');
			}
			if (recorded.size > 0) recordedMap.set(camera.id, recorded);
		}
		recordedStreamsByCamera = recordedMap;
		healthAudioByCamera = audioMap;
	}

	async function fetchRecordingDatesForCamera(sourceId: string): Promise<string[]> {
		if (typeof controlClient.getRecordingAvailabilityRanges === 'function') {
			const ranges = await controlClient.getRecordingAvailabilityRanges(sourceId, 900_000);
			if (sourceId === cameraId) {
				availabilityRanges = ranges;
				availabilityRangesCameraId = sourceId;
			}
			return availableCivilDatesFromRanges(ranges, activeTimeZone);
		}
		if (sourceId === cameraId) {
			availabilityRanges = null;
			availabilityRangesCameraId = '';
		}
		return controlClient.getRecordingDates(sourceId);
	}

	function handleDisplayTimeZoneChange(previousTimeZone: string, nextTimeZone: string): void {
		if (!cameraId) return;
		if (availabilityRanges !== null && availabilityRangesCameraId === cameraId) {
			dates = availableCivilDatesFromRanges(availabilityRanges, nextTimeZone);
		}
		const anchorMs = playheadMs ?? selected?.start_time_ms ?? pendingLoadTargetMs ?? null;
		let nextDate = selectedDate;
		if (anchorMs !== null) {
			nextDate = civilDateForTimestamp(anchorMs, nextTimeZone);
		} else if (
			selectedDate &&
			selectedDate === civilDateForTimestamp(Date.now(), previousTimeZone)
		) {
			nextDate = civilDateForTimestamp(Date.now(), nextTimeZone);
		}
		if (!nextDate) return;
		if (nextDate !== selectedDate) {
			selectedDate = nextDate;
			if (selected && selected.date !== nextDate) {
				selected = { ...selected, date: nextDate };
			}
			if (retryPlaybackTarget && retryPlaybackTarget.cameraId === cameraId) {
				retryPlaybackTarget = {
					...retryPlaybackTarget,
					segment: { ...retryPlaybackTarget.segment, date: nextDate }
				};
			}
		}
		if (segments.length > 0 && !dates.includes(nextDate)) {
			dates = [...dates, nextDate].toSorted().toReversed();
		}
		updateUrl();
		const nextBounds = civilDayBounds(nextDate, nextTimeZone);
		void topUpCivilDayCoverage(cameraId, nextDate, nextBounds.startMs, nextBounds.endMs);
	}

	async function topUpCivilDayCoverage(
		sourceId: string,
		targetDate: string,
		startMs: number,
		endMs: number
	): Promise<void> {
		if (!sourceId || !targetDate || startMs >= endMs) return;
		const version = ++coverageTopUpVersion;
		coverageTopUpController?.abort();
		const controller = new AbortController();
		coverageTopUpController = controller;
		try {
			const [response] = await controlClient.getRecordingsInRange(
				[sourceId],
				targetDate,
				startMs,
				endMs,
				controller.signal
			);
			if (
				version !== coverageTopUpVersion ||
				controller.signal.aborted ||
				sourceId !== cameraId ||
				targetDate !== selectedDate
			) {
				return;
			}
			if (response && response.segments.length > 0) {
				const merged = mergeRecordingSegments([...segments, ...response.segments]);
				segments = merged;
				syncSelectedToMergedSegment(merged, targetDate);
				if (!dates.includes(targetDate)) {
					dates = [...dates, targetDate].toSorted().toReversed();
				}
			}
			recordingCoverage = [...recordingCoverage, { startMs, endMs }];
			if (latestTimelineViewport && mode === 'timeline') {
				void loadTimelineViewport(latestTimelineViewport);
			}
		} catch {
			// Preserve active playback when a background civil-day coverage top-up fails or aborts.
		} finally {
			if (coverageTopUpController === controller) coverageTopUpController = null;
		}
	}

	async function loadRouteRecordings(route: KeepRoute, version: number): Promise<void> {
		if (!cameraId) return;
		const targetSourceId = cameraId;
		const today = civilDateForTimestamp(Date.now(), activeTimeZone);
		const date =
			route.timestampMs !== null
				? civilDateForTimestamp(route.timestampMs, activeTimeZone)
				: (route.date ?? today);
		const discoverLatest = route.date === null && route.timestampMs === null;
		const datesPromise = discoverLatest
			? fetchRecordingDatesForCamera(targetSourceId).catch((): string[] => [])
			: null;
		if (version !== routeVersion) return;
		const exactStream =
			route.streamPreference === 'main' || route.streamPreference === 'sub'
				? route.streamPreference
				: null;
		await loadRecordings(
			date,
			route.timestampMs ?? undefined,
			playbackPreferences.media.playing,
			exactStream,
			{
				exactMoment: route.timestampMs !== null,
				deferLoadingClear: datesPromise !== null
			}
		);
		if (version !== routeVersion || targetSourceId !== cameraId) return;
		if (datesPromise) {
			const nextDates = await datesPromise;
			if (version !== routeVersion || targetSourceId !== cameraId) return;
			dates =
				segments.length > 0 && !nextDates.includes(date)
					? [...nextDates, date].toSorted().toReversed()
					: nextDates;
			if (segments.length === 0 && nextDates[0] && nextDates[0] !== date) {
				await loadRecordings(
					nextDates[0],
					undefined,
					playbackPreferences.media.playing,
					exactStream,
					{ exactMoment: false }
				);
			}
		} else {
			scheduleRecordingDateDiscovery();
		}
	}

	async function loadRouteEvent(route: KeepRoute, version: number): Promise<void> {
		const sourceId = cameraId;
		if (
			!route.eventId ||
			route.timestampMs === null ||
			!sourceId ||
			(route.cameraId && route.cameraId !== sourceId)
		)
			return;
		const switchVersion = cameraSwitchVersion;
		const event = await resolveExportSeedEvent(route.eventId, sourceId, route.timestampMs);
		if (version !== routeVersion || sourceId !== cameraId || switchVersion !== cameraSwitchVersion)
			return;
		exportSeedEvent = event;
		if (event && mode === 'export') {
			const range = createEventExportRange(event, selectedBitrateKbps);
			exportRangeStartMs = range.startMs;
			exportRangeEndMs = range.endMs;
		} else if (!event && mode === 'export') {
			error = 'The selected event revision is no longer available for export.';
		}
	}

	async function loadRecordings(
		date?: string,
		targetTimestampMs?: number,
		play = true,
		requestedStream: RecordedStreamId | null = null,
		{
			exactMoment = false,
			deferLoadingClear = false
		}: { exactMoment?: boolean; deferLoadingClear?: boolean } = {}
	) {
		if (!cameraId) return;
		deferSecondaryLoads();
		const version = ++loadVersion;
		playbackVersion += 1;
		scrubVersion += 1;
		scrubTargetMs = null;
		lastScrubbedTargetMs = null;
		scrubHitClientCache = false;
		stillPreviewBitmap = null;
		scrubOpenController?.abort();
		scrubOpenController = null;
		scrubbing = false;
		playbackOpenController?.abort();
		playbackOpenController = null;
		clearPlaybackStartupTimer();
		targetLoadVersion += 1;
		targetLoadController?.abort();
		coverageTopUpVersion += 1;
		coverageTopUpController?.abort();
		recordingLoadController?.abort();
		const controller = new AbortController();
		recordingLoadController = controller;
		loading = true;
		error = null;
		playerError = null;
		missingMomentMs = null;
		const requestedDate =
			(date ?? selectedDate) || civilDateForTimestamp(Date.now(), activeTimeZone);
		pendingLoadTargetMs = targetTimestampMs ?? null;
		selectedDate = requestedDate;
		segments = [];
		recordingCoverage = [];
		try {
			const response = await loadInitialRecordingWindow(
				requestedDate,
				targetTimestampMs,
				controller,
				version
			);
			if (version !== loadVersion) return;
			await cameraProfilesPromise?.catch(() => []);
			if (version !== loadVersion || controller.signal.aborted) return;
			const resolvedDate =
				targetTimestampMs !== undefined
					? civilDateForTimestamp(targetTimestampMs, activeTimeZone)
					: selectedDate || requestedDate;
			if (resolvedDate !== selectedDate) {
				selectedDate = resolvedDate;
			}
			segments = response.segments;
			recordingCoverage = response.coverage;
			if (response.segments.length > 0 && !dates.includes(resolvedDate)) {
				dates = [...dates, resolvedDate].toSorted().toReversed();
			}
			await selectLoadedRecording(response.segments, {
				timestampMs: targetTimestampMs,
				play,
				requestedStream,
				exactMoment
			});
			if (version !== loadVersion || controller.signal.aborted) return;
			if (resolvedDate !== requestedDate) {
				const resolvedBounds = civilDayBounds(resolvedDate, activeTimeZone);
				void topUpCivilDayCoverage(
					cameraId,
					resolvedDate,
					resolvedBounds.startMs,
					resolvedBounds.endMs
				);
			}
			emitKeepFirstSegment();
			releaseSecondaryLoads();
			updateUrl();
		} catch (cause) {
			if (version !== loadVersion) return;
			if (cause instanceof DOMException && cause.name === 'AbortError') return;
			cameraSwitchPending = false;
			cameraSwitchAnimating = false;
			clearCameraSwitchFrame();
			error = cause instanceof Error ? cause.message : 'Failed to load recordings';
			segments = [];
			selected = null;
			playheadMs = null;
			void closeStoredPlayback();
		} finally {
			if (version === loadVersion) {
				pendingLoadTargetMs = null;
				if (!(deferLoadingClear && segments.length === 0)) {
					loading = false;
				}
			}
		}
	}

	async function selectLoadedRecording(
		available: RecordingSegment[],
		{
			timestampMs,
			play,
			requestedStream,
			exactMoment
		}: {
			timestampMs: number | undefined;
			play: boolean;
			requestedStream: RecordedStreamId | null;
			exactMoment: boolean;
		}
	): Promise<void> {
		const covering =
			timestampMs !== undefined && exactMoment
				? available.filter(
						(segment) => timestampMs >= segment.start_time_ms && timestampMs < segment.end_time_ms
					)
				: [];
		const coveringMatchesRequested =
			requestedStream === null || covering.some((segment) => segment.stream === requestedStream);
		const selection = chooseRecordedStream(
			covering.length > 0 && coveringMatchesRequested ? covering : available,
			requestedStream
		);
		if (selection.selectedStream === null) {
			await selectSegment(null);
			playerError = unsupportedRecordedPlaybackMessage(selection);
			if (timestampMs !== undefined && exactMoment) {
				playheadMs = timestampMs;
				if (available.length === 0) {
					missingMomentMs = timestampMs;
					playerError =
						'No retained recording is available near this moment. Footage may have expired or never been recorded.';
				}
			}
			return;
		}
		stream = selection.selectedStream;
		const candidates = available
			.filter((segment) => segment.stream === stream)
			.toSorted((left, right) => left.start_time_ms - right.start_time_ms);
		const target = timestampMs === undefined ? null : recordingTarget(candidates, timestampMs);
		if (
			timestampMs !== undefined &&
			exactMoment &&
			(!target ||
				timestampMs < target.segment.start_time_ms ||
				timestampMs >= target.segment.end_time_ms)
		) {
			await selectSegment(null);
			missingMomentMs = timestampMs;
			playheadMs = timestampMs;
			playerError =
				'No recording covers this exact moment. Choose a previous or next recording to move the playhead.';
		} else if (target) {
			await selectSegment(target.segment, target.offsetSeconds, play);
		} else {
			await selectSegment(candidates.at(-1) ?? null, 0, play);
		}
	}

	function openNeighbor(segment: RecordingSegment, previous: boolean): void {
		missingMomentMs = null;
		playerError = null;
		const timestampMs = previous ? segment.end_time_ms - 1 : segment.start_time_ms;
		void selectSegment(segment, (timestampMs - segment.start_time_ms) / 1000, playbackIntent());
	}

	function emitKeepFirstSegment(): void {
		if (keepFirstSegmentEmitted || !selected) return;
		keepFirstSegmentEmitted = true;
		emitTimelinePerformanceEvent('KeepFirstSegment', {
			sourceId: cameraId,
			streamId: selected.stream,
			durationMs: Math.max(0, performance.now() - keepNavigationStartedAtMs)
		});
	}

	function chooseRecordedStream(
		availableSegments: readonly RecordingSegment[],
		requestedStream: RecordedStreamId | null,
		preference = recordedPreference(playbackPreferences, cameraId)
	): RecordedStreamSelection {
		const availableSet = new Set(availableSegments.map((segment) => segment.stream));
		const explicitQualityChoice =
			requestedStream ?? (preference === 'main' || preference === 'sub' ? preference : null);
		const recordedStreams = recordedStreamsByCamera.get(cameraId);
		const filteredStreams = recordedStreams
			? new Set([...availableSet].filter((candidate) => recordedStreams.has(candidate)))
			: availableSet;
		const selection = selectRecordedStream(selectedCamera, {
			availableStreams: filteredStreams.size > 0 ? filteredStreams : availableSet,
			requestedStream,
			preference,
			isEncodingSupported: browserSupportsRecordedEncoding
		});
		requestedPlaybackVariant = requestedStream ?? preference;
		selectedPlaybackReason = selection.reason;
		selectedPlaybackVariant = selection.selectedStream;
		fallbackStreams = selection.fallbackStreams;
		rejectedStreams = selection.rejectedStreams;
		fallbackAttempted = false;
		playbackFailureHandling = false;
		selectedFallbackStream = null;
		playbackNotice = compatibilityFallbackNotice(selection, explicitQualityChoice);
		return selection;
	}

	function compatibilityFallbackNotice(
		selection: RecordedStreamSelection,
		requestedStream: RecordedStreamId | null
	): string | null {
		if (selection.selectedStream === null) return null;
		const rejected =
			selection.rejectedStreams.find((candidate) => candidate.stream === requestedStream) ??
			selection.rejectedStreams[0];
		if (rejected) {
			return `${streamLabel(rejected.stream)} uses ${rejected.encoding}, which this browser cannot decode. Playing ${streamLabel(selection.selectedStream)} instead.`;
		}
		return null;
	}

	function requestedOpenStreamId(segmentStream: RecordedStreamId): RecordedStreamId | 'auto' {
		if (
			autoStreamSupported &&
			!fallbackAttempted &&
			rejectedStreams.length === 0 &&
			(displayedQualityPreference === 'auto' || displayedQualityPreference === 'high')
		) {
			return 'auto';
		}
		return segmentStream;
	}

	function unsupportedRecordedPlaybackMessage(selection: RecordedStreamSelection): string {
		if (selection.rejectedStreams.length === 0) {
			return 'No recorded variant is available for this camera and time.';
		}
		const codecs = selection.rejectedStreams
			.map((candidate) => `${streamLabel(candidate.stream)} (${candidate.encoding})`)
			.join(', ');
		return `This browser cannot decode the available recordings: ${codecs}. Configure an H.264 recording profile; stored playback transcoding is not available.`;
	}

	function streamLabel(value: RecordedStreamId): string {
		return value === 'main' ? 'Main' : 'Sub';
	}

	async function loadInitialRecordingWindow(
		date: string,
		targetTimestampMs: number | undefined,
		controller: AbortController,
		version: number
	): Promise<{ segments: RecordingSegment[]; coverage: TimelineInterval[] }> {
		const bounds = civilDayBounds(date, activeTimeZone);
		const dayStart = bounds.startMs;
		const dayEnd = bounds.endMs;
		const fullDaySpanMs = Math.max(maximumRecordingWindowMs, bounds.durationMs);
		const currentDay = civilDateForTimestamp(Date.now(), activeTimeZone);
		const edgeMs =
			targetTimestampMs ?? (date === currentDay ? Math.min(Date.now(), dayEnd) : dayEnd);
		let cursorMs = edgeMs;
		let durationMs =
			targetTimestampMs !== undefined ? exactMomentWindowMs : initialRecordingWindowMs;
		let accumulated: RecordingSegment[] = [];
		let coverage: TimelineInterval[] = [];
		let searchComplete = false;
		do {
			const startMs = Math.max(dayStart, cursorMs - durationMs);
			const endMs = Math.min(
				dayEnd,
				targetTimestampMs === undefined ? cursorMs : edgeMs + durationMs
			);
			const [response] = await controlClient.getRecordingsInRange(
				[cameraId],
				date,
				startMs,
				endMs,
				controller.signal,
				(pages) => {
					if (version !== loadVersion || !pages[0]) return;
					segments = mergeRecordingSegments([...accumulated, ...pages[0].segments]);
				}
			);
			if (version !== loadVersion || controller.signal.aborted) {
				throw new DOMException('Recording query was cancelled.', 'AbortError');
			}
			accumulated = mergeRecordingSegments([...accumulated, ...response.segments]);
			coverage = [...coverage, { startMs, endMs }];
			searchComplete =
				targetTimestampMs !== undefined ||
				accumulated.length > 0 ||
				(startMs === dayStart && endMs === dayEnd) ||
				startMs === dayStart;
			if (!searchComplete) {
				if (targetTimestampMs === undefined) cursorMs = startMs;
				durationMs = fullDaySpanMs;
			}
		} while (!searchComplete);
		return { segments: accumulated, coverage };
	}

	async function discoverRecordingDates(selectLatestWhenEmpty: boolean): Promise<void> {
		const sourceId = cameraId;
		const version = loadVersion;
		try {
			const nextDates = await fetchRecordingDatesForCamera(sourceId);
			if (version !== loadVersion || sourceId !== cameraId) return;
			const anchorMs = playheadMs ?? selected?.start_time_ms ?? pendingLoadTargetMs ?? null;
			if (anchorMs !== null) {
				const anchorDate = civilDateForTimestamp(anchorMs, activeTimeZone);
				if (anchorDate !== selectedDate) {
					selectedDate = anchorDate;
					if (selected && selected.date !== anchorDate) {
						selected = { ...selected, date: anchorDate };
					}
				}
			}
			dates =
				segments.length > 0 && selectedDate && !nextDates.includes(selectedDate)
					? [...nextDates, selectedDate].toSorted().toReversed()
					: nextDates;
			if (
				selectLatestWhenEmpty &&
				segments.length === 0 &&
				nextDates[0] &&
				nextDates[0] !== selectedDate
			) {
				await loadRecordings(nextDates[0], undefined, playbackIntent());
			}
		} catch {
			if (version === loadVersion && segments.length > 0 && !dates.includes(selectedDate)) {
				dates = [selectedDate];
			}
		}
	}

	function handleTimelineViewport(viewport: TimelineViewport): void {
		latestTimelineViewport = viewport;
		if (secondaryLoadsReady) void loadTimelineViewport(viewport);
	}

	async function loadTimelineViewport(viewport: TimelineViewport): Promise<void> {
		if (!cameraId || !selectedDate || mode !== 'timeline') return;
		// Bucket live-tail upper bound to 15s windows so idle ticks stay inside coverage cache.
		const maximumMs = isLiveDate
			? Math.min(dayEndMs, Math.ceil(Date.now() / 15_000) * 15_000)
			: dayEndMs;
		await timelineRepository
			.loadWindow({
				...viewport,
				sourceIds: [cameraId],
				minimumMs: dayStartMs,
				maximumMs
			})
			.catch(() => undefined);
		if (recordingDatesPending) {
			recordingDatesPending = false;
			void discoverRecordingDates(false);
		}
	}

	function scheduleRecordingDateDiscovery(): void {
		recordingDatesPending = true;
		if (mode !== 'timeline') {
			recordingDatesPending = false;
			void discoverRecordingDates(false);
		} else if (secondaryLoadsReady && latestTimelineViewport) {
			void loadTimelineViewport(latestTimelineViewport);
		}
	}

	function showNearestCachedPreview(timestampMs: number): void {
		if (scrubbing && stillPreviewBitmap !== null) return;
		let nearestUrl: string | null = null;
		let nearestDistance = 30_001;
		for (const event of events) {
			if (!event.thumbnail_url) continue;
			const distance = Math.abs(event.start_time_ms - timestampMs);
			if (distance < nearestDistance) {
				nearestDistance = distance;
				nearestUrl = event.thumbnail_url;
			}
		}
		if (nearestUrl) stillPreviewUrl = nearestUrl;
	}

	function recordingEventFromHit(hit: EventPreviewHit): RecordingEvent {
		return {
			id: hit.eventId,
			workflow: hit.workflow,
			source_id: hit.sourceId,
			revision: hit.revision,
			source: hit.origin,
			kind: hit.eventType,
			start_time_ms: hit.startMs,
			end_time_ms: hit.endMs,
			confidence: hit.confidence,
			bbox: hit.bbox,
			bbox_attachment_id: hit.bboxAttachmentId,
			zone: hit.zone,
			text: hit.text,
			thumbnail_url: null,
			attachments: hit.attachments,
			canonical_attachment_id: hit.canonicalAttachment?.id ?? null,
			icon_key: hit.iconKey,
			rejected_icon_key: hit.rejectedIconKey,
			image_availability: hit.imageAvailability
		};
	}

	function withWorkflow(event: RecordingEvent): RecordingEvent {
		return {
			...event,
			workflow: workflowIdentity
				? (workflow.stateFor({ sourceId: event.source_id ?? cameraId, eventId: event.id }) ??
					event.workflow)
				: undefined
		};
	}

	async function openWorkflowDetail(event: RecordingEvent): Promise<void> {
		selectedWorkflowEvent = event;
		if (!workflowIdentity) return;
		const target = { sourceId: event.source_id ?? cameraId, eventId: event.id };
		try {
			await workflow.load([target], true);
		} catch (cause) {
			workflow.error =
				cause instanceof Error ? cause.message : 'Event review state could not be loaded.';
		}
	}

	async function resolveExportSeedEvent(
		eventId: string,
		sourceId: string,
		timestampMs: number
	): Promise<RecordingEvent | null> {
		const startMs = timestampMs - 5 * 60_000;
		const endMs = timestampMs + 5 * 60_000;
		const pages = await Promise.all(
			(['main', 'sub'] as const).map((streamId) =>
				controlClient
					.searchEventMetadata({
						eventIds: [eventId],
						workflow: eventWorkflowAvailable ? {} : undefined,
						sourceIds: [sourceId],
						streamId,
						startMs,
						endMs,
						pageSize: 1
					})
					.catch(() => null)
			)
		);
		const hit = pages
			.flatMap((result) => result?.hits ?? [])
			.filter((candidate) => candidate.eventId === eventId && candidate.sourceId === sourceId)
			.toSorted((left, right) => right.revision - left.revision)[0];
		return hit ? recordingEventFromHit(hit) : null;
	}

	function attachKeyFramePreview(playback: StoredMediaPlayback): void {
		keyFrameUnsubscribe?.();
		keyFrameUnsubscribe = playback.onKeyFrame((preview) => {
			void renderStoredKeyFrame(preview);
		});
	}

	async function renderStoredKeyFrame(preview: StoredMediaKeyFramePreview): Promise<void> {
		if (preview.storedMediaId !== storedPlayback?.id) return;
		const version = ++previewVersion;
		const cacheKey = `${cameraId}:${stream}:${preview.timestampMs}:${preview.codec}:${preview.width}x${preview.height}`;
		const cachedBitmap = scrubBitmapCache.get(cacheKey);
		if (cachedBitmap) {
			scrubBitmapCache.delete(cacheKey);
			scrubBitmapCache.set(cacheKey, cachedBitmap);
			stillPreviewBitmap = cachedBitmap;
			stillPreviewUrl = null;
			emitTimelinePerformanceEvent('ScrubPreviewRendered', {
				sourceId: cameraId,
				cursorId: preview.storedMediaId,
				generation: String(preview.generation),
				cache: 'memory'
			});
			return;
		}
		const cachedUrl = keyframePreviewCache.get(cacheKey);
		if (cachedUrl) {
			keyframePreviewCache.delete(cacheKey);
			keyframePreviewCache.set(cacheKey, cachedUrl);
			stillPreviewBitmap = null;
			stillPreviewUrl = cachedUrl;
			emitTimelinePerformanceEvent('ScrubPreviewRendered', {
				sourceId: cameraId,
				cursorId: preview.storedMediaId,
				generation: String(preview.generation),
				cache: 'memory'
			});
			return;
		}
		try {
			if (typeof createImageBitmap !== 'undefined') {
				const bitmap = await decodeEventKeyframeBitmap(preview);
				if (version !== previewVersion || preview.storedMediaId !== storedPlayback?.id) {
					bitmap.close();
					return;
				}
				const previous = scrubBitmapCache.get(cacheKey);
				if (previous && previous !== bitmap && previous !== stillPreviewBitmap) previous.close();
				scrubBitmapCache.delete(cacheKey);
				scrubBitmapCache.set(cacheKey, bitmap);
				while (scrubBitmapCache.size > MAX_SCRUB_PREVIEW_CACHE) {
					const oldest = scrubBitmapCache.entries().next().value as
						[string, ImageBitmap] | undefined;
					if (!oldest) break;
					scrubBitmapCache.delete(oldest[0]);
					if (oldest[1] !== stillPreviewBitmap) oldest[1].close();
				}
				stillPreviewBitmap = bitmap;
				stillPreviewUrl = null;
				if (
					scrubInFlightTarget &&
					scrubInFlightTarget.cameraId === cameraId &&
					scrubInFlightTarget.stream === stream &&
					scrubInFlightTarget.requestedMs >= preview.timestampMs
				) {
					rememberScrubInterval(
						cameraId,
						stream,
						preview.timestampMs,
						scrubInFlightTarget.requestedMs,
						cacheKey
					);
				}
			} else {
				const url = await decodeEventKeyframePreview(preview);
				if (version !== previewVersion || preview.storedMediaId !== storedPlayback?.id) {
					URL.revokeObjectURL(url);
					return;
				}
				keyframePreviewCache.set(cacheKey, url);
				while (keyframePreviewCache.size > MAX_SCRUB_PREVIEW_CACHE) {
					const oldest = keyframePreviewCache.entries().next().value as
						[string, string] | undefined;
					if (!oldest) break;
					keyframePreviewCache.delete(oldest[0]);
					URL.revokeObjectURL(oldest[1]);
				}
				stillPreviewBitmap = null;
				stillPreviewUrl = url;
			}
			emitTimelinePerformanceEvent('ScrubPreviewRendered', {
				sourceId: cameraId,
				cursorId: preview.storedMediaId,
				generation: String(preview.generation),
				cache: 'decoder'
			});
		} catch {
			if (version === previewVersion) {
				stillPreviewBitmap = null;
				stillPreviewUrl = null;
				const playback = storedPlayback;
				if (scrubbing && playback?.id === preview.storedMediaId) {
					scrubUsesFragmentFallback = true;
					await playback.commitPlayback(false, 1).catch(() => undefined);
					playbackUrl = playback.url;
					playbackAnchorMs = playback.anchorTimeMs;
					pendingSeekSeconds = playback.initialOffsetSeconds;
				}
			}
		}
	}

	function queueTimelineScrub(timestampMs: number): Promise<void> {
		scrubTargetMs = timestampMs;
		playheadMs = timestampMs;
		showNearestCachedPreview(timestampMs);
		const version = scrubVersion;
		if (scrubPump?.version === version) return scrubPump.done;
		const previous = scrubPump;
		const drain = previous
			? previous.done.then(() => drainTimelineScrub(version))
			: drainTimelineScrub(version);
		const done = drain
			.catch((cause) => {
				if (version !== scrubVersion) return;
				clearColdSeek();
				playerError = storedPlaybackError(cause);
			})
			.finally(() => {
				if (scrubPump?.version !== version) return;
				scrubPump = null;
				if (version === scrubVersion && scrubTargetMs !== null)
					void queueTimelineScrub(scrubTargetMs);
			});
		scrubPump = { version, done };
		return done;
	}

	function rememberScrubInterval(
		sourceId: string,
		streamId: string,
		startMs: number,
		endMs: number,
		cacheKey: string
	): void {
		const bucketKey = `${sourceId}:${streamId}`;
		const entries = scrubIntervalCache.get(bucketKey) ?? [];
		const existing = entries.find((entry) => entry.cacheKey === cacheKey);
		if (existing) {
			existing.startMs = Math.min(existing.startMs, startMs);
			existing.endMs = Math.max(existing.endMs, endMs);
		} else {
			entries.push({ startMs, endMs, cacheKey });
			while (entries.length > MAX_SCRUB_PREVIEW_CACHE) entries.shift();
		}
		scrubIntervalCache.set(bucketKey, entries);
	}

	function lookupCachedScrubBitmap(
		sourceId: string,
		streamId: string,
		requestedMs: number
	): ImageBitmap | null {
		const entries = scrubIntervalCache.get(`${sourceId}:${streamId}`);
		if (!entries) return null;
		for (let index = entries.length - 1; index >= 0; index -= 1) {
			const entry = entries[index]!;
			if (requestedMs < entry.startMs || requestedMs > entry.endMs) continue;
			const bitmap = scrubBitmapCache.get(entry.cacheKey);
			if (!bitmap) {
				entries.splice(index, 1);
				continue;
			}
			scrubBitmapCache.delete(entry.cacheKey);
			scrubBitmapCache.set(entry.cacheKey, bitmap);
			return bitmap;
		}
		return null;
	}

	async function drainTimelineScrub(version: number): Promise<void> {
		while (scrubTargetMs !== null && version === scrubVersion) {
			const timestampMs = scrubTargetMs;
			scrubTargetMs = null;
			const target = recordingTarget(orderedSegments, timestampMs);
			if (!target) return;
			const requestedTimestampMs = target.segment.start_time_ms + target.offsetSeconds * 1_000;
			if (!scrubUsesFragmentFallback) {
				const cachedBitmap = lookupCachedScrubBitmap(
					cameraId,
					target.segment.stream,
					requestedTimestampMs
				);
				if (cachedBitmap) {
					previewVersion += 1;
					stillPreviewBitmap = cachedBitmap;
					stillPreviewUrl = null;
					lastScrubbedTargetMs = null;
					scrubHitClientCache = true;
					emitTimelinePerformanceEvent('ScrubPreviewRendered', {
						sourceId: cameraId,
						cursorId: storedPlayback?.id ?? 'cached',
						generation: 'cached',
						cache: 'memory'
					});
					continue;
				}
			}
			const playback = await ensureScrubPlayback(target.segment, requestedTimestampMs, version);
			if (!playback || version !== scrubVersion) return;
			if (scrubTargetMs !== null) continue;
			scrubHitClientCache = false;
			scrubInFlightTarget = {
				cameraId,
				stream: target.segment.stream,
				requestedMs: requestedTimestampMs
			};
			await playback.seek(requestedTimestampMs);
			if (version !== scrubVersion) return;
			lastScrubbedTargetMs = requestedTimestampMs;
			if (scrubUsesFragmentFallback) {
				playbackUrl = playback.url;
				playbackAnchorMs = playback.anchorTimeMs;
				pendingSeekSeconds = playback.initialOffsetSeconds;
			}
		}
	}

	async function ensureScrubPlayback(
		segment: RecordingSegment,
		timestampMs: number,
		version: number
	): Promise<StoredMediaPlayback | null> {
		rememberPlaybackTarget(segment, (timestampMs - segment.start_time_ms) / 1_000, scrubPlayIntent);
		const current = storedPlayback;
		const desiredStreamId = requestedOpenStreamId(segment.stream);
		if (
			current &&
			selected?.date === segment.date &&
			current.sourceId === cameraId &&
			current.streamId === desiredStreamId
		) {
			if (scrubUsesFragmentFallback) await current.commitPlayback(false, 1);
			else await current.enterScrub();
			if (version !== scrubVersion || current !== storedPlayback) return null;
			selected = segment;
			observePlaybackStartup(current, playbackVersion, segment, timestampMs, false);
			return current;
		}
		const playbackGeneration = prepareScrubPlaybackOpen();
		const previous = storedPlayback;
		previous?.setPlaying(false);
		scrubOpenController?.abort();
		const openController = new AbortController();
		scrubOpenController = openController;
		const ownsOpen = () =>
			!openController.signal.aborted &&
			version === scrubVersion &&
			playbackGeneration === playbackVersion;
		let playback: StoredMediaPlayback;
		try {
			playback = await controlClient.openStoredMedia({
				sourceId: cameraId,
				streamId: requestedOpenStreamId(segment.stream),
				timestampMs,
				endTimeMs: dayEndMs,
				playing: false,
				playbackRate: 1,
				mode: scrubUsesFragmentFallback ? 'playback' : 'scrub',
				signal: openController.signal
			});
		} catch (cause) {
			if (!ownsOpen()) return null;
			throw cause;
		} finally {
			if (scrubOpenController === openController) scrubOpenController = null;
		}
		if (!ownsOpen()) {
			await playback.close().catch(() => undefined);
			return null;
		}
		storedPlayback = playback;
		selected = segment;
		playbackUrl = playback.url;
		playbackAnchorMs = playback.anchorTimeMs;
		pendingSeekSeconds = playback.initialOffsetSeconds;
		attachKeyFramePreview(playback);
		observePlaybackStartup(playback, playbackGeneration, segment, timestampMs, false);
		if (previous && previous !== playback) await previous.close().catch(() => undefined);
		return playback;
	}

	function prepareScrubPlaybackOpen(): number {
		playbackOpenController?.abort();
		playbackOpenController = null;
		clearPlaybackStartupTimer();
		playerError = null;
		playbackStartupPhase = 'opening';
		playbackContentType = null;
		return ++playbackVersion;
	}

	function beginTimelineScrub(timestampMs: number): void {
		cancelFrameResume();
		scrubVersion += 1;
		lastScrubbedTargetMs = null;
		scrubHitClientCache = false;
		scrubOpenController?.abort();
		clearPlaybackStartupTimer();
		scrubPlayIntent = playbackIntent();
		scrubbing = true;
		playing = false;
		pauseVideoForTransition();
		void queueTimelineScrub(timestampMs);
	}

	function moveTimelineScrub(timestampMs: number): void {
		void queueTimelineScrub(timestampMs);
	}

	async function finishTimelineScrub(timestampMs: number): Promise<void> {
		const version = scrubVersion;
		while (scrubPump && version === scrubVersion) {
			await scrubPump.done;
		}
		if (version !== scrubVersion) return;
		const target = recordingTarget(orderedSegments, timestampMs);
		const requestedTimestampMs = target
			? target.segment.start_time_ms + target.offsetSeconds * 1_000
			: timestampMs;
		const alreadyScrubbed =
			scrubTargetMs === null &&
			!scrubHitClientCache &&
			lastScrubbedTargetMs !== null &&
			Math.abs(lastScrubbedTargetMs - requestedTimestampMs) < 1;
		if (!alreadyScrubbed && target && (storedPlayback !== null || playerError === null)) {
			scrubTargetMs = null;
			scrubHitClientCache = false;
			try {
				const synced = await ensureScrubPlayback(target.segment, requestedTimestampMs, version);
				if (!synced || version !== scrubVersion) {
					if (version === scrubVersion) scrubbing = false;
					return;
				}
				await synced.seek(requestedTimestampMs);
				if (version !== scrubVersion) return;
				lastScrubbedTargetMs = requestedTimestampMs;
			} catch (cause) {
				if (version === scrubVersion) {
					clearColdSeek();
					playerError = storedPlaybackError(cause);
					scrubbing = false;
				}
				return;
			}
		}
		const playback = storedPlayback;
		if (!playback) {
			scrubbing = false;
			return;
		}
		try {
			await playback.commitPlayback(scrubPlayIntent, playbackRate);
		} catch (cause) {
			if (version === scrubVersion) {
				clearColdSeek();
				if (playback === storedPlayback) {
					playerError = storedPlaybackError(cause);
				}
				scrubbing = false;
			}
			return;
		}
		if (version !== scrubVersion || playback !== storedPlayback) return;
		playbackUrl = playback.url;
		playbackAnchorMs = playback.anchorTimeMs;
		pendingSeekSeconds = playback.initialOffsetSeconds;
		pendingPlay = scrubPlayIntent;
		playing = scrubPlayIntent;
		scrubbing = false;
		lastScrubbedTargetMs = null;
		scrubHitClientCache = false;
		if (selected) observePlaybackStartup(playback, playbackVersion, selected, timestampMs);
		await tick();
		applyPendingSeek();
	}

	function cancelTimelineScrub(): void {
		scrubVersion += 1;
		scrubOpenController?.abort();
		scrubOpenController = null;
		scrubTargetMs = null;
		lastScrubbedTargetMs = null;
		scrubHitClientCache = false;
		scrubbing = false;
		playing = scrubPlayIntent;
		if (storedPlayback && selected) {
			observePlaybackStartup(
				storedPlayback,
				playbackVersion,
				selected,
				playheadMs ?? selected.start_time_ms
			);
		}
		void storedPlayback?.commitPlayback(scrubPlayIntent, playbackRate);
		if (scrubPlayIntent) void startReplay();
	}

	async function previewEvent(event: RecordingEvent): Promise<void> {
		const version = ++previewVersion;
		previewController?.abort();
		if (event.operational) {
			selectedOperationalEventId = event.id;
			stillPreviewUrl = null;
			return;
		}
		selectedOperationalEventId = null;
		if (workflowIdentity || bookmarksAvailable) void openWorkflowDetail(event);
		stillPreviewUrl = event.thumbnail_url;
		if (event.thumbnail_url) {
			return;
		}
		if (!eventSearchAvailable || !cameraId) return;

		const controller = new AbortController();
		previewController = controller;
		try {
			const page = await controlClient.searchEventPreviews({
				sourceId: event.source_id ?? cameraId,
				streamId: stream,
				eventType: event.kind,
				startMs: event.start_time_ms - 60_000,
				endMs: (event.end_time_ms ?? event.start_time_ms) + 60_000,
				signal: controller.signal
			});
			const hit = page.hits.find((candidate) => candidate.eventId === event.id);
			const keyframe = hit?.keyframes
				.filter((candidate) => candidate.byteLength <= 4 * 1_048_576)
				.toSorted(
					(left, right) =>
						Math.abs(left.eventTimeMs - event.start_time_ms) -
						Math.abs(right.eventTimeMs - event.start_time_ms)
				)[0];
			if (!keyframe || version !== previewVersion) return;
			const cacheKey = `${keyframe.sourceId}:${keyframe.streamId}:${keyframe.recordingId}:${keyframe.fragmentSequence}`;
			const cached = keyframePreviewCache.get(cacheKey);
			if (cached) {
				keyframePreviewCache.delete(cacheKey);
				keyframePreviewCache.set(cacheKey, cached);
				stillPreviewUrl = cached;
				return;
			}
			const media = await controlClient.fetchEventPreviewKeyframe(keyframe, controller.signal);
			const url = await decodeEventKeyframePreview(media);
			if (version !== previewVersion || controller.signal.aborted) {
				URL.revokeObjectURL(url);
				return;
			}
			keyframePreviewCache.set(cacheKey, url);
			while (keyframePreviewCache.size > 32) {
				const oldest = keyframePreviewCache.entries().next().value as [string, string] | undefined;
				if (!oldest) break;
				keyframePreviewCache.delete(oldest[0]);
				URL.revokeObjectURL(oldest[1]);
			}
			stillPreviewUrl = url;
		} catch {
			if (version === previewVersion && !controller.signal.aborted) stillPreviewUrl = null;
		}
	}

	function clearStillPreview(): void {
		if (scrubbing && !scrubUsesFragmentFallback) return;
		if (storedPlayback) {
			emitTimelinePerformanceEvent('ReplayFirstFrame', {
				sourceId: cameraId,
				cursorId: storedPlayback.id,
				durationMs:
					coldSeekStartedAt > 0 ? Math.max(0, performance.now() - coldSeekStartedAt) : undefined
			});
		}
		previewVersion += 1;
		previewController?.abort();
		previewController = null;
		stillPreviewBitmap = null;
		stillPreviewUrl = null;
		clearColdSeek();
		releaseSecondaryLoads();
	}

	function videoHasDecodedFrame(): boolean {
		return (
			playbackSourceCommitVersion === null &&
			storedPlayback !== null &&
			storedPlayback.sourceId === cameraId &&
			playbackUrl !== null &&
			video !== null &&
			video.currentSrc === playbackUrl &&
			video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA &&
			video.videoWidth > 0 &&
			video.videoHeight > 0
		);
	}

	function handlePlayerLoadedData(): void {
		if (
			playbackSourceCommitVersion === playbackVersion ||
			storedPlayback === null ||
			storedPlayback.sourceId !== cameraId
		) {
			return;
		}
		clearPlaybackStartupTimer();
		playbackStartupPhase = 'first-frame';
		playerError = null;
		if (pendingSeekSeconds !== null) applyPendingSeek();
		const shouldAnimate = cameraSwitchPending;
		clearStillPreview();
		if (!shouldAnimate) return;
		cameraSwitchPending = false;
		clearCameraSwitchFrame();
		cameraSwitchAnimating = true;
		if (cameraSwitchTimer !== null) window.clearTimeout(cameraSwitchTimer);
		const version = cameraSwitchVersion;
		cameraSwitchTimer = window.setTimeout(() => {
			cameraSwitchTimer = null;
			if (version === cameraSwitchVersion) cameraSwitchAnimating = false;
		}, cameraSwitchDurationMs);
	}

	function clearColdSeek(): void {
		coldSeekTimestampMs = null;
		coldSeekElapsedMs = 0;
		coldSeekStartedAt = 0;
	}

	function clearPlaybackStartupTimer(): void {
		if (playbackStartupTimer === null) return;
		clearTimeout(playbackStartupTimer);
		playbackStartupTimer = null;
	}

	function detachPlaybackObservers(): void {
		playbackAudioUnsubscribe?.();
		playbackAudioUnsubscribe = null;
		playbackArchiveUnsubscribe?.();
		playbackArchiveUnsubscribe = null;
		archivePlayback = false;
		playbackErrorUnsubscribe?.();
		playbackErrorUnsubscribe = null;
		playbackStartupUnsubscribe?.();
		playbackStartupUnsubscribe = null;
		playbackFrameClockUnsubscribe?.();
		playbackFrameClockUnsubscribe = null;
	}

	function alignVideoToBufferedStart(): void {
		if (playbackStartupPhase === 'first-frame') return;
		if (videoHasDecodedFrame()) {
			handlePlayerLoadedData();
			return;
		}
		if (!video || !selected || video.getAttribute('src') !== playbackUrl) return;
		if (video.readyState < HTMLMediaElement.HAVE_METADATA || video.buffered.length === 0) return;
		const bufferedStart = video.buffered.start(0);
		if (video.currentTime < bufferedStart - 0.001) {
			video.currentTime = bufferedStart;
		}
	}

	function observePlaybackStartup(
		playback: StoredMediaPlayback,
		version: number,
		segment: RecordingSegment,
		timestampMs: number,
		startupDeadline = true
	): void {
		clearPlaybackStartupTimer();
		detachPlaybackObservers();
		playbackAudioUnsubscribe = playback.onRecordedAudio((timing) => {
			if (version === playbackVersion && playback === storedPlayback) recordedAudio = timing;
		});
		playbackArchiveUnsubscribe = playback.onArchive((archive) => {
			if (playback === storedPlayback) archivePlayback = archive;
		});
		playbackErrorUnsubscribe = playback.onError((message) => {
			if (version !== playbackVersion || playback !== storedPlayback) return;
			void handlePlaybackFailure(
				message,
				version,
				selected ?? segment,
				playheadMs ?? timestampMs,
				playbackIntent()
			);
		});
		playbackFrameClockUnsubscribe =
			playback.onFrameClockUpdate?.(() => {
				if (version === playbackVersion && playback === storedPlayback) {
					if (pendingSeekSeconds !== null) applyPendingSeek();
					alignVideoToBufferedStart();
					bridgeBufferedGap();
				}
			}) ?? null;
		playbackStartupUnsubscribe = playback.onStartup((event) => {
			if (version !== playbackVersion || playback !== storedPlayback) return;
			playbackStartupPhase = event.phase;
			playbackContentType = event.contentType;
			if (event.phase === 'first-fragment') alignVideoToBufferedStart();
			if (startupDeadline) armPlaybackStartupDeadline(version, segment, timestampMs, event.phase);
		});
	}

	function armPlaybackStartupDeadline(
		version: number,
		segment: RecordingSegment,
		timestampMs: number,
		phase: StoredMediaStartupPhase
	): void {
		clearPlaybackStartupTimer();
		const expected =
			phase === 'metadata'
				? 'recording initialization'
				: phase === 'initialization'
					? 'first media fragment'
					: 'first decoded frame';
		const timeoutMs = phase === 'first-fragment' ? 5_000 : startupPhaseTimeoutMs;
		playbackStartupTimer = setTimeout(() => {
			playbackStartupTimer = null;
			if (version !== playbackVersion || playbackStartupPhase === 'first-frame') return;
			if (videoHasDecodedFrame()) {
				handlePlayerLoadedData();
				return;
			}
			void handlePlaybackFailure(
				`No ${expected} arrived within ${timeoutMs / 1_000} seconds.`,
				version,
				selected ?? segment,
				playheadMs ?? timestampMs,
				playbackIntent()
			);
		}, timeoutMs);
	}

	async function handlePlaybackFailure(
		message: string,
		version: number,
		failedSegment: RecordingSegment,
		timestampMs: number,
		play: boolean
	): Promise<void> {
		if (version !== playbackVersion || playbackFailureHandling) return;
		playbackFailureHandling = true;
		clearPlaybackStartupTimer();
		clearColdSeek();
		const fallbackStream = fallbackStreams.find((candidate) => candidate !== failedSegment.stream);
		if (!fallbackAttempted && fallbackStream) {
			const candidates = allSegments
				.filter((segment) => segment.stream === fallbackStream)
				.toSorted((left, right) => left.start_time_ms - right.start_time_ms);
			const target = recordingTarget(candidates, timestampMs);
			if (
				target &&
				(routeContext?.timestampMs == null ||
					(timestampMs >= target.segment.start_time_ms && timestampMs < target.segment.end_time_ms))
			) {
				fallbackAttempted = true;
				selectedFallbackStream = fallbackStream;
				selectedPlaybackVariant = fallbackStream;
				stream = fallbackStream;
				playerError = null;
				playbackNotice = null;
				playbackFailureHandling = false;
				await selectSegment(target.segment, target.offsetSeconds, play);
				updateUrl();
				return;
			}
		}
		if (videoHasDecodedFrame()) {
			handlePlayerLoadedData();
			playbackFailureHandling = false;
			return;
		}
		cameraSwitchPending = false;
		cameraSwitchAnimating = false;
		clearCameraSwitchFrame();
		playbackNotice = null;
		if (storedPlayback !== null && storedPlayback.sourceId !== cameraId) {
			selected = null;
			playheadMs = timestampMs;
			playing = false;
			pendingPlay = false;
			shuttleDirection = 0;
			playbackStartupPhase = 'idle';
			await closeStoredPlayback();
			if (version !== playbackVersion) {
				playbackFailureHandling = false;
				return;
			}
		} else {
			pauseFailedPlaybackSource();
		}
		playerError = terminalPlaybackFailure(message, failedSegment.stream);
		releaseSecondaryLoads();
		playbackFailureHandling = false;
	}

	function safePlaybackFailure(message: string, failedStream: RecordedStreamId): string {
		const audioFailure = recordedAudioFailure(message);
		if (audioFailure) return audioFailure;
		if (message.startsWith('Browser does not support ')) return message;
		if (message.startsWith('No ')) return message;
		if (message.includes('timed out')) {
			return `${streamLabel(failedStream)} playback did not open within 4 seconds.`;
		}
		return `${streamLabel(failedStream)} playback failed before its first frame.`;
	}

	function terminalPlaybackFailure(message: string, failedStream: RecordedStreamId): string {
		const detail = safePlaybackFailure(message, failedStream);
		const fallbackDetail = fallbackAttempted ? ' The compatible fallback also failed.' : '';
		if (recordedAudioFailure(message)) {
			return `${detail}${fallbackDetail} Retry the recording or review saved timing in Camera / Audio.`;
		}
		return `${detail}${fallbackDetail} Retry the recording or configure an H.264 recording profile.`;
	}

	function recordedAudioFailure(message: string): string | null {
		if (
			message ===
			'Recorded audio correction requires compatible continuous AAC media within the supported limits.'
		) {
			return message;
		}
		return null;
	}

	function deferSecondaryLoads(): void {
		secondaryLoadsReady = false;
		scheduleSecondaryLoads();
	}

	function scheduleSecondaryLoads(): void {
		if (secondaryLoadsReady) return;
		if (secondaryLoadsTimer !== null) window.clearTimeout(secondaryLoadsTimer);
		secondaryLoadsTimer = window.setTimeout(releaseSecondaryLoads, 200);
	}

	function releaseSecondaryLoads(): void {
		if (secondaryLoadsTimer !== null) window.clearTimeout(secondaryLoadsTimer);
		secondaryLoadsTimer = null;
		if (secondaryLoadsReady) return;
		secondaryLoadsReady = true;
		if (mode === 'timeline' && latestTimelineViewport) {
			void loadTimelineViewport(latestTimelineViewport);
		}
	}

	function cameraDirection(nextCameraId: string): -1 | 1 {
		const currentIndex = cameras.findIndex((camera) => camera.id === cameraId);
		const nextIndex = cameras.findIndex((camera) => camera.id === nextCameraId);
		return currentIndex >= 0 && nextIndex < currentIndex ? -1 : 1;
	}

	function beginCameraSwitch(direction: -1 | 1): void {
		cameraSwitchDirection = direction;
		cameraSwitchPending = true;
		cameraSwitchAnimating = false;
		cameraSwitchVersion += 1;
		if (cameraSwitchTimer !== null) window.clearTimeout(cameraSwitchTimer);
		cameraSwitchTimer = null;
		if (!cameraSwitchFrameUrl && video) {
			void captureCameraSwitchFrame(video, cameraSwitchVersion);
		}
	}

	async function captureCameraSwitchFrame(
		element: HTMLVideoElement,
		version: number
	): Promise<void> {
		if (element.videoWidth <= 0 || element.videoHeight <= 0) return;
		const scale = Math.min(1, 960 / Math.max(element.videoWidth, element.videoHeight));
		const canvas = document.createElement('canvas');
		canvas.width = Math.max(1, Math.round(element.videoWidth * scale));
		canvas.height = Math.max(1, Math.round(element.videoHeight * scale));
		const context = canvas.getContext('2d');
		if (!context) return;
		context.drawImage(element, 0, 0, canvas.width, canvas.height);
		const blob = await new Promise<Blob | null>((resolve) =>
			canvas.toBlob(resolve, 'image/jpeg', 0.82)
		);
		if (!blob || version !== cameraSwitchVersion || !cameraSwitchPending) return;
		const url = URL.createObjectURL(blob);
		if (cameraSwitchFrameUrl) URL.revokeObjectURL(cameraSwitchFrameUrl);
		cameraSwitchFrameUrl = url;
	}

	function clearCameraSwitchFrame(): void {
		if (!cameraSwitchFrameUrl) return;
		URL.revokeObjectURL(cameraSwitchFrameUrl);
		cameraSwitchFrameUrl = null;
	}

	function selectCamera(
		nextCameraId: string,
		direction: -1 | 1,
		timestampMs = playheadMs ?? undefined
	): void {
		if (nextCameraId === cameraId) return;
		selectedWorkflowEvent = null;
		const play = mode === 'timeline' ? playbackIntent() : false;
		exportSeedEvent = null;
		exportRangeStartMs = null;
		exportRangeEndMs = null;
		if (mode !== 'timeline') {
			cameraSwitchVersion += 1;
			void selectSegment(null);
		} else beginCameraSwitch(direction);
		timelineRepository.deactivate();
		cancelFrameResume();
		coverageTopUpController?.abort();
		coverageTopUpVersion += 1;
		availabilityRanges = null;
		availabilityRangesCameraId = '';
		cameraId = nextCameraId;
		void loadRecordings(selectedDate || undefined, timestampMs, play, null, {
			exactMoment: timestampMs !== undefined
		}).then(scheduleRecordingDateDiscovery);
	}

	function openTimestamp(timestampMs: number): void {
		mode = 'timeline';
		seekToTimestamp(timestampMs, playbackIntent());
		updateUrl();
	}

	function selectSwimlane(nextCameraId: string, timestampMs: number): void {
		mode = 'timeline';
		if (nextCameraId !== cameraId) {
			selectCamera(nextCameraId, cameraDirection(nextCameraId), timestampMs);
			return;
		}
		void loadRecordings(selectedDate || undefined, timestampMs, playbackIntent()).then(
			scheduleRecordingDateDiscovery
		);
	}

	function switchMode(nextMode: KeepMode): void {
		if (nextMode === mode) return;
		cancelFrameResume();
		const scrubTarget =
			nextMode !== 'timeline' && scrubbing && playheadMs !== null
				? recordingTarget(orderedSegments, playheadMs)
				: null;
		if (nextMode !== 'timeline') {
			shuttleDirection = 0;
			scrubVersion += 1;
			scrubTargetMs = null;
			scrubbing = false;
			scrubPlayIntent = false;
			targetLoadVersion += 1;
			targetLoadController?.abort();
			clearColdSeek();
		}
		mode = nextMode;
		const recoveringPlayback =
			interruptedPlayback?.version === playbackVersion && interruptedPlayback.camera === cameraId;
		if (scrubTarget) {
			void selectSegment(scrubTarget.segment, scrubTarget.offsetSeconds);
		} else if (recoveringPlayback) {
			if (nextMode === 'timeline') void resumeStoredPlayback();
		} else if (
			nextMode !== 'timeline' ||
			(nextMode === 'timeline' && selected && !storedPlayback)
		) {
			const target = retryPlaybackTarget;
			if (target?.cameraId === cameraId && target.segment.date === selectedDate) {
				const offset =
					selected?.url === target.segment.url && playheadMs !== null
						? (playheadMs - target.segment.start_time_ms) / 1000
						: target.offsetSeconds;
				void selectSegment(target.segment, offset);
			} else void selectSegment(null);
		}
		updateUrl();
	}

	function modeLabel(value: KeepMode): string {
		return value.charAt(0).toUpperCase() + value.slice(1);
	}

	function changeDate(date: string) {
		if (!date || date === selectedDate) return;
		let timestampMs: number | undefined;
		if (playheadMs !== null) {
			const parts = civilPartsAt(playheadMs, activeTimeZone);
			const resolved = civilTimeToUtcMs(
				date,
				{
					hour: parts.hour,
					minute: parts.minute,
					second: parts.second,
					millisecond: Math.floor(((playheadMs % 1_000) + 1_000) % 1_000)
				},
				activeTimeZone
			);
			if (resolved.ok) {
				timestampMs = resolved.utcMs;
			} else {
				const nextBounds = civilDayBounds(date, activeTimeZone);
				const prevElapsed = Math.max(0, playheadMs - dayStartMs);
				timestampMs = Math.min(nextBounds.endMs - 1, nextBounds.startMs + prevElapsed);
			}
		}
		latestTimelineViewport = null;
		void loadRecordings(date, timestampMs, playbackIntent(), null, {
			exactMoment: timestampMs !== undefined
		});
	}

	function changeRecordedQuality(next: RecordedQualityPreference): void {
		const selection = chooseRecordedStream(allSegments, null, next);
		if (selection.selectedStream === null) {
			playerError = unsupportedRecordedPlaybackMessage(selection);
			return;
		}
		if ((next === 'main' || next === 'sub') && selection.selectedStream !== next) {
			playerError = null;
			if (!selection.rejectedStreams.some((candidate) => candidate.stream === next)) {
				playbackNotice = null;
			}
			return;
		}
		playbackPreferences = withRecordedPreference(playbackPreferences, cameraId, next);
		savePlaybackPreferences(window.localStorage, playbackPreferences);
		const desiredStreamId = requestedOpenStreamId(selection.selectedStream);
		if (
			selection.selectedStream === stream &&
			selected !== null &&
			storedPlayback?.streamId === desiredStreamId
		) {
			return;
		}
		const targetTimestampMs = playheadMs;
		stream = selection.selectedStream;
		const candidates = allSegments
			.filter((segment) => segment.stream === stream)
			.toSorted((left, right) => left.start_time_ms - right.start_time_ms);
		const target =
			targetTimestampMs === null ? null : recordingTarget(candidates, targetTimestampMs);
		void selectSegment(
			target?.segment ?? candidates.at(-1) ?? null,
			target?.offsetSeconds ?? 0,
			playbackIntent()
		);
		updateUrl();
	}

	function handleRecordedQualityChange(event: Event): void {
		const target = event.currentTarget;
		if (!(target instanceof HTMLSelectElement)) return;
		const option = effectiveQualityOptions.find((candidate) => candidate.value === target.value);
		if (option) changeRecordedQuality(option.value);
		target.value = displayedQualityPreference;
	}

	function handlePlayerError(event: Event) {
		if (scrubbing && !scrubUsesFragmentFallback) return;
		const media = event.currentTarget;
		const segment = selected;
		if (!(media instanceof HTMLVideoElement) || !segment) return;
		const message = media.error?.message || 'The browser rejected stored playback.';
		void handlePlaybackFailure(
			message,
			playbackVersion,
			segment,
			playheadMs ?? segment.start_time_ms,
			pendingPlay || playing
		);
	}

	function recordingSegment(
		streamId: 'main' | 'sub',
		date: string,
		startTimeMs: number,
		endTimeMs: number
	): RecordingSegment {
		return {
			stream: streamId,
			date,
			hour: new Date(startTimeMs).toISOString().slice(11, 13),
			filename: `${startTimeMs}-${endTimeMs}.mp4`,
			url: `stored:${cameraId}:${streamId}:${startTimeMs}:${endTimeMs}`,
			start_time_ms: startTimeMs,
			end_time_ms: endTimeMs,
			duration_ms: endTimeMs - startTimeMs
		};
	}

	const SYNTHETIC_STORED_RANGE_URL = /^stored:(.+):(main|sub):(\d+):(\d+)$/;

	function mergeRecordingSegments(candidates: readonly RecordingSegment[]): RecordingSegment[] {
		if (candidates.length <= 1) return [...candidates];
		const byStream = new Map<'main' | 'sub', RecordingSegment[]>();
		for (const segment of candidates) {
			const list = byStream.get(segment.stream);
			if (list) list.push(segment);
			else byStream.set(segment.stream, [segment]);
		}
		const merged: RecordingSegment[] = [];
		for (const [streamId, list] of byStream) {
			const sorted = list.toSorted(
				(left, right) =>
					left.start_time_ms - right.start_time_ms || left.end_time_ms - right.end_time_ms
			);
			for (const candidate of sorted) {
				const previous = merged.at(-1);
				if (!previous || previous.stream !== streamId) {
					merged.push(candidate);
					continue;
				}
				if (
					candidate.start_time_ms === previous.start_time_ms &&
					candidate.end_time_ms === previous.end_time_ms
				) {
					merged[merged.length - 1] = candidate;
					continue;
				}
				const overlapping = candidate.start_time_ms < previous.end_time_ms;
				const touchingSynthetic =
					candidate.start_time_ms === previous.end_time_ms &&
					SYNTHETIC_STORED_RANGE_URL.test(previous.url) &&
					SYNTHETIC_STORED_RANGE_URL.test(candidate.url);
				if (!overlapping && !touchingSynthetic) {
					merged.push(candidate);
					continue;
				}
				const startTimeMs = Math.min(previous.start_time_ms, candidate.start_time_ms);
				const endTimeMs = Math.max(previous.end_time_ms, candidate.end_time_ms);
				const sourceMatch =
					SYNTHETIC_STORED_RANGE_URL.exec(candidate.url) ??
					SYNTHETIC_STORED_RANGE_URL.exec(previous.url);
				const sourceId = sourceMatch?.[1] || cameraId;
				const date = selectedDate || candidate.date || previous.date;
				merged[merged.length - 1] = {
					stream: streamId,
					date,
					hour: new Date(startTimeMs).toISOString().slice(11, 13),
					filename: `${startTimeMs}-${endTimeMs}.mp4`,
					url: sourceId
						? `stored:${sourceId}:${streamId}:${startTimeMs}:${endTimeMs}`
						: candidate.url,
					start_time_ms: startTimeMs,
					end_time_ms: endTimeMs,
					duration_ms: endTimeMs - startTimeMs
				};
			}
		}
		return merged;
	}

	function syncSelectedToMergedSegment(
		mergedSegments: readonly RecordingSegment[],
		targetDate: string
	): void {
		const current = selected;
		if (!current) return;
		const anchorMs = playheadMs ?? current.start_time_ms;
		const replacement =
			mergedSegments.find(
				(candidate) =>
					candidate.stream === current.stream &&
					anchorMs >= candidate.start_time_ms &&
					anchorMs <= candidate.end_time_ms
			) ??
			mergedSegments.find(
				(candidate) =>
					candidate.stream === current.stream &&
					candidate.start_time_ms <= current.start_time_ms &&
					candidate.end_time_ms >= current.end_time_ms
			);
		if (!replacement) return;
		const nextSelected =
			replacement.date === targetDate ? replacement : { ...replacement, date: targetDate };
		if (
			current.url !== nextSelected.url ||
			current.start_time_ms !== nextSelected.start_time_ms ||
			current.end_time_ms !== nextSelected.end_time_ms ||
			current.date !== nextSelected.date
		) {
			selected = nextSelected;
		}
		if (retryPlaybackTarget && retryPlaybackTarget.cameraId === cameraId) {
			retryPlaybackTarget = {
				...retryPlaybackTarget,
				segment: nextSelected,
				offsetSeconds:
					playheadMs !== null
						? Math.max(0, (playheadMs - nextSelected.start_time_ms) / 1000)
						: retryPlaybackTarget.offsetSeconds
			};
		}
	}

	function rememberPlaybackTarget(
		segment: RecordingSegment | null,
		offsetSeconds: number,
		play: boolean
	) {
		if (segment) {
			playbackExplicitlyClosed = false;
			retryPlaybackTarget = { cameraId, segment, offsetSeconds, play };
		} else retryPlaybackTarget = null;
	}

	async function selectExportSegment(
		segment: RecordingSegment,
		timestampMs: number
	): Promise<void> {
		// Keep the chosen stream and playhead while non-timeline views have no mounted video.
		cameraSwitchPending = false;
		cameraSwitchAnimating = false;
		clearCameraSwitchFrame();
		playbackVersion += 1;
		selected = segment;
		playheadMs = timestampMs;
		playing = false;
		pendingPlay = false;
		playerError = null;
		playbackStartupPhase = 'idle';
		releaseSecondaryLoads();
		await closeStoredPlayback();
	}

	async function selectSegment(
		segment: RecordingSegment | null,
		offsetSeconds = 0,
		play = false,
		retainForResume = false
	) {
		if (!retainForResume) cancelFrameResume();
		frames.clear();
		rememberPlaybackTarget(segment, offsetSeconds, play);
		if (!segment) {
			cameraSwitchPending = false;
			cameraSwitchAnimating = false;
			clearCameraSwitchFrame();
			playbackVersion += 1;
			playbackOpenController?.abort();
			playbackOpenController = null;
			clearPlaybackStartupTimer();
			detachPlaybackObservers();
			playbackStartupPhase = 'idle';
			selected = null;
			playheadMs = null;
			playing = false;
			pendingPlay = false;
			releaseSecondaryLoads();
			await closeStoredPlayback();
			return;
		}
		const requestedTimestampMs =
			segment.start_time_ms +
			Math.max(0, Math.min(offsetSeconds, Math.max(0, segment.duration_ms / 1_000 - 0.001))) *
				1_000;
		const desiredStreamId = requestedOpenStreamId(segment.stream);
		const sameSegment =
			selected?.url === segment.url &&
			storedPlayback !== null &&
			storedPlayback.sourceId === cameraId &&
			storedPlayback.streamId === desiredStreamId;
		const reusablePlayback =
			storedPlayback !== null &&
			selected?.date === segment.date &&
			storedPlayback.sourceId === cameraId &&
			storedPlayback.streamId === desiredStreamId;
		if (selected?.url !== segment.url) {
			exportRangeStartMs = null;
			exportRangeEndMs = null;
		}
		if (mode !== 'timeline') {
			await selectExportSegment(segment, requestedTimestampMs);
			return;
		}
		playerError = null;
		if (sameSegment) {
			await seekWithinSelectedSegment(segment, requestedTimestampMs, play);
			return;
		}
		const version = ++playbackVersion;
		const previousPlayback = storedPlayback;
		if (previousPlayback) {
			pauseVideoForTransition();
			coldSeekTimestampMs = requestedTimestampMs;
			coldSeekElapsedMs = 0;
			coldSeekStartedAt = performance.now();
		}
		playbackSourceCommitVersion = version;
		pendingPlay = play;
		playing = play;
		try {
			if (reusablePlayback && previousPlayback) {
				await reuseStoredSegment(previousPlayback, segment, requestedTimestampMs, version);
			} else {
				let previous = previousPlayback;
				if (previous) {
					previous.setPlaying(false);
					if (previous.sourceId === cameraId && previous.streamId !== desiredStreamId) {
						await closeStoredPlayback();
						if (version !== playbackVersion) return;
						previous = null;
					}
				}
				await openStoredSegment(segment, requestedTimestampMs, play, version, previous);
			}
		} finally {
			if (playbackSourceCommitVersion === version) playbackSourceCommitVersion = null;
		}
	}

	async function applyPlaybackSource(
		playback: StoredMediaPlayback,
		version: number
	): Promise<void> {
		await tick();
		if (version !== playbackVersion || playback !== storedPlayback) return;
		playbackSourceCommitVersion = null;
		playback.setPlaying(playing);
		applyPendingSeek();
	}

	function playbackOffsetAfterSeek(playback: StoredMediaPlayback, requestedMs: number): number {
		// Cursor lookup uses milliseconds. The browser can resume at the fractional sample time.
		const fractionMs = requestedMs - Math.trunc(requestedMs);
		return Math.max(
			0,
			playback.initialOffsetSeconds +
				(requestedMs >= playback.anchorTimeMs ? fractionMs / 1_000 : 0)
		);
	}

	function pauseFailedPlaybackSource(): void {
		pendingPlay = false;
		pendingSeekSeconds = null;
		playing = false;
		shuttleDirection = 0;
		storedPlayback?.setPlaying(false);
		video?.pause();
		if (
			video &&
			storedPlayback?.sourceId === cameraId &&
			video.currentSrc === playbackUrl &&
			video.readyState >= HTMLMediaElement.HAVE_METADATA
		) {
			playheadMs = playbackAnchorMs + video.currentTime * 1_000;
		}
	}

	function rejectPlaybackSeek(
		playback: StoredMediaPlayback,
		version: number,
		cause: unknown
	): void {
		if (version !== playbackVersion || playback !== storedPlayback) return;
		pauseFailedPlaybackSource();
		clearColdSeek();
		playerError = storedPlaybackError(cause);
	}

	async function reuseStoredSegment(
		playback: StoredMediaPlayback,
		segment: RecordingSegment,
		timestampMs: number,
		version: number
	): Promise<void> {
		try {
			await playback.seek(timestampMs);
		} catch (cause) {
			if (
				version === playbackVersion &&
				playback === storedPlayback &&
				cause instanceof Error &&
				cause.message.includes('timestamp is unavailable') &&
				!recordingCoverage.some((range) => timestampInRange(timestampMs, range))
			) {
				void loadExactTarget(timestampMs, pendingPlay);
				return;
			}
			rejectPlaybackSeek(playback, version, cause);
			return;
		}
		if (version !== playbackVersion) return;
		selected = segment;
		playheadMs = timestampMs;
		playbackUrl = playback.url;
		playbackAnchorMs = playback.anchorTimeMs;
		pendingSeekSeconds = playbackOffsetAfterSeek(playback, timestampMs);
		playback.setPlaybackRate(playbackRate);
		await applyPlaybackSource(playback, version);
	}

	async function openStoredSegment(
		segment: RecordingSegment,
		requestedTimestampMs: number,
		play: boolean,
		version: number,
		previousPlayback: StoredMediaPlayback | null,
		recordedAudioPreview?: number
	): Promise<void> {
		let playback: StoredMediaPlayback;
		openingAudioPreview = recordedAudioPreview;
		playbackOpenController?.abort();
		const openController = new AbortController();
		playbackOpenController = openController;
		playbackStartupPhase = 'opening';
		playbackContentType = null;
		try {
			playback = await controlClient.openStoredMedia({
				sourceId: cameraId,
				streamId: requestedOpenStreamId(segment.stream),
				timestampMs: requestedTimestampMs,
				endTimeMs: dayEndMs,
				playing: play,
				playbackRate,
				signal: openController.signal,
				recordedAudioPreview
			});
		} catch (cause) {
			if (openController.signal.aborted || version !== playbackVersion) return;
			const resume = pendingPlay;
			pauseFailedPlaybackSource();
			clearColdSeek();
			await handlePlaybackFailure(
				storedPlaybackError(cause),
				version,
				segment,
				requestedTimestampMs,
				resume
			);
			return;
		} finally {
			if (playbackOpenController === openController) playbackOpenController = null;
		}
		if (version !== playbackVersion) {
			await playback.close().catch(() => undefined);
			return;
		}
		selected = segment;
		playheadMs = requestedTimestampMs;
		storedPlayback = playback;
		attachKeyFramePreview(playback);
		observePlaybackStartup(playback, version, segment, requestedTimestampMs);
		playbackUrl = playback.url;
		playbackAnchorMs = playback.anchorTimeMs;
		pendingSeekSeconds = playbackOffsetAfterSeek(playback, requestedTimestampMs);
		await applyPlaybackSource(playback, version);
		if (previousPlayback && previousPlayback !== playback) {
			await previousPlayback.close().catch(() => undefined);
		}
	}

	async function seekWithinSelectedSegment(
		segment: RecordingSegment,
		requestedTimestampMs: number,
		play: boolean
	): Promise<void> {
		const playback = storedPlayback;
		if (!playback) return;
		const canSeekLocally =
			!audioPreviewBusy &&
			playbackSourceCommitVersion !== playbackVersion &&
			playback.url === playbackUrl &&
			playback.canSeekLocally(requestedTimestampMs);
		const version = canSeekLocally ? playbackVersion : ++playbackVersion;
		selected = segment;
		pendingPlay = play;
		playing = play;
		playheadMs = requestedTimestampMs;
		pendingSeekSeconds = Math.max(0, (requestedTimestampMs - playbackAnchorMs) / 1_000);
		try {
			if (!canSeekLocally) {
				playbackSourceCommitVersion = version;
				coldSeekTimestampMs = requestedTimestampMs;
				coldSeekElapsedMs = 0;
				coldSeekStartedAt = performance.now();
				await playback.seek(requestedTimestampMs);
				if (version !== playbackVersion || playback !== storedPlayback) return;
				playbackUrl = playback.url;
				playbackAnchorMs = playback.anchorTimeMs;
				pendingSeekSeconds = playbackOffsetAfterSeek(playback, requestedTimestampMs);
			}
			await applyPlaybackSource(playback, version);
		} catch (cause) {
			rejectPlaybackSeek(playback, version, cause);
		} finally {
			if (playbackSourceCommitVersion === version) playbackSourceCommitVersion = null;
		}
	}

	function interruptStoredPlayback() {
		const target = retryPlaybackTarget;
		if ((!storedPlayback && !playbackOpenController && !scrubOpenController) || !target) return;
		const opening = playbackOpenController !== null;
		const openingScrub = scrubOpenController !== null;
		const targetTime = target.segment.start_time_ms + target.offsetSeconds * 1_000;
		const timestampMs =
			openingScrub || scrubbing
				? (scrubTargetMs ?? playheadMs ?? targetTime)
				: opening
					? targetTime
					: (playheadMs ?? targetTime);
		const segment =
			openingScrub || scrubbing
				? recordingTarget(orderedSegments, timestampMs)?.segment
				: opening
					? target.segment
					: selected;
		if (!segment) return;
		interruptedPlayback = {
			camera: cameraId,
			segment,
			timestampMs,
			play: openingScrub || scrubbing ? scrubPlayIntent : opening ? target.play : playbackIntent(),
			audioPreview: openingScrub
				? undefined
				: opening
					? openingAudioPreview
					: recordedAudio?.preview
						? recordedAudio.appliedOffsetMs
						: undefined,
			version: ++playbackVersion
		};
		scrubVersion++;
		scrubTargetMs = null;
		scrubbing = false;
		targetLoadVersion++;
		targetLoadController?.abort();
		clearColdSeek();
		void closeStoredPlayback();
	}

	async function resumeStoredPlayback() {
		const target = interruptedPlayback;
		if (!target) return;
		// Let an authority change unmount this page before opening another cursor.
		await tick();
		if (target !== interruptedPlayback || reconnectPending || mode !== 'timeline') return;
		interruptedPlayback = null;
		if (target.version !== playbackVersion || target.camera !== cameraId) return;
		rememberPlaybackTarget(
			target.segment,
			(target.timestampMs - target.segment.start_time_ms) / 1_000,
			target.play
		);
		await openStoredSegment(
			target.segment,
			target.timestampMs,
			target.play,
			++playbackVersion,
			null,
			target.audioPreview
		);
	}

	async function closeStoredPlayback() {
		cancelFrameResume();
		const playback = storedPlayback;
		playbackOpenController?.abort();
		playbackOpenController = null;
		scrubOpenController?.abort();
		scrubOpenController = null;
		clearPlaybackStartupTimer();
		detachPlaybackObservers();
		keyFrameUnsubscribe?.();
		keyFrameUnsubscribe = null;
		storedPlayback = null;
		decodedVideoWidth = 0;
		decodedVideoHeight = 0;
		pendingSeekSeconds = null;
		recordedAudio = undefined;
		audioPreviewOpen = false;
		scrubUsesFragmentFallback = false;
		playbackUrl = null;
		if (playback) {
			await tick();
			await playback.close().catch(() => undefined);
		}
	}

	async function applyRecordedAudioPreview(offsetMs: number | null): Promise<void> {
		const playback = storedPlayback;
		const segment = selected;
		if (!playback || !segment || audioPreviewBusy || scrubbing) {
			throw new Error('Select a recording before applying an audio preview.');
		}
		const timestampMs = playheadMs ?? playbackAnchorMs;
		const version = ++playbackVersion;
		audioPreviewBusy = true;
		pendingPlay = playbackIntent();
		playbackSourceCommitVersion = version;
		observePlaybackStartup(playback, version, segment, timestampMs, false);
		try {
			await playback.setRecordedAudioPreview(offsetMs, timestampMs);
		} finally {
			audioPreviewBusy = false;
			if (version === playbackVersion && playback === storedPlayback) {
				playbackUrl = playback.url;
				playbackAnchorMs = playback.anchorTimeMs;
				pendingSeekSeconds = playback.initialOffsetSeconds;
				await tick();
				if (version === playbackVersion && playback === storedPlayback) {
					playbackSourceCommitVersion = null;
					playback.setPlaying(playing);
					applyPendingSeek();
					observePlaybackStartup(playback, version, segment, timestampMs);
				}
			}
			if (playbackSourceCommitVersion === version) playbackSourceCommitVersion = null;
		}
	}

	function openRecordedAudioPreview(): void {
		if (!selectedCameraHasAudio) return;
		closeMobilePanel();
		audioPreviewOpen = true;
	}
	async function closePlaybackNotice() {
		playbackVersion += 1;
		scrubVersion += 1;
		scrubTargetMs = null;
		scrubbing = false;
		targetLoadVersion += 1;
		targetLoadController?.abort();
		clearColdSeek();
		playerError = null;
		retryPlaybackTarget = null;
		playbackStartupPhase = 'idle';
		playbackExplicitlyClosed = true;
		selected = null;
		playing = false;
		pendingPlay = false;
		await closeStoredPlayback();
	}
	async function retryPlaybackNotice(recordedAudioPreview?: 0) {
		const target = retryPlaybackTarget;
		if (!target || target.cameraId !== cameraId) return;
		const offset =
			selected?.url === target.segment.url && playheadMs !== null
				? Math.max(0, (playheadMs - target.segment.start_time_ms) / 1000)
				: target.offsetSeconds;
		playbackVersion += 1;
		playerError = null;
		await closeStoredPlayback();
		if (recordedAudioPreview === undefined)
			await selectSegment(target.segment, offset, target.play);
		else {
			rememberPlaybackTarget(target.segment, offset, target.play);
			pendingPlay = target.play;
			playing = target.play;
			await openStoredSegment(
				target.segment,
				target.segment.start_time_ms + offset * 1000,
				target.play,
				playbackVersion,
				null,
				recordedAudioPreview
			);
		}
	}

	function seekToTimestamp(timestampMs: number, play = true) {
		cancelFrameResume();
		showNearestCachedPreview(timestampMs);
		if (recordingCoverage.some((range) => timestampInRange(timestampMs, range))) {
			targetLoadVersion += 1;
			targetLoadController?.abort();
			const target = exactRecordingTarget(timestampMs);
			if (target) {
				void selectSegment(target.segment, target.offsetSeconds, play);
			} else {
				clearColdSeek();
				playerError = 'No indexed footage is available near that time.';
			}
			return;
		}
		const availableSegment = orderedSegments.find(
			(segment) => timestampMs >= segment.start_time_ms && timestampMs < segment.end_time_ms
		);
		if (availableSegment) {
			targetLoadVersion += 1;
			targetLoadController?.abort();
			void selectSegment(
				availableSegment,
				(timestampMs - availableSegment.start_time_ms) / 1_000,
				play
			);
			return;
		}
		void loadExactTarget(timestampMs, play);
	}

	async function loadExactTarget(timestampMs: number, play: boolean): Promise<void> {
		if (!cameraId || !selectedDate) return;
		const version = ++targetLoadVersion;
		targetLoadController?.abort();
		const controller = new AbortController();
		targetLoadController = controller;
		const sourceId = cameraId;
		const streamId = stream;
		const date = selectedDate;
		const startMs = Math.max(dayStartMs, timestampMs - exactMomentWindowMs);
		const endMs = Math.min(dayEndMs, timestampMs + exactMomentWindowMs);
		try {
			const [response] = await controlClient.getRecordingsInRange(
				[sourceId],
				date,
				startMs,
				endMs,
				controller.signal
			);
			if (
				version !== targetLoadVersion ||
				controller.signal.aborted ||
				sourceId !== cameraId ||
				streamId !== stream ||
				date !== selectedDate
			) {
				return;
			}
			const merged = mergeRecordingSegments([...segments, ...response.segments]);
			segments = merged;
			recordingCoverage = [...recordingCoverage, { startMs, endMs }];
			const target = recordingTarget(
				merged
					.filter((segment) => segment.stream === streamId)
					.toSorted((left, right) => left.start_time_ms - right.start_time_ms),
				timestampMs
			);
			if (target) {
				await selectSegment(target.segment, target.offsetSeconds, play);
			} else {
				clearColdSeek();
				playerError = 'No indexed footage is available near that time.';
			}
		} catch (cause) {
			if (controller.signal.aborted || version !== targetLoadVersion) return;
			clearColdSeek();
			playerError = storedPlaybackError(cause);
		} finally {
			if (targetLoadController === controller) targetLoadController = null;
		}
	}

	function timestampInRange(timestampMs: number, range: TimelineInterval): boolean {
		return timestampMs >= range.startMs && timestampMs < range.endMs;
	}

	function exactRecordingTarget(timestampMs: number) {
		const coverage = recordingCoverage.findLast((range) => timestampInRange(timestampMs, range));
		if (!coverage) return null;
		return recordingTarget(
			playableSegments.filter(
				(segment) =>
					segment.start_time_ms < coverage.endMs && segment.end_time_ms > coverage.startMs
			),
			timestampMs
		);
	}

	function storedPlaybackError(cause: unknown): string {
		if (cause instanceof Error && cause.message.includes('timestamp is unavailable')) {
			return 'No indexed footage is available at that exact time.';
		}
		return cause instanceof Error ? cause.message : 'This recording could not be opened.';
	}

	function recordingTarget(candidates: RecordingSegment[], timestampMs: number) {
		if (candidates.length === 0) return null;
		const containing = candidates.find(
			(segment) => timestampMs >= segment.start_time_ms && timestampMs < segment.end_time_ms
		);
		const segment =
			containing ??
			candidates.find((candidate) => candidate.start_time_ms >= timestampMs) ??
			candidates.at(-1)!;
		return {
			segment,
			offsetSeconds:
				Math.max(0, Math.min(segment.duration_ms, timestampMs - segment.start_time_ms)) / 1_000
		};
	}

	function skip(seconds: number) {
		if (!selected) return;
		seekToTimestamp(
			(playheadMs ?? selected.start_time_ms) + seconds * 1_000,
			video !== null && !video.paused
		);
	}

	function nextShuttleSpeed(direction: -1 | 1): number {
		if (shuttleDirection !== direction) return 1;
		const speeds = [1, 2, 4, 8];
		return speeds[(speeds.indexOf(shuttleSpeed) + 1) % speeds.length];
	}

	function setPlaybackSpeed(speed: number): void {
		frames.cancelHandoff();
		shuttleSpeed = speed;
		playbackRate = speed;
		playbackPreferences = withMediaPreferences(playbackPreferences, { playbackRate: speed });
		savePlaybackPreferences(window.localStorage, playbackPreferences);
		if (video) video.playbackRate = speed;
		storedPlayback?.setPlaybackRate(speed);
	}

	function cancelFrameResume(keepPicture = false): void {
		frames.cancelHandoff();
		frameResume?.abort();
		frameResume = undefined;
		if (!keepPicture) coldPicture = undefined;
	}

	async function resumeColdPicture(retained: ColdPicture, timestampMs: number): Promise<void> {
		if (frameResume) return;
		coldPicture = retained;
		const target = exactRecordingTarget(timestampMs);
		const controller = new AbortController();
		const route = routeVersion;
		const failure =
			'Playback could not resume on this recorded picture. Select another playback position.';
		frameResume = controller;
		const current = () =>
			!controller.signal.aborted &&
			routeVersion === route &&
			cameraId === retained.camera &&
			mode === 'timeline' &&
			!scrubbing;
		try {
			if (target && target.segment.stream === retained.stream) {
				const opening = selectSegment(target.segment, target.offsetSeconds, false, true);
				const version = playbackVersion;
				await opening;
				const cursor = storedPlayback;
				const element = video;
				const ownsSource = () =>
					current() &&
					version === playbackVersion &&
					cursor === storedPlayback &&
					element === video;
				if (!ownsSource()) return;
				if (
					cursor &&
					element &&
					cursor.canStepExactly &&
					cursor.sourceId === retained.camera &&
					cursor.streamId === retained.stream &&
					!playerError
				) {
					const aligned = await frames.alignForPlay(element, cursor, {
						picture: retained.picture,
						signal: controller.signal,
						verified() {
							if (!ownsSource()) return false;
							coldPicture = undefined;
							return true;
						}
					});
					if (!ownsSource()) return;
					if (aligned) {
						frameResume = undefined;
						setPlaying(true);
						return;
					}
				}
			}
			if (current())
				frames.notice =
					'Playback could not resume on this recorded picture. Select another playback position.';
		} catch {
			if (current()) frames.notice = failure;
		} finally {
			if (frameResume === controller) frameResume = undefined;
		}
	}

	function setPlaying(nextPlaying: boolean): void {
		if (!nextPlaying) cancelFrameResume(true);
		if (nextPlaying && frameResume) return;
		const selection = selectedPicture;
		if (nextPlaying && selection) {
			const precise = selection.storedTimeNs;
			const cursor = storedPlayback;
			const storedMs = Number(precise / 1_000_000n) + Number(precise % 1_000_000n) / 1e6;
			if (!cursor || !video) return;
			if (coldPicture || !cursor.canSeekLocally(storedMs)) {
				if (!frameCanvas) return;
				const { storedTimeNs, presentationTimeNs, resumeTimesNs } = selection;
				void resumeColdPicture(
					coldPicture ?? {
						picture: { storedTimeNs, presentationTimeNs, resumeTimesNs },
						canvas: frameCanvas,
						camera: cameraId,
						stream: cursor.streamId
					},
					storedMs
				);
				return;
			}
			const element = video;
			void frames.alignForPlay(element, cursor).then((aligned) => {
				if (aligned && cursor === storedPlayback && element === video) setPlaying(true);
			});
			return;
		}
		if (nextPlaying && (frames.busy || frames.notice)) frames.clear();
		playing = nextPlaying;
		rememberPlayIntent(nextPlaying);
		if (playbackSourceCommitVersion === playbackVersion) {
			pendingPlay = nextPlaying;
			if (!nextPlaying) video?.pause();
			return;
		}
		storedPlayback?.setPlaying(nextPlaying);
		if (!video) {
			pendingPlay = nextPlaying;
			return;
		}
		if (nextPlaying) {
			void startReplay();
		} else {
			video.pause();
		}
	}

	function shuttle(direction: -1 | 1): void {
		if (!selected) return;
		setPlaybackSpeed(nextShuttleSpeed(direction));
		shuttleDirection = direction;
		setPlaying(direction === 1);
	}

	function pauseTransport(): void {
		shuttleDirection = 0;
		setPlaying(false);
	}

	function toggleTransport(): void {
		if (playing || frameResume || frames.resumingPlayback || shuttleDirection === -1) {
			pauseTransport();
			return;
		}
		shuttleDirection = 1;
		setPlaying(true);
	}

	function seekEstimatedFrameInterval(direction: -1 | 1): void {
		if (!selected || estimatedFrameIntervalSeconds === null) return;
		pauseTransport();
		skip(direction * estimatedFrameIntervalSeconds);
	}

	function presentSteppedFrame(sample: PresentedStoredFrame): void {
		if (!frameCanvas || !video?.paused) throw new Error('The paused player changed.');
		const context = frameCanvas.getContext('2d');
		if (!context) throw new Error('The browser could not display this picture.');
		frameCanvas.width = sample.frame.displayWidth;
		frameCanvas.height = sample.frame.displayHeight;
		context.drawImage(sample.frame, 0, 0);
		clearStillPreview();
		playheadMs =
			Number(sample.storedTimeNs / 1_000_000n) + Number(sample.storedTimeNs % 1_000_000n) / 1e6;
	}

	function stepRecordedPicture(direction: -1 | 1): void {
		if (
			mode !== 'timeline' ||
			playing ||
			!video?.paused ||
			scrubbing ||
			coldPicture ||
			frameResume ||
			!storedPlayback
		)
			return;
		void frames.step(direction, storedPlayback, presentSteppedFrame);
	}

	function jumpToLive(): void {
		const latest = orderedSegments.at(-1);
		if (!latest) return;
		setPlaybackSpeed(1);
		shuttleDirection = 1;
		timelineFollowRequest += 1;
		seekToTimestamp(latest.end_time_ms - 1, true);
	}

	function setExportBoundary(boundary: 'start' | 'end'): void {
		if (playheadMs === null) return;
		if (boundary === 'start') exportRangeStartMs = playheadMs;
		else exportRangeEndMs = playheadMs;
	}

	function handleKeyboard(event: KeyboardEvent): void {
		if (reviewRoute) return;
		if (isKeyboardTypingTarget(event.target) || event.metaKey || event.ctrlKey || event.altKey) {
			return;
		}
		const target = event.target instanceof Element ? event.target : null;
		if (target?.closest('[role="dialog"], dialog')) return;
		if (
			target?.closest('[data-recorded-playback-controls]') &&
			!(
				target.closest('[aria-keyshortcuts="ArrowLeft"], [aria-keyshortcuts="ArrowRight"]') &&
				['ArrowLeft', 'ArrowRight', '[', ']'].includes(event.key)
			)
		)
			return;
		if (event.key.startsWith('Arrow') && target?.closest('[data-digital-pan-active]')) return;
		const playerFocused = Boolean(target?.closest('[data-keep-player]'));
		const key = event.key.toLowerCase();
		if (mode === 'export' && key !== '[' && key !== ']') return;
		if (key === 'j') shuttle(-1);
		else if (key === 'k') pauseTransport();
		else if (key === 'l') shuttle(1);
		else if (event.key === ' ' && !event.repeat) toggleTransport();
		else if (event.key === '[') setExportBoundary('start');
		else if (event.key === ']') setExportBoundary('end');
		else if ((key === 'arrowleft' || key === 'arrowright') && playerFocused) {
			const direction = key === 'arrowleft' ? -1 : 1;
			if (storedPlayback?.canStepExactly) {
				if (playing) return;
				stepRecordedPicture(direction);
			} else seekEstimatedFrameInterval(direction);
		} else if (event.key === 'Home' && playerFocused) jumpToLive();
		else return;
		event.preventDefault();
	}

	const maxBufferedGapBridgeSeconds = 2;

	function applyPendingSeek() {
		if (playbackSourceCommitVersion === playbackVersion) return;
		if (!video || !selected || video.getAttribute('src') !== playbackUrl) return;
		const hasMetadata = video.readyState >= HTMLMediaElement.HAVE_METADATA;
		if (hasMetadata && video.currentSrc !== video.src) return;
		video.playbackRate = playbackRate;
		video.muted = scrubbing || playbackMuted;
		if (pendingSeekSeconds !== null) {
			const finiteDuration =
				Number.isFinite(video.duration) && video.duration > 0 ? video.duration : null;
			const requestedTime =
				hasMetadata && finiteDuration !== null
					? Math.max(0, Math.min(pendingSeekSeconds, finiteDuration))
					: pendingSeekSeconds;
			const targetTime =
				hasMetadata && video.buffered.length > 0
					? Math.max(video.buffered.start(0), requestedTime)
					: requestedTime;
			// Before metadata, currentTime sets the new source's default playback start.
			if (Math.abs(video.currentTime - targetTime) >= 0.001) video.currentTime = targetTime;
			if (
				hasMetadata &&
				(Math.abs(video.currentTime - targetTime) < 0.001 ||
					(video.buffered.length > 0 && video.currentTime >= targetTime - 0.001)) &&
				(finiteDuration === null || requestedTime >= pendingSeekSeconds)
			) {
				pendingSeekSeconds = null;
				playheadMs = playbackAnchorMs + video.currentTime * 1_000;
				storedPlayback?.observe(video.currentTime);
			}
		}
		alignVideoToBufferedStart();
		if (pendingPlay) {
			pendingPlay = false;
			void startReplay();
		}
	}

	function bridgeBufferedGap(): void {
		if (
			!video ||
			!selected ||
			scrubbing ||
			selectedPicture ||
			pendingSeekSeconds !== null ||
			playbackSourceCommitVersion !== null ||
			!playing ||
			video.paused ||
			video.seeking ||
			video.readyState < HTMLMediaElement.HAVE_METADATA ||
			video.buffered.length === 0 ||
			video.getAttribute('src') !== playbackUrl
		) {
			return;
		}
		const currentTime = video.currentTime;
		for (let index = 0; index < video.buffered.length; index += 1) {
			const start = video.buffered.start(index);
			const end = video.buffered.end(index);
			if (start <= currentTime + 0.001 && currentTime + 0.15 < end) {
				return;
			}
		}
		// ponytail: Bridge bounded MSE A/V and codec-transition micro-gaps without skipping real outages.
		for (let index = 0; index < video.buffered.length; index += 1) {
			const start = video.buffered.start(index);
			const end = video.buffered.end(index);
			if (start > currentTime && start - currentTime <= maxBufferedGapBridgeSeconds) {
				const targetTime = Math.min(start + 0.001, end);
				video.currentTime = targetTime;
				playheadMs = playbackAnchorMs + targetTime * 1_000;
				storedPlayback?.observe(targetTime);
				return;
			}
		}
	}

	async function startReplay(): Promise<void> {
		const player = video;
		const version = playbackVersion;
		if (!player) return;
		try {
			await player.play();
		} catch {
			if (video !== player || version !== playbackVersion || !playing) return;
			player.muted = true;
			playbackMuted = true;
			playbackPreferences = withMediaPreferences(playbackPreferences, { muted: true });
			savePlaybackPreferences(window.localStorage, playbackPreferences);
			await player.play().catch(() => {
				if (video === player && version === playbackVersion) playing = false;
			});
		}
	}

	function updatePlayhead() {
		if (selectedPicture) return;
		if (pendingSeekSeconds !== null) {
			applyPendingSeek();
			if (pendingSeekSeconds !== null) return;
		}
		if (!video || !selected || playbackSourceCommitVersion !== null) return;
		playheadMs = playbackAnchorMs + video.currentTime * 1_000;
		storedPlayback?.observe(video.currentTime);
		bridgeBufferedGap();
	}

	function updatePlaybackRate() {
		if (frames.preparingPlayback) return;
		if (!video) return;
		playbackRate = video.playbackRate;
		playbackPreferences = withMediaPreferences(playbackPreferences, { playbackRate });
		savePlaybackPreferences(window.localStorage, playbackPreferences);
		storedPlayback?.setPlaybackRate(playbackRate);
	}

	function updateMutedPreference(): void {
		if (frames.preparingPlayback) return;
		if (!video || scrubbing || video.muted === playbackMuted) return;
		playbackMuted = video.muted;
		playbackPreferences = withMediaPreferences(playbackPreferences, { muted: playbackMuted });
		savePlaybackPreferences(window.localStorage, playbackPreferences);
	}

	function togglePlaybackMute(): void {
		frames.cancelHandoff();
		if (!video) return;
		video.muted = !playbackMuted;
		updateMutedPreference();
	}

	function playbackIntent(): boolean {
		if (pendingPlay || playing || (video !== null && !video.paused)) return true;
		return storedPlayback === null && playbackPreferences.media.playing;
	}

	function handlePlay() {
		if (
			frames.preparingPlayback ||
			video?.paused ||
			playbackSourceCommitVersion === playbackVersion
		)
			return;
		if (
			videoHasDecodedFrame() &&
			(playbackStartupPhase !== 'first-frame' || playerError !== null)
		) {
			handlePlayerLoadedData();
		}
		playing = true;
		rememberPlayIntent(true);
		shuttleDirection = 1;
		storedPlayback?.setPlaying(true);
	}

	function handlePause() {
		if (frames.preparingPlayback || (video && !video.paused)) return;
		if (ignoreNextPauseEvent) {
			ignoreNextPauseEvent = false;
			return;
		}
		if (playbackSourceCommitVersion === playbackVersion) return;
		playing = false;
		rememberPlayIntent(false);
		if (shuttleDirection === 1) shuttleDirection = 0;
		storedPlayback?.setPlaying(false);
	}

	function rememberPlayIntent(nextPlaying: boolean): void {
		if (playbackPreferences.media.playing === nextPlaying) return;
		playbackPreferences = withMediaPreferences(playbackPreferences, { playing: nextPlaying });
		savePlaybackPreferences(window.localStorage, playbackPreferences);
	}

	function pauseVideoForTransition(): void {
		if (!video || video.paused) return;
		ignoreNextPauseEvent = true;
		video.pause();
	}

	function handleEnded() {
		if (frames.preparingPlayback) return;
		playing = false;
		playNext();
	}

	function playNext() {
		if (!selected) return;
		const index = orderedSegments.findIndex((segment) => segment.url === selected?.url);
		const next = orderedSegments[index + 1];
		if (next) void selectSegment(next, 0, true);
	}

	function updateUrl() {
		if (
			!cameraId ||
			window.location.pathname !== resolve('/keep') ||
			(navigating.to && navigating.to.route.id !== '/keep')
		)
			return;
		const linkedTimestampMs = routeContext?.timestampMs ?? null;
		const search =
			linkedTimestampMs !== null
				? keepMomentSearchParams(
						{
							cameraId,
							timestampMs: Math.floor(playheadMs ?? linkedTimestampMs),
							streamPreference: requestedPlaybackVariant,
							mode,
							eventId: routeContext?.cameraId === cameraId ? routeContext.eventId : null,
							returnHref: exportReturnHref
						},
						resolve('/events')
					)
				: new URLSearchParams({
						camera: cameraId,
						stream,
						...(selectedDate ? { date: selectedDate } : {}),
						...(mode === 'timeline' ? {} : { mode }),
						...(exportReturnHref ? { returnTo: exportReturnHref } : {})
					});
		// Resolve the base path before appending the query string.
		// eslint-disable-next-line svelte/no-navigation-without-resolve
		void goto(`${resolve('/keep')}?${search}`, { state: page.state, shallow: true, replace: true });
		appliedSearch = `?${search}`;
	}

	function navigateReview(
		at: number,
		focus: string,
		review?: KeepRoute['review'],
		replace = false
	) {
		const search =
			'?' +
			keepMomentSearchParams(
				{
					cameraId: focus,
					timestampMs: Math.floor(at),
					streamPreference: recordedPreference(playbackPreferences, focus),
					mode: 'timeline',
					eventId: routeContext?.cameraId === focus ? routeContext.eventId : null,
					returnHref: exportReturnHref,
					review
				},
				resolve('/events')
			);
		if (replace) appliedSearch = search;
		// eslint-disable-next-line svelte/no-navigation-without-resolve
		void goto(resolve('/keep') + search, { state: page.state, shallow: replace, replace });
	}

	function exportComparison(
		at: number,
		focus: string,
		stream: RecordedStreamId,
		review: NonNullable<KeepRoute['review']>
	) {
		const search = keepMomentSearchParams(
			{
				cameraId: focus,
				timestampMs: at,
				streamPreference: stream,
				mode: 'export',
				eventId: routeContext?.cameraId === focus ? routeContext.eventId : null,
				returnHref: exportReturnHref,
				review
			},
			resolve('/events')
		);
		// eslint-disable-next-line svelte/no-navigation-without-resolve
		void goto(resolve('/keep') + '?' + search);
	}
	function compareWith(selectionValue: string) {
		if (!selectionValue || !cameraId || playheadMs === null) return;
		const at =
			selected && video && video.readyState >= 1
				? playbackAnchorMs + video.currentTime * 1000
				: playheadMs;
		if (selectionValue.startsWith('group:')) {
			const groupName = selectionValue.slice('group:'.length);
			const preset = reviewGroups.find((entry) => entry.name === groupName);
			if (!preset) return;
			const focus = preset.cameraIds.includes(cameraId) ? cameraId : preset.cameraIds[0]!;
			navigateReview(at, focus, { cameraIds: preset.cameraIds, audioCameraId: focus });
			return;
		}
		navigateReview(at, cameraId, {
			cameraIds: [cameraId, selectionValue],
			audioCameraId: cameraId
		});
	}

	function currentMomentLink(): string | null {
		if (!cameraId || playheadMs === null) return null;
		const timestampMs = Math.floor(
			selected && video && video.readyState >= 1
				? playbackAnchorMs + video.currentTime * 1000
				: playheadMs
		);
		return recordingMomentUrl({
			origin: window.location.origin,
			keepPath: resolve('/keep'),
			eventsPath: resolve('/events'),
			cameraId,
			timestampMs,
			mode,
			streamPreference: requestedPlaybackVariant,
			eventId: routeContext?.cameraId === cameraId ? routeContext.eventId : null,
			returnHref: exportReturnHref
		});
	}

	function formatDate(date: string): string {
		return formatCivilDate(date, 'medium');
	}

	function formatTime(timestampMs: number): string {
		return formatTimeOfDay(timestampMs, activeTimeZone, {
			seconds: true,
			includeZone: true,
			includeFoldOffset: true
		});
	}

	function formatMissingMoment(timestampMs: number): string {
		return isUtcTimeZone(activeTimeZone)
			? new Date(timestampMs).toISOString()
			: formatFullTimestamp(timestampMs, activeTimeZone, { milliseconds: true });
	}
</script>

<svelte:window onkeydowncapture={handleKeyboard} />

<svelte:head>
	<title>Keep - KeepPeek</title>
</svelte:head>

{#snippet archiveNotice()}
	{#if playbackNoticeVisible}
		<StoredPlaybackNotice
			archive={archivePlayback}
			pending={playbackStartupPhase !== 'first-frame' || coldSeekTimestampMs !== null}
			error={playerError}
			canRetry={!!retryPlaybackTarget && retryPlaybackTarget.cameraId === cameraId}
			onretry={() => void retryPlaybackNotice()}
			onunadjusted={audioPreviewSupported &&
			!storedPlayback &&
			!!retryPlaybackTarget &&
			retryPlaybackTarget.cameraId === cameraId
				? () => void retryPlaybackNotice(0)
				: undefined}
			onclose={() => void closePlaybackNotice()}
		/>
	{/if}
{/snippet}

{#snippet playbackMessages()}
	{#if playbackNotice}
		<p class="text-sm text-amber-700 dark:text-amber-300" role="status">{playbackNotice}</p>
	{/if}
	{#if playerError && mode !== 'timeline'}
		<p class="text-sm text-destructive" role="alert">{playerError}</p>
	{/if}
	{#if missingMomentMs !== null}
		<div class="flex flex-wrap items-center gap-2">
			<time class="font-mono text-xs" datetime={new Date(missingMomentMs).toISOString()}
				>{formatMissingMoment(missingMomentMs)}</time
			>
			{#if previousMoment}
				<Button
					variant="outline"
					onclick={() => previousMoment && openNeighbor(previousMoment, true)}
					><ChevronLeftIcon class="size-4" />Previous recording</Button
				>
			{/if}
			{#if nextMoment}
				<Button variant="outline" onclick={() => nextMoment && openNeighbor(nextMoment, false)}
					><ChevronRightIcon class="size-4" />Next recording</Button
				>
			{/if}
		</div>
	{/if}
{/snippet}

{#if audioPreviewOpen}
	<RecordedAudioPreview
		timing={recordedAudio}
		name={`${selectedCamera?.name ?? cameraId} / ${selected?.stream ?? ''}`}
		disabled={scrubbing}
		{liveAudioSupported}
		onapply={applyRecordedAudioPreview}
		onclose={() => (audioPreviewOpen = false)}
	/>
{/if}

{#if reviewRoute?.review && reviewRoute.timestampMs !== null}
	{#key reviewRoute}
		{#if reviewRoute.mode === 'export' && reviewRoute.review.range && (reviewRoute.streamPreference === 'sub' || reviewRoute.streamPreference === 'main') && selectedCamera}
			<RecordedReviewExport
				camera={selectedCamera}
				stream={reviewRoute.streamPreference}
				range={reviewRoute.review.range}
				onback={() => {
					if (reviewRoute?.review && reviewRoute.timestampMs !== null)
						navigateReview(reviewRoute.timestampMs, reviewRoute.cameraId, reviewRoute.review);
				}}
			/>
		{:else}
			<RecordedReviewWorkspace
				{cameras}
				selection={reviewRoute.review}
				startMs={reviewRoute.timestampMs}
				focusedId={reviewRoute.cameraId}
				preferences={playbackPreferences}
				returnHref={reviewRoute.returnHref}
				eventId={reviewRoute.eventId}
				timeZone={activeTimeZone}
				updateLink={(at, focus, selection) => navigateReview(at, focus, selection, true)}
				openExport={exportComparison}
				single={(at, focus) => navigateReview(at, focus)}
			/>
		{/if}
	{/key}
{:else}
	<div
		data-keep-view
		class="keep-view mx-auto h-full min-h-0 w-full max-w-[120rem] overflow-hidden"
	>
		<header data-keep-command-bar class="keep-command-bar">
			<div class="keep-command-primary">
				<div class="flex shrink-0 items-center gap-2">
					{#if exportReturnHref}
						<a
							data-export-return
							href={exportReturnHref}
							aria-label="Back to event"
							title="Back to event"
							class="inline-flex size-11 shrink-0 items-center justify-center rounded-sm border border-hairline-strong bg-raised text-text-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:size-9"
						>
							<ChevronLeftIcon class="size-4" />
						</a>
					{/if}
					<ArchiveIcon class="size-5 text-primary md:size-4" />
					<h1 class="text-xl font-semibold md:text-base">Keep</h1>
				</div>
				<div
					data-keep-mode-switcher
					class="flex overflow-x-auto rounded-sm border border-hairline bg-raised p-0.5 md:overflow-visible"
					aria-label="Keep modes"
				>
					<a
						href={resolve('/recordings')}
						class="inline-flex h-11 min-w-11 shrink-0 items-center rounded-xs px-2.5 text-2xs font-semibold text-text-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-7"
					>
						Coverage
					</a>
					{#each ['timeline', 'stories', 'swimlanes', 'timelapse', 'export'] as nextMode (nextMode)}
						<button
							type="button"
							class="h-11 min-w-11 shrink-0 rounded-xs px-2.5 text-2xs font-semibold md:h-7 {mode ===
							nextMode
								? 'bg-primary text-on-primary'
								: 'text-text-muted hover:text-foreground'} focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
							aria-pressed={mode === nextMode}
							onclick={() => switchMode(nextMode as KeepMode)}
						>
							{modeLabel(nextMode as KeepMode)}
						</button>
					{/each}
				</div>
			</div>

			{#if cameras.length > 1 && cameraId && playheadMs !== null}
				<label
					class="inline-flex min-h-11 shrink-0 items-center gap-2 text-sm whitespace-nowrap md:min-h-0 md:gap-1.5 md:text-xs"
					>Compare with
					<select
						value=""
						class="h-11 rounded-md border bg-background px-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring md:h-9 md:w-24 md:text-xs xl:w-36"
						onchange={(event) => {
							const id = event.currentTarget.value;
							event.currentTarget.value = '';
							compareWith(id);
						}}
					>
						<option value="">Select camera</option>
						{#each cameras.filter((camera) => camera.id !== cameraId) as camera (camera.id)}
							<option value={camera.id}>{camera.name || camera.id}</option>
						{/each}
						{#if reviewGroups.length > 0}
							<optgroup label="Camera groups">
								{#each reviewGroups as preset (preset.name)}
									<option value={'group:' + preset.name}
										>{preset.name} ({preset.totalCameras})</option
									>
								{/each}
							</optgroup>
						{/if}
					</select>
				</label>
			{/if}

			<KeepMobileControls
				compact={mobilePortrait}
				{cameras}
				{cameraId}
				switching={cameraSwitchPending}
				{dates}
				date={selectedDate}
				olderDate={olderDate ?? null}
				newerDate={newerDate ?? null}
				panel={mobilePanel}
				returnFocus={mobileReturnFocus}
				volume={playbackVolume}
				rate={playbackRate}
				quality={displayedQualityPreference}
				qualityOptions={availableStreams.size > 0 ? effectiveQualityOptions : []}
				mediaDisabled={!selected}
				{loading}
				copyDisabled={!cameraId || playheadMs === null || loading}
				getLink={currentMomentLink}
				{formatDate}
				onpanel={openMobilePanel}
				onclose={closeMobilePanel}
				oncamera={selectCamera}
				ondate={changeDate}
				onvolume={(volume) => (playbackVolume = volume)}
				onrate={setPlaybackSpeed}
				onquality={handleRecordedQualityChange}
				onrefresh={() =>
					void loadRecordings(selectedDate || undefined, undefined, playbackIntent())}
				oncalibrate={recordedAudio && selectedCameraHasAudio ? openRecordedAudioPreview : undefined}
			/>
			{#if !mobilePortrait}<div class="keep-command-secondary">
					<KeepCameraSwitcher
						{cameras}
						selectedCameraId={cameraId}
						switching={cameraSwitchPending}
						onselect={selectCamera}
					/>

					<div data-keep-date-control class="grid min-w-0 gap-1">
						<span class="text-xs font-medium text-muted-foreground">Date</span>
						<div class="flex items-center rounded-md border bg-background">
							<Button
								variant="ghost"
								size="icon"
								class="size-11 md:size-9"
								title="Previous recorded day"
								aria-label="Previous recorded day"
								disabled={!olderDate}
								onclick={() => olderDate && changeDate(olderDate)}
							>
								<ChevronLeftIcon />
							</Button>
							<label
								class="relative flex h-11 min-w-0 flex-1 items-center gap-2 border-x px-2 md:h-[2.125rem]"
							>
								<span class="sr-only">Recording date</span>
								<CalendarDaysIcon class="size-4 text-muted-foreground" />
								<select
									aria-label="Recording date"
									value={selectedDate}
									disabled={dates.length === 0}
									class="min-w-0 flex-1 appearance-none bg-background px-1 text-sm whitespace-nowrap text-foreground outline-none md:text-xs"
									onchange={(event) => changeDate(event.currentTarget.value)}
								>
									{#each dates as date (date)}
										<option value={date}>{formatDate(date)}</option>
									{/each}
								</select>
							</label>
							<Button
								variant="ghost"
								size="icon"
								class="size-11 md:size-9"
								title="Next recorded day"
								aria-label="Next recorded day"
								disabled={!newerDate}
								onclick={() => newerDate && changeDate(newerDate)}
							>
								<ChevronRightIcon />
							</Button>
						</div>
					</div>

					{#if availableStreams.size > 0}
						<div data-keep-quality-control class="grid min-w-0 gap-1">
							<label for="recorded-quality" class="text-xs font-medium text-muted-foreground">
								Quality
							</label>
							<select
								id="recorded-quality"
								value={displayedQualityPreference}
								class="h-11 rounded-md border bg-background px-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring md:h-9 md:text-xs"
								onchange={handleRecordedQualityChange}
							>
								{#each effectiveQualityOptions as option (option.value)}
									<option value={option.value}>{option.label}</option>
								{/each}
							</select>
						</div>
					{/if}

					<Button
						data-keep-refresh
						variant="outline"
						size="icon"
						class="size-11 md:size-9"
						title="Refresh recordings"
						aria-label="Refresh recordings"
						disabled={!cameraId || loading}
						onclick={() =>
							void loadRecordings(selectedDate || undefined, undefined, playbackIntent())}
					>
						<RefreshCwIcon class={loading ? 'animate-spin' : ''} />
					</Button>
					<CopyMomentLink
						getLink={currentMomentLink}
						disabled={!cameraId || playheadMs === null || loading}
					/>
					<DisplayTimeZonePill referenceMs={playheadMs ?? (dayStartMs || null)} />
				</div>{/if}
		</header>

		<div data-keep-view-content class="keep-view-content min-h-0 overflow-y-auto">
			{#if error}
				<div
					role="alert"
					class="mb-4 rounded-md border border-destructive/60 bg-destructive/10 px-4 py-3 text-sm text-destructive"
				>
					{error}
				</div>
			{/if}
			{#if mode !== 'timeline'}
				{@render playbackMessages()}
			{/if}
			{#if loading && segments.length === 0 && selected === null}
				<div role="status" aria-label="Loading recordings">
					<span class="sr-only">Loading recordings…</span>
					<div class="grid gap-4 lg:grid-cols-[minmax(0,1fr)_18rem]">
						<Skeleton class="aspect-video w-full rounded-md" />
						<Skeleton class="h-[34rem] w-full rounded-md" />
					</div>
				</div>
			{:else if mode === 'stories'}
				<KeepStories
					events={storyModeEvents.map(withWorkflow)}
					{workflow}
					{workflowIdentity}
					onopen={workflowIdentity || bookmarksAvailable
						? (event) => void openWorkflowDetail(event)
						: undefined}
					{dates}
					{selectedDate}
					timeZone={activeTimeZone}
					ondate={changeDate}
					onseek={openTimestamp}
				/>
			{:else if mode === 'swimlanes'}
				<KeepSwimlanes
					{cameras}
					selectedCameraId={cameraId}
					date={selectedDate}
					anchorMs={swimlaneAnchorMs}
					{playheadMs}
					timeZone={activeTimeZone}
					onselect={selectSwimlane}
				/>
			{:else if mode === 'timelapse'}
				{#if loading && selected === null}
					<div class="rounded-md border border-hairline bg-surface p-4 text-xs text-text-muted">
						Loading recorded stream…
					</div>
				{:else}
					<TimelapseReview
						sourceId={cameraId}
						sourceName={selectedCamera?.name ?? cameraId}
						streamId={selected?.stream ?? stream}
						anchorMs={playheadMs}
						timeZone={activeTimeZone}
						onseek={openTimestamp}
					/>
				{/if}
			{:else if mode === 'export'}
				<div class="space-y-3">
					{#key exportKey}
						<KeepExportPanel
							sourceId={cameraId}
							sourceName={selectedCamera?.name ?? cameraId}
							segment={selected}
							bitrateKbps={selectedBitrateKbps}
							rangeStartMs={exportRangeStartMs}
							rangeEndMs={exportRangeEndMs}
							timeZone={activeTimeZone}
							event={exportSeedEvent ? withWorkflow(exportSeedEvent) : null}
						/>
					{/key}
				</div>
			{:else}
				<div
					data-keep-timeline-layout
					class="grid h-full min-h-0 items-start gap-4 overflow-hidden lg:grid-cols-[minmax(0,1fr)_18rem]"
				>
					<section
						bind:this={recordedPlayer}
						data-keep-player
						data-recording-requested-variant={requestedPlaybackVariant}
						data-recording-selected-variant={selectedPlaybackVariant ?? undefined}
						data-recording-fallback-variant={selectedFallbackStream ?? undefined}
						data-recording-selection-reason={selectedPlaybackReason}
						data-recording-startup-phase={playbackStartupPhase}
						data-recording-empty-notice={emptyPlaybackNotice}
						data-recording-content-type={playbackContentType ?? undefined}
						data-recording-rejected-variants={rejectedStreams
							.map((candidate) => `${candidate.stream}:${candidate.encoding}`)
							.join(',') || undefined}
						data-keyboard-shuttle-direction={shuttleDirection}
						data-keyboard-shuttle-speed={shuttleSpeed}
						data-keyboard-playing={playing}
						data-recording-playhead-ms={playheadMs}
						data-camera-transition={cameraSwitchPending
							? 'loading'
							: cameraSwitchAnimating
								? 'entering'
								: 'idle'}
						data-camera-transition-direction={cameraSwitchDirection === 1 ? 'next' : 'previous'}
						class="flex min-h-0 min-w-0 flex-col gap-3 lg:h-full"
						aria-label="Recorded video player"
					>
						<div class="keep-media-stage relative flex min-h-0 flex-1 flex-col">
							{@render archiveNotice()}
							<div
								data-keep-media-frame
								inert={mobilePortrait && emptyPlaybackNotice}
								class="relative aspect-video overflow-hidden rounded-md bg-black ring-1 ring-black/10 lg:aspect-auto lg:min-h-0 lg:flex-1"
							>
								{#if selected && playbackUrl}
									<FocusedMediaViewport
										mediaKey={`${cameraId}:${selected.url}`}
										aspectRatio={decodedVideoHeight > 0
											? decodedVideoWidth / decodedVideoHeight
											: 16 / 9}
										controlsPosition="top-left"
										floatingToolbar
									>
										{#key storedPlayback?.id ?? selected.url}
											<!-- svelte-ignore a11y_media_has_caption (security camera recordings do not include caption tracks) -->
											<video
												bind:this={video}
												bind:videoWidth={decodedVideoWidth}
												bind:videoHeight={decodedVideoHeight}
												bind:volume={playbackVolume}
												tabindex="-1"
												playsinline
												muted={scrubbing || playbackMuted}
												preload="auto"
												src={playbackUrl}
												class="size-full object-contain {cameraSwitchAnimating
													? cameraSwitchDirection === 1
														? 'camera-switch-enter-next'
														: 'camera-switch-enter-previous'
													: ''}"
												onloadedmetadata={applyPendingSeek}
												ondurationchange={applyPendingSeek}
												onprogress={() => {
													if (pendingSeekSeconds !== null) applyPendingSeek();
													alignVideoToBufferedStart();
													bridgeBufferedGap();
												}}
												onloadeddata={handlePlayerLoadedData}
												oncanplay={() => {
													if (pendingSeekSeconds !== null) applyPendingSeek();
													if (videoHasDecodedFrame()) handlePlayerLoadedData();
												}}
												onseeked={() => {
													if (pendingSeekSeconds !== null) applyPendingSeek();
													clearStillPreview();
												}}
												ontimeupdate={updatePlayhead}
												onwaiting={bridgeBufferedGap}
												onstalled={bridgeBufferedGap}
												onended={handleEnded}
												onplay={handlePlay}
												onpause={handlePause}
												onratechange={updatePlaybackRate}
												onvolumechange={updateMutedPreference}
												onerror={handlePlayerError}
											></video>
											{#if storedPlayback?.canStepExactly}
												<canvas
													bind:this={frameCanvas}
													hidden={!selectedPicture || frames.revealingPicture}
													aria-label="Selected recorded picture"
													class="pointer-events-none absolute inset-0 z-10 size-full bg-black object-contain"
												></canvas>
											{/if}
										{/key}
										{#if stillPreviewBitmap}
											<canvas
												bind:this={scrubPreviewCanvas}
												data-keep-scrub-preview
												aria-hidden="true"
												class="pointer-events-none absolute inset-0 z-10 size-full bg-black object-contain"
											></canvas>
										{:else if stillPreviewUrl}
											<img
												src={stillPreviewUrl}
												alt=""
												class="pointer-events-none absolute inset-0 z-10 size-full bg-black object-contain"
											/>
										{/if}
										{#if cameraSwitchFrameUrl}
											<img
												src={cameraSwitchFrameUrl}
												alt=""
												data-camera-switch-frame
												class="pointer-events-none absolute inset-0 z-10 size-full bg-black object-contain"
											/>
										{/if}
									</FocusedMediaViewport>
									<span
										data-camera-name
										class="pointer-events-none absolute right-3 bottom-3 z-20 max-w-[calc(100%-1.5rem)] truncate rounded-sm bg-black/72 px-2 py-1 text-xs font-semibold text-white shadow-sm backdrop-blur-sm"
										>{selectedCamera?.name ?? selectedCamera?.id ?? cameraId}</span
									>
									{#if decodedQualityBadge}
										<span
											data-recording-quality
											class="pointer-events-none absolute bottom-3 left-3 z-20 rounded-sm bg-black/72 px-2 py-1 font-mono text-[10px] leading-tight font-medium tracking-wide text-white/90 shadow-sm backdrop-blur-sm"
										>
											{decodedQualityBadge}
										</span>
									{/if}
									{#if playbackStartupPhase !== 'first-frame' && !playerError && !stillPreviewUrl && !stillPreviewBitmap && !cameraSwitchFrameUrl && coldSeekTimestampMs === null}
										<div
											data-keep-startup-overlay
											class="pointer-events-none absolute inset-0 z-10 flex items-center justify-center bg-black/45 px-4 text-center text-xs font-medium text-white"
										>
											Loading first frame…
										</div>
									{/if}
								{:else if selected}
									<div class="flex aspect-video items-center justify-center text-sm text-zinc-400">
										Loading recording…
									</div>
								{:else if playbackExplicitlyClosed}
									<div
										class="flex aspect-video items-center justify-center p-4 text-center text-sm text-text-muted"
									>
										Playback closed. Select footage on the timeline to open it again.
									</div>
								{:else if playbackStartupPhase === 'opening'}
									<div
										class="flex aspect-video items-center justify-center text-sm text-text-muted"
									>
										Loading recording…
									</div>
								{:else}
									<div class="flex aspect-video items-center justify-center text-sm text-zinc-400">
										No recordings for this date and stream.
									</div>
								{/if}
								{#if coldSeekTimestampMs !== null && coldSeekElapsedMs >= 400}
									<ColdSeekState
										timestampLabel={formatTime(coldSeekTimestampMs)}
										elapsedMs={coldSeekElapsedMs}
										detail="The current frame stays until the requested recording arrives"
										overlay
										class="absolute inset-0 z-30"
									/>
								{/if}
							</div>
						</div>

						{@render playbackMessages()}

						{#if selectedOperationalEvent}
							<OperationalEventDetail
								event={selectedOperationalEvent}
								timeZone={activeTimeZone}
								onclose={() => (selectedOperationalEventId = null)}
							/>
						{/if}

						<RecordedPlaybackControls
							timeZone={activeTimeZone}
							onframe={storedPlayback?.canStepExactly && mode === 'timeline'
								? stepRecordedPicture
								: undefined}
							frameDisabled={Boolean(coldPicture || frameResume) ||
								frames.unsupported ||
								playing ||
								scrubbing ||
								(frames.displayedNs === undefined && !frames.selection)}
							frameTimeNs={selectedPicture?.storedTimeNs}
							frameSourceTimeNs={selectedPicture?.presentationTimeNs}
							frameNotice={frames.notice}
							frameLoading={frames.busy || Boolean(frameResume)}
							onoptions={mobilePortrait ? () => openMobilePanel('playback') : undefined}
							playing={playing || Boolean(frameResume) || frames.resumingPlayback}
							muted={playbackMuted}
							volume={playbackVolume}
							rate={playbackRate}
							positionSeconds={selected && playheadMs !== null
								? Math.max(0, (playheadMs - selected.start_time_ms) / 1_000)
								: 0}
							durationSeconds={selected
								? Math.max(
										selected.duration_ms,
										playheadMs !== null ? playheadMs - selected.start_time_ms : 0
									) / 1_000
								: 0}
							disabled={!video || scrubbing}
							fullscreenTarget={recordedPlayer}
							ontoggleplay={toggleTransport}
							ontogglemute={togglePlaybackMute}
							onskip={skip}
							onseek={(seconds) => {
								if (!selected) return;
								seekToTimestamp(
									Math.min(selected.end_time_ms - 1, selected.start_time_ms + seconds * 1_000),
									playing
								);
							}}
							onvolumechange={(volume) => (playbackVolume = volume)}
							onratechange={setPlaybackSpeed}
						/>
						{#if recordedAudio && selectedCameraHasAudio && !mobilePortrait}
							<Button
								variant="outline"
								class="min-h-11 self-start text-xs"
								disabled={scrubbing || audioPreviewBusy}
								onclick={openRecordedAudioPreview}
								>Recorded audio preview{recordedAudio.preview ? ' · Active' : ''}</Button
							>
						{/if}
					</section>

					{#if mobilePortrait}
						<HorizontalTimeline
							segments={orderedSegments}
							{events}
							selectedUrl={selected?.url ?? null}
							{playheadMs}
							exactPicture={!!frames.selection}
							{dayStartMs}
							{dayEndMs}
							timeZone={activeTimeZone}
							followRequest={timelineFollowRequest}
							loading={timelineRepository.loading}
							onSeek={seekToTimestamp}
							onEventPreview={(event) => void previewEvent(event)}
							onScrubStart={beginTimelineScrub}
							onScrub={moveTimelineScrub}
							onScrubEnd={(timestampMs) => void finishTimelineScrub(timestampMs)}
							onScrubCancel={cancelTimelineScrub}
							onViewportChange={handleTimelineViewport}
						/>
					{:else}
						<VerticalTimeline
							segments={orderedSegments}
							{events}
							availableEventTypes={selectedCamera?.event_types}
							selectedUrl={selected?.url ?? null}
							{playheadMs}
							{dayStartMs}
							{dayEndMs}
							timeZone={activeTimeZone}
							followRequest={timelineFollowRequest}
							loading={timelineRepository.loading}
							onSeek={seekToTimestamp}
							onEventPreview={(event) => void previewEvent(event)}
							onScrubStart={beginTimelineScrub}
							onScrub={moveTimelineScrub}
							onScrubEnd={(timestampMs) => void finishTimelineScrub(timestampMs)}
							onScrubCancel={cancelTimelineScrub}
							onViewportChange={handleTimelineViewport}
						/>
					{/if}
				</div>
			{/if}
		</div>
	</div>

	{#if selectedWorkflowEvent && selectedCamera && (workflowIdentity || bookmarksAvailable)}
		<button
			type="button"
			class="fixed inset-0 z-[80] cursor-default bg-black/55"
			aria-label="Close event detail backdrop"
			onclick={() => (selectedWorkflowEvent = null)}
		></button>
		<EventDetailDrawer
			sharingController={guestRangeSupported ? controlClient : undefined}
			record={{ camera: selectedCamera, event: withWorkflow(selectedWorkflowEvent) }}
			{workflow}
			{workflowIdentity}
			timeZone={activeTimeZone}
			onclose={() => (selectedWorkflowEvent = null)}
		/>
	{:else if workflow.error}
		<div class="fixed right-4 bottom-4 left-4 z-50 bg-surface">
			<EventWorkflowNotice {workflow} />
		</div>
	{/if}
{/if}

<style>
	@media (max-width: 47.999rem) and (orientation: portrait) {
		.keep-view {
			display: flex;
			flex-direction: column;
			padding-bottom: 0.25rem;
		}
		.keep-command-bar {
			flex-shrink: 0;
		}
		.keep-view-content {
			flex: 1;
		}
		.keep-view-content:has(> [data-keep-timeline-layout]) {
			overflow-y: hidden;
		}
		[data-keep-timeline-layout] {
			display: flex;
			height: 100%;
			min-height: 0;
			flex-direction: column;
			gap: 0.5rem;
			overflow: hidden;
		}
		[data-keep-timeline-layout] > :global(*) {
			width: 100%;
			flex-shrink: 0;
		}
		[data-keep-timeline-layout] > [data-keep-player] {
			min-height: 0;
			flex: 1 1 0%;
			overflow-y: auto;
		}
		.keep-media-stage {
			display: grid;
			grid-template-columns: minmax(0, 1fr);
		}
		.keep-media-stage > [data-keep-media-frame],
		.keep-media-stage > :global([data-stored-playback-notice]) {
			grid-row: 1;
			grid-column: 1;
		}
		.keep-media-stage > [data-keep-media-frame] {
			z-index: 0;
		}
		.keep-media-stage > :global([data-stored-playback-notice]) {
			z-index: 25;
		}
	}

	@media (min-width: 64rem) {
		.keep-media-stage > :global(section[data-stored-playback-notice]) {
			position: absolute;
			inset: 0;
			z-index: 25;
			display: flex;
			flex-direction: column;
			justify-content: center;
			overflow-y: auto;
		}
	}

	@media (max-width: 63.999rem) {
		.keep-media-stage {
			display: grid;
			grid-template-columns: minmax(0, 1fr);
		}
		.keep-media-stage > [data-keep-media-frame],
		.keep-media-stage > :global([data-stored-playback-notice]) {
			grid-row: 1;
			grid-column: 1;
		}
		.keep-media-stage > [data-keep-media-frame] {
			z-index: 0;
		}
		.keep-media-stage > :global([data-stored-playback-notice]) {
			z-index: 25;
		}
	}

	[data-keep-player]:fullscreen {
		display: flex;
		width: 100%;
		height: 100%;
		padding: 1rem;
		background: var(--background);
	}

	[data-keep-player]:fullscreen .keep-media-stage,
	[data-keep-player]:fullscreen .keep-media-stage > [data-keep-media-frame] {
		min-height: 0;
		flex: 1;
		aspect-ratio: auto;
	}

	@media (min-width: 48rem) {
		.keep-view {
			display: grid;
			grid-template-columns: minmax(0, 1fr);
			grid-template-rows: 2.25rem minmax(0, 1fr);
			gap: 0.5rem;
		}

		.keep-command-bar {
			display: flex;
			min-width: 0;
			height: 2.25rem;
			align-items: center;
			gap: 0.5rem;
			overflow-x: hidden;
			overflow-y: hidden;
		}

		.keep-command-primary,
		.keep-command-secondary {
			display: flex;
			min-width: 0;
			align-items: center;
			gap: 0.375rem;
		}

		.keep-command-primary {
			flex-shrink: 0;
		}

		.keep-command-primary [data-keep-mode-switcher] {
			display: flex;
		}

		.keep-command-primary [data-keep-mode-switcher] > :global(*) {
			min-width: 0;
			justify-content: center;
			padding-inline: 0.25rem;
		}

		.keep-command-secondary {
			margin-left: auto;
		}

		.keep-command-secondary :global([data-camera-switcher] > span),
		.keep-command-secondary [data-keep-date-control] > span,
		.keep-command-secondary [data-keep-quality-control] > label {
			display: none;
		}

		.keep-command-secondary :global([data-camera-switcher]) {
			width: clamp(8.5rem, calc(24vw - 5.5rem), 18.5rem);
		}

		.keep-command-secondary [data-keep-date-control] {
			width: auto;
			min-width: 10.25rem;
			flex-shrink: 0;
		}

		.keep-command-secondary [data-keep-date-control] > div {
			width: 100%;
		}

		.keep-command-secondary [data-keep-date-control] > div > :global(button) {
			width: 1.75rem;
			height: 2.125rem;
		}

		.keep-command-secondary [data-keep-date-control] > div > label {
			min-width: 0;
			gap: 0.25rem;
			padding-inline: 0.25rem;
			overflow: hidden;
		}

		.keep-command-secondary [data-keep-date-control] > div > label > :global(svg) {
			display: none;
		}

		.keep-command-secondary [data-keep-date-control] select {
			width: 100%;
			min-width: 0;
			text-overflow: ellipsis;
		}

		.keep-command-secondary [data-keep-quality-control] {
			width: auto;
			min-width: 6.25rem;
			flex-shrink: 0;
		}

		.keep-command-secondary :global([data-display-timezone-pill]) {
			gap: 0.25rem;
		}

		.keep-command-secondary :global([data-display-timezone-mode-button]) {
			padding-inline: 0.375rem;
		}

		.keep-view-content {
			min-width: 0;
			min-height: 0;
			overflow-y: hidden;
		}
	}

	[data-keep-media-frame] :global([data-digital-zoom-controls]) {
		background: rgb(14 17 20 / 0.68);
		color: #f8fafc;
		border: 1px solid rgb(255 255 255 / 0.16);
		backdrop-filter: blur(6px);
	}

	[data-keep-media-frame] :global([data-digital-zoom-controls] button) {
		color: #f8fafc;
	}

	[data-keep-media-frame] :global([data-digital-zoom-controls] .text-text-muted) {
		color: #e2e8f0;
	}

	@media (max-width: 47.999rem) {
		[data-keep-media-frame] :global([data-digital-zoom-controls]) {
			margin: 0.375rem;
			padding: 0.125rem 0.25rem;
		}
	}

	@media (48rem <= width < 64rem) {
		.keep-view {
			grid-template-rows: 5rem minmax(0, 1fr);
		}

		.keep-command-bar {
			height: 5rem;
			flex-direction: column;
			align-items: stretch;
			justify-content: space-between;
		}

		.keep-command-primary,
		.keep-command-secondary {
			height: 2.25rem;
			flex-shrink: 0;
		}

		.keep-command-secondary {
			margin-left: 0;
		}

		.keep-command-secondary :global([data-camera-switcher]) {
			flex: 1;
		}
	}

	@media (min-width: 64rem) {
		.keep-command-secondary {
			gap: 0.25rem;
		}

		.keep-command-secondary :global([data-camera-switcher]) {
			width: auto;
			min-width: 6.5rem;
			max-width: 19rem;
			flex: 1 1 8rem;
		}

		.keep-command-secondary [data-keep-date-control] {
			min-width: 8rem;
		}

		.keep-command-secondary [data-keep-quality-control] {
			min-width: 4.75rem;
		}

		.keep-command-secondary :global([data-display-timezone-badge]) {
			position: absolute;
			width: 1px;
			height: 1px;
			padding: 0;
			margin: -1px;
			overflow: hidden;
			clip-path: inset(50%);
			white-space: nowrap;
			border: 0;
		}
	}

	@media (min-width: 80rem) {
		.keep-command-secondary {
			gap: 0.375rem;
		}

		.keep-command-secondary :global([data-camera-switcher]) {
			min-width: 16.5rem;
			width: clamp(16.5rem, 23vw, 19rem);
			flex: 0 1 auto;
		}

		.keep-command-secondary [data-keep-date-control] {
			min-width: 10.25rem;
		}

		.keep-command-secondary [data-keep-quality-control] {
			min-width: 6.25rem;
		}

		.keep-command-secondary :global([data-display-timezone-badge]) {
			position: static;
			width: auto;
			height: auto;
			padding-inline: 0.375rem;
			margin: 0;
			overflow: visible;
			clip-path: none;
		}
	}

	.camera-switch-enter-next {
		animation: camera-switch-enter-next 180ms cubic-bezier(0.22, 1, 0.36, 1) both;
	}

	.camera-switch-enter-previous {
		animation: camera-switch-enter-previous 180ms cubic-bezier(0.22, 1, 0.36, 1) both;
	}

	@keyframes camera-switch-enter-next {
		from {
			opacity: 0;
			transform: translate3d(8px, 0, 0);
		}
		to {
			opacity: 1;
			transform: translate3d(0, 0, 0);
		}
	}

	@keyframes camera-switch-enter-previous {
		from {
			opacity: 0;
			transform: translate3d(-8px, 0, 0);
		}
		to {
			opacity: 1;
			transform: translate3d(0, 0, 0);
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.camera-switch-enter-next,
		.camera-switch-enter-previous {
			animation-name: camera-switch-enter-fade;
			animation-duration: 120ms;
		}

		@keyframes camera-switch-enter-fade {
			from {
				opacity: 0;
			}
			to {
				opacity: 1;
			}
		}
	}
</style>
