<script lang="ts">
	import { afterNavigate, goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { navigating, page } from '$app/state';
	import { onDestroy, onMount, tick, untrack } from 'svelte';
	import { useControlClient } from '$lib/control-context';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import {
		civilDateForTimestamp,
		civilDayBounds,
		formatFullTimestamp,
		formatTimeZoneBadge,
		isUtcTimeZone,
		parseCivilDateYmd
	} from '$lib/display-timezone';
	import DisplayTimeZonePill from '$lib/components/DisplayTimeZonePill.svelte';
	import { capabilityActions } from '$lib/capability-actions';
	import {
		CANONICAL_DETECTION_TYPES,
		detectionLabel,
		normalizeDetectionType,
		supportedDetectionSet
	} from '$lib/detections';
	import { useCapabilityState } from '$lib/capability-context';
	import { decodeEventKeyframePreview } from '$lib/event-keyframe-preview';
	import EventDetailDrawer from '$lib/components/EventDetailDrawer.svelte';
	import EventNoResultsState from '$lib/components/EventNoResultsState.svelte';
	import EventResultCard from '$lib/components/EventResultCard.svelte';
	import EventWorkflowControls from '$lib/components/EventWorkflowControls.svelte';
	import EventWorkflowNotice from '$lib/components/EventWorkflowNotice.svelte';
	import EventBookmarkLibrary from '$lib/components/EventBookmarkLibrary.svelte';
	import EventExpressionBuilder from '$lib/components/EventExpressionBuilder.svelte';
	import SavedSearchControls from '$lib/components/SavedSearchControls.svelte';
	import {
		commonFiltersToExpression,
		decodeExpressionUrlParam,
		defaultExpressionPredicate,
		encodeExpressionUrlParam,
		EVENT_SEARCH_ADVANCED_CAPABILITY,
		EVENT_SEARCH_SEMANTIC_CAPABILITY,
		expressionToCommonFilters,
		summarizeEventExpression,
		validateEventExpression,
		type EventExpressionNode
	} from '$lib/event-expression';
	import BookmarkIcon from '@lucide/svelte/icons/bookmark';
	import { EventWorkflow } from '$lib/event-workflow.svelte';
	import {
		EVENT_WORKFLOW_CAPABILITY,
		eventWorkflowKey,
		type EventReviewFilter,
		type EventWorkflowCounts,
		type EventWorkflowIdentity
	} from '$lib/event-workflow';
	import CheckCheckIcon from '@lucide/svelte/icons/check-check';
	import XIcon from '@lucide/svelte/icons/x';
	import {
		EVENT_BROWSER_PAGE_SIZE,
		activeEventBrowserPreset,
		eventBrowserPresetRange,
		eventBrowserQueryBounds,
		eventBrowserRecordKey,
		eventBrowserSearchParams,
		eventFilterSummary,
		eventKeepSearchParams,
		parseEventBrowserFilters,
		shiftEventBrowserDate,
		type EventBrowserFilters,
		type EventBrowserRecord,
		type EventBrowserWindowPreset,
		type EventImageFilter,
		type EventPreviewState
	} from '$lib/event-browser';
	import type {
		EventPlannerDiagnostics,
		EventPreviewHit,
		EventPreviewKeyframe,
		EventPreviewPage,
		EventSemanticSummary,
		SavedEventSearch
	} from '$lib/control-client';
	import type { CameraListItem, RecordingEvent } from '$lib/types';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import BarChart3Icon from '@lucide/svelte/icons/bar-chart-3';
	import SearchIcon from '@lucide/svelte/icons/search';
	import SlidersHorizontalIcon from '@lucide/svelte/icons/sliders-horizontal';

	const LIVE_REFRESH_INTERVAL_MS = 5_000;
	const SEARCH_DEBOUNCE_MS = 250;
	const MAX_EVENT_KEYFRAME_BYTES = 4 * 1_048_576;
	const MAX_RETAINED_PAGE_TOKENS = 32;
	const MAX_EVENT_PREVIEW_CACHE = 96;
	const eventKinds = ['all', ...CANONICAL_DETECTION_TYPES, 'story'] as const;
	const imageFilters: readonly { value: EventImageFilter; label: string }[] = [
		{ value: 'all', label: 'Any image' },
		{ value: 'with', label: 'With image' },
		{ value: 'without', label: 'No image' }
	];
	const controlClient = useControlClient();
	const appearance = useOptionalAppearanceState();
	let activeTimeZone = $derived(appearance?.displayTimeZone ?? 'UTC');
	const capabilities = useCapabilityState();
	const workflow = new EventWorkflow(controlClient);
	let workflowIdentity = $state.raw<EventWorkflowIdentity | null>(null);
	let workflowCounts = $state.raw<EventWorkflowCounts | null>(null);
	let bookmarkLibraryOpen = $state(false);
	let advancedOpen = $state(false);
	let advancedDraft = $state.raw<EventExpressionNode>({
		op: 'and',
		children: [{ op: 'predicate', predicate: defaultExpressionPredicate() }]
	});
	let activeExpression = $state.raw<EventExpressionNode | null>(null);
	let activeSavedSearchId = $state<string | null>(null);
	let savedSearches = $state.raw<SavedEventSearch[]>([]);
	let savedSearchBusy = $state(false);
	let savedSearchError = $state<string | null>(null);
	let normalizedSummary = $state<string | null>(null);
	let semanticSummary = $state.raw<EventSemanticSummary | null>(null);
	let plannerDiagnostics = $state.raw<EventPlannerDiagnostics | null>(null);
	let advancedSupported = $derived(capabilities.supports(EVENT_SEARCH_ADVANCED_CAPABILITY));
	let semanticSupported = $derived(capabilities.supports(EVENT_SEARCH_SEMANTIC_CAPABILITY));
	let advancedDraftValid = $derived(validateEventExpression(advancedDraft) === null);
	let workflowCountsController: AbortController | null = null;
	let resultsScroll = $state<HTMLDivElement | null>(null);
	let restoredHref: string | null = null;

	const initialTimeZone = untrack(() => activeTimeZone);
	const initialToday = civilDateForTimestamp(Date.now(), initialTimeZone);
	const initialFilters = parseEventBrowserFilters(page.url.searchParams, initialToday);
	let cameras = $state.raw<CameraListItem[]>([]);
	let records = $state.raw<EventBrowserRecord[]>([]);
	let filters = $state.raw<EventBrowserFilters>(initialFilters);
	let selectedKey = $state<string | null>(null);
	let focusedKey = $state<string | null>(null);
	let loading = $state(true);
	let refreshing = $state(false);
	let mobileFiltersOpen = $state(false);
	let refreshDelayed = $state(false);
	let nowMs = $state(Date.now());
	let currentDate = $derived(civilDateForTimestamp(nowMs, activeTimeZone));
	let previousActiveTimeZone: string | null = null;
	let filterZoneBadge = $derived.by(() => {
		if (isUtcTimeZone(activeTimeZone)) return 'UTC';
		const referenceMs = parseCivilDateYmd(filters.date)
			? civilDayBounds(filters.date, activeTimeZone).startMs
			: nowMs;
		return formatTimeZoneBadge(referenceMs, activeTimeZone);
	});
	let liveRollingPreset = $state<Exclude<EventBrowserWindowPreset, 'day'> | null>(
		(() => {
			const preset = activeEventBrowserPreset(initialFilters, nowMs);
			return preset === 'day' ? null : preset;
		})()
	);
	let allowDeepLinkDateFallback = false;
	let destroyed = false;
	let error = $state<string | null>(null);
	let requestVersion = 0;
	let loadController: AbortController | null = null;
	let refreshController: AbortController | null = null;
	let previewQueue: EventBrowserRecord[] = [];
	let activePreviewCount = 0;
	const previewKeys = new Set<string>();
	const previewControllers = new Map<string, AbortController>();
	const eventPreviewCache = new Map<string, { url: string; blob?: Blob }>();
	const cachedPreviewUrls = new Set<string>();
	let previewStates = $state.raw<Record<string, EventPreviewState>>({});
	const maxConcurrentPreviews = 2;
	let pageTokens = $state.raw<string[]>(['']);
	let pageTokenBase = $state(0);
	let pageIndex = $state(0);
	let nextPageToken = $state('');
	let loadingEarlier = $state(false);
	let searchTimer: number | undefined;
	let selectedIdentity = $state<{ eventId: string; cameraId: string } | null>(null);
	let selectedDetachedRecord = $state.raw<EventBrowserRecord | null>(null);
	let selectionError = $state<string | null>(null);
	let recoveryNotice = $state<string | null>(null);
	let exportedEventIds = $state.raw<ReadonlySet<string>>(new Set());
	let eventContextActions = $state.raw<{
		record: EventBrowserRecord;
		x: number;
		y: number;
	} | null>(null);
	let eventLongPressTimer: ReturnType<typeof setTimeout> | null = null;
	let eventLongPressOrigin: { x: number; y: number } | null = null;
	let eventLongPressRecord: EventBrowserRecord | null = null;
	let suppressEventCardClick = false;
	type EventPageState = {
		eventPageToken?: string;
		eventPageTokens?: string[];
		eventPageTokenBase?: number;
		eventPageIndex?: number;
		eventScrollY?: number;
		eventResultsScrollTop?: number;
		eventWorkflowActor?: string;
		eventWorkflowSelection?: { sourceId: string; eventId: string }[];
	};

	let noResultsSuggestion = $state<{
		label: string;
		update: Partial<EventBrowserFilters>;
	} | null>(null);
	let activeWindowPreset = $derived(liveRollingPreset ?? activeEventBrowserPreset(filters, nowMs));
	let hasExplicitRange = $derived(
		typeof filters.rangeStartMs === 'number' &&
			typeof filters.rangeEndMs === 'number' &&
			filters.rangeStartMs < filters.rangeEndMs
	);
	let isLiveWindow = $derived(
		(!hasExplicitRange && filters.date === currentDate) ||
			liveRollingPreset !== null ||
			(activeWindowPreset !== 'day' &&
				typeof filters.rangeEndMs === 'number' &&
				nowMs - filters.rangeEndMs <= 10 * 60_000)
	);
	let isToday = $derived(!hasExplicitRange && filters.date === currentDate);
	let previousDayDate = $derived(shiftEventBrowserDate(filters.date, -1, activeTimeZone, nowMs));
	let canStepNextDay = $derived(!hasExplicitRange && filters.date < currentDate);
	let convertibleCommonFilters = $derived(expressionToCommonFilters(advancedDraft, filters));
	let visibleRecords = $derived(records.map(workflowRecord));
	let visibleWorkflowStates = $derived(
		visibleRecords.flatMap((record) => (record.event.workflow ? [record.event.workflow] : []))
	);
	let visibleResultStart = $derived(
		records.length === 0 ? 0 : pageIndex * EVENT_BROWSER_PAGE_SIZE + 1
	);
	let visibleResultEnd = $derived(pageIndex * EVENT_BROWSER_PAGE_SIZE + records.length);
	let selectedRecord = $derived(
		selectedKey === null
			? null
			: (records.find((record) => eventBrowserRecordKey(record) === selectedKey) ??
					(selectedDetachedRecord && eventBrowserRecordKey(selectedDetachedRecord) === selectedKey
						? selectedDetachedRecord
						: null))
	);

	$effect(() => {
		const selectedEventId = selectedRecord?.event.id ?? null;
		if (
			selectedEventId === null ||
			!capabilities.supports(capabilityActions.exportMoment.capability)
		) {
			return;
		}
		let active = true;
		void controlClient.listExports().then(
			(jobs) => {
				if (!active) return;
				exportedEventIds = new Set(
					jobs
						.filter(
							(job) =>
								job.status === 'ready' &&
								job.eventSeed !== null &&
								(job.expiresAtMs === null || job.expiresAtMs > Date.now())
						)
						.map((job) => job.eventSeed!.eventId)
				);
			},
			() => {
				if (active) exportedEventIds = new Set();
			}
		);
		return () => {
			active = false;
		};
	});
	$effect(() => {
		const tz = activeTimeZone;
		if (previousActiveTimeZone === null) {
			previousActiveTimeZone = tz;
			return;
		}
		if (previousActiveTimeZone === tz) return;
		const prevTz = previousActiveTimeZone;
		previousActiveTimeZone = tz;
		untrack(() => {
			if (destroyed || hasExplicitRange) return;
			const referenceNowMs = Date.now();
			nowMs = referenceNowMs;
			if (filters.date === civilDateForTimestamp(referenceNowMs, prevTz)) {
				const nextToday = civilDateForTimestamp(referenceNowMs, tz);
				if (nextToday !== filters.date) {
					filters = { ...filters, date: nextToday };
					syncUrl('replace');
				}
			}
			if (cameras.length > 0) {
				void loadFirstPage();
			}
		});
	});

	let availableTypes = $derived(
		[...new Set(records.map((record) => record.event.kind.toLocaleLowerCase()))].toSorted()
	);
	let supportedKinds = $derived(supportedDetectionSet(cameras, filters.cameraId));
	let noResultsClauses = $derived.by(() => {
		const update = noResultsSuggestion?.update ?? {};
		const constrains = (key: keyof EventBrowserFilters) =>
			Object.prototype.hasOwnProperty.call(update, key);
		const cameraName = cameras.find((camera) => camera.id === filters.cameraId)?.name;
		const hasExplicitRange =
			typeof filters.rangeStartMs === 'number' &&
			typeof filters.rangeEndMs === 'number' &&
			filters.rangeStartMs < filters.rangeEndMs;
		return [
			hasExplicitRange
				? {
						label: isUtcTimeZone(activeTimeZone)
							? `range:${new Date(filters.rangeStartMs!).toISOString()}..${new Date(filters.rangeEndMs!).toISOString()}`
							: `range:${formatFullTimestamp(filters.rangeStartMs!, activeTimeZone)}..${formatFullTimestamp(filters.rangeEndMs!, activeTimeZone)}`,
						constraining: constrains('rangeStartMs')
					}
				: null,
			!hasExplicitRange && filters.startTime
				? {
						label: `from:${filters.startTime} ${filterZoneBadge}`,
						constraining: constrains('startTime')
					}
				: null,
			!hasExplicitRange && filters.endTime
				? { label: `to:${filters.endTime} ${filterZoneBadge}`, constraining: constrains('endTime') }
				: null,
			filters.cameraId
				? {
						label: `camera:${cameraName ?? filters.cameraId}`,
						constraining: constrains('cameraId')
					}
				: filters.cameraIds && filters.cameraIds.length > 0
					? {
							label: `cameras:${filters.cameraIds.length}`,
							constraining: constrains('cameraIds')
						}
					: null,
			filters.type ? { label: `type:${filters.type}`, constraining: constrains('type') } : null,
			filters.source
				? { label: `source:${filters.source}`, constraining: constrains('source') }
				: null,
			filters.missingZone
				? { label: 'zone:missing', constraining: constrains('missingZone') }
				: filters.zone
					? { label: `zone:${filters.zone}`, constraining: constrains('zone') }
					: null,
			filters.confidenceBand
				? {
						label: `confidence-band:${filters.confidenceBand}`,
						constraining: constrains('confidenceBand')
					}
				: null,
			filters.minimumConfidence === null
				? null
				: {
						label: `confidence:≥${filters.minimumConfidence}`,
						constraining: constrains('minimumConfidence')
					},
			filters.image === 'all'
				? null
				: { label: `image:${filters.image}`, constraining: constrains('image') },
			filters.query ? { label: `query:${filters.query}`, constraining: constrains('query') } : null,
			!hasExplicitRange ? { label: filters.date } : null
		].filter((clause): clause is { label: string; constraining?: boolean } => clause !== null);
	});

	onMount(() => {
		destroyed = false;
		if (!navigating.to) restoreNavigation();
		const stopAccess = controlClient.onAccessState((access) => {
			if (destroyed) return;
			if (!access.session) {
				workflow.setActor('');
				workflowIdentity = null;
				workflowCounts = null;
			} else if (capabilities.supports(EVENT_WORKFLOW_CAPABILITY)) initializeWorkflow();
		});
		const refreshTimer = window.setInterval(() => {
			if (destroyed) return;
			const now = Date.now();
			nowMs = now;
			if (!document.hidden) void refreshRecentEvents();
		}, LIVE_REFRESH_INTERVAL_MS);
		let liveEventRefreshTimer: number | undefined;
		const stopEventSubscription =
			typeof controlClient.subscribeEvents === 'function'
				? controlClient.subscribeEvents({
						onEvent: () => {
							if (destroyed || document.hidden || !isLiveWindow || pageIndex !== 0) return;
							if (liveEventRefreshTimer !== undefined) {
								window.clearTimeout(liveEventRefreshTimer);
							}
							liveEventRefreshTimer = window.setTimeout(() => {
								liveEventRefreshTimer = undefined;
								if (!destroyed && !document.hidden) void refreshRecentEvents();
							}, 250);
						}
					})
				: undefined;
		const handleVisibilityChange = () => {
			if (destroyed || document.hidden) return;
			const now = Date.now();
			nowMs = now;
			void refreshRecentEvents();
		};
		const handlePopState = () => {
			if (destroyed) return;
			const url = new URL(window.location.href);
			restoredHref = url.href;
			allowDeepLinkDateFallback =
				!url.searchParams.has('date') &&
				!url.searchParams.has('startMs') &&
				!url.searchParams.has('endMs');
			const now = Date.now();
			nowMs = now;
			const nextFilters = parseEventBrowserFilters(url.searchParams, currentDate);
			const nextExpr = decodeExpressionUrlParam(url.searchParams.get('expr'));
			const nextSavedId = url.searchParams.get('saved')?.trim() || null;
			const currentExprParam = activeExpression ? encodeExpressionUrlParam(activeExpression) : null;
			const nextExprParam = nextExpr ? encodeExpressionUrlParam(nextExpr) : null;
			const filtersChanged =
				eventBrowserSearchParams(nextFilters).toString() !==
				eventBrowserSearchParams(filters).toString();
			const advancedChanged =
				nextExprParam !== currentExprParam || nextSavedId !== activeSavedSearchId;
			filters = nextFilters;
			const restoredPreset = activeEventBrowserPreset(nextFilters, now);
			liveRollingPreset = restoredPreset === 'day' ? null : restoredPreset;
			activeSavedSearchId = nextSavedId;
			if (nextExpr) {
				advancedOpen = true;
				advancedDraft = nextExpr;
				activeExpression = nextExpr;
			} else if (nextSavedId) {
				const matched = savedSearches.find((item) => item.searchId === nextSavedId);
				if (matched?.expression) {
					advancedOpen = true;
					advancedDraft = matched.expression;
					activeExpression = matched.expression;
				} else {
					activeExpression = null;
				}
			} else {
				activeExpression = null;
			}
			restoreSelection(url.searchParams);
			if (!filtersChanged && !advancedChanged) return;
			const state = history.state as EventPageState | null;
			pageTokens = state?.eventPageTokens ?? [''];
			pageTokenBase = Number.isInteger(state?.eventPageTokenBase)
				? Math.max(0, state!.eventPageTokenBase!)
				: 0;
			const token = state?.eventPageToken ?? '';
			const index = Number.isInteger(state?.eventPageIndex) ? state!.eventPageIndex! : 0;
			void loadPage(token, Math.max(0, index)).then(() => {
				if (typeof state?.eventScrollY === 'number') window.scrollTo({ top: state.eventScrollY });
				if (resultsScroll && typeof state?.eventResultsScrollTop === 'number')
					resultsScroll.scrollTop = state.eventResultsScrollTop;
			});
		};
		document.addEventListener('visibilitychange', handleVisibilityChange);
		window.addEventListener('popstate', handlePopState);
		return () => {
			destroyed = true;
			stopAccess();
			stopEventSubscription?.();
			workflowCountsController?.abort();
			workflow.setActor('');
			window.clearInterval(refreshTimer);
			if (liveEventRefreshTimer !== undefined) window.clearTimeout(liveEventRefreshTimer);
			if (searchTimer !== undefined) window.clearTimeout(searchTimer);
			document.removeEventListener('visibilitychange', handleVisibilityChange);
			window.removeEventListener('popstate', handlePopState);
			loadController?.abort();
			refreshController?.abort();
			cancelPreviews();
			const detachedRecords = records;
			const detachedSelection = selectedDetachedRecord;
			queueMicrotask(() => {
				releaseRecordPreviews(detachedRecords);
				if (detachedSelection) releaseEventPreview(detachedSelection);
				clearEventPreviewCache();
			});
		};
	});

	afterNavigate((navigation) => {
		if (navigation.shallow && navigation.type === 'goto') return;
		restoreNavigation();
	});

	function restoreNavigation(): void {
		if (
			destroyed ||
			window.location.pathname !== resolve('/events') ||
			restoredHref === window.location.href
		)
			return;
		restoredHref = window.location.href;
		const restoredParameters = new URL(window.location.href).searchParams;
		allowDeepLinkDateFallback =
			!restoredParameters.has('date') &&
			!restoredParameters.has('startMs') &&
			!restoredParameters.has('endMs');
		const now = Date.now();
		nowMs = now;
		filters = parseEventBrowserFilters(restoredParameters, currentDate);
		const restoredPreset = activeEventBrowserPreset(filters, now);
		liveRollingPreset = restoredPreset === 'day' ? null : restoredPreset;
		const urlExpression = decodeExpressionUrlParam(restoredParameters.get('expr'));
		const urlSavedId = restoredParameters.get('saved')?.trim() || null;
		if (urlExpression) {
			advancedOpen = true;
			advancedDraft = urlExpression;
			activeExpression = urlExpression;
		} else {
			activeExpression = null;
		}
		activeSavedSearchId = urlSavedId;
		restoreSelection(restoredParameters);
		void initialize();
	}

	async function initialize(): Promise<void> {
		try {
			cameras = await controlClient.getCameras();
			initializeWorkflow();
			if (capabilities.supports(EVENT_SEARCH_ADVANCED_CAPABILITY)) {
				await loadSavedSearches();
				if (activeSavedSearchId && !activeExpression) {
					const matched = savedSearches.find((item) => item.searchId === activeSavedSearchId);
					if (matched?.expression) {
						advancedOpen = true;
						advancedDraft = matched.expression;
						activeExpression = matched.expression;
					}
				}
			}
			const state = page.state as EventPageState;
			const restoredTokens = state.eventPageTokens?.filter(
				(token): token is string => typeof token === 'string'
			);
			const restoredIndex = Number.isInteger(state.eventPageIndex)
				? Math.max(0, state.eventPageIndex ?? 0)
				: 0;
			const restoredBase = Number.isInteger(state.eventPageTokenBase)
				? Math.max(0, state.eventPageTokenBase ?? 0)
				: 0;
			if (restoredTokens?.[restoredIndex - restoredBase] !== undefined) {
				pageTokens = restoredTokens;
				pageTokenBase = restoredBase;
				await loadPage(restoredTokens[restoredIndex - restoredBase]!, restoredIndex);
			} else {
				await loadFirstPage();
			}
			await restoreWorkflowSelection(state);
			syncUrl();
			if (typeof state.eventScrollY === 'number') {
				await tick();
				window.scrollTo({ top: state.eventScrollY });
			}
			if (resultsScroll && typeof state.eventResultsScrollTop === 'number')
				resultsScroll.scrollTop = state.eventResultsScrollTop;
		} catch (cause) {
			loadController?.abort();
			error = cause instanceof Error ? cause.message : 'Failed to load events';
		} finally {
			loading = false;
		}
	}

	async function refreshRecentEvents(): Promise<void> {
		if (
			destroyed ||
			workflow.busy ||
			!isLiveWindow ||
			pageIndex !== 0 ||
			loading ||
			loadingEarlier ||
			refreshing ||
			cameras.length === 0
		) {
			return;
		}
		const refreshVersion = requestVersion;
		const controller = new AbortController();
		refreshController = controller;
		refreshing = true;
		try {
			const now = Date.now();
			nowMs = now;
			const rollingPreset = liveRollingPreset ?? activeEventBrowserPreset(filters, now);
			const effectiveFilters =
				rollingPreset !== 'day'
					? { ...filters, ...eventBrowserPresetRange(rollingPreset, now) }
					: filters;
			const rangeUpdated = effectiveFilters !== filters;
			if (rangeUpdated) {
				filters = effectiveFilters;
			}
			const result = await queryEventPage(effectiveFilters, '', controller.signal);
			if (destroyed || controller.signal.aborted || refreshVersion !== requestVersion) return;
			const incoming = eventRecords(result.hits);
			workflowCounts = result.workflowCounts ?? null;
			const previous = records;
			records = mergeEventRecords(previous, incoming);
			nextPageToken = result.nextPageToken;
			if (rangeUpdated) syncUrl();
			await tick();
			for (const record of previous) {
				if (
					!records.some(
						(candidate) => eventBrowserRecordKey(candidate) === eventBrowserRecordKey(record)
					)
				) {
					releaseEventPreview(record);
				}
			}
			refreshDelayed = false;
		} catch {
			if (!controller.signal.aborted) refreshDelayed = true;
		} finally {
			if (refreshController === controller) refreshController = null;
			refreshing = false;
		}
	}

	function refreshEvents(): void {
		if (isLiveWindow) void refreshRecentEvents();
		else void loadPage(pageTokens[pageIndex - pageTokenBase] ?? '', pageIndex);
	}

	async function loadFirstPage(): Promise<void> {
		pageTokens = [''];
		pageTokenBase = 0;
		pageIndex = 0;
		nextPageToken = '';
		await loadPage('', 0);
	}

	async function loadPage(token: string, targetPage: number, recoverToken = true): Promise<void> {
		workflowCountsController?.abort();
		workflowCounts = null;
		loadController?.abort();
		refreshController?.abort();
		refreshController = null;
		refreshing = false;
		cancelPreviews();
		const controller = new AbortController();
		loadController = controller;
		const version = ++requestVersion;
		loading = true;
		error = null;
		selectionError = null;
		noResultsSuggestion = null;
		const detachedRecords = records;
		const detachedSelection = selectedDetachedRecord;
		records = [];
		selectedDetachedRecord = null;
		queueMicrotask(() => {
			releaseRecordPreviews(detachedRecords);
			if (detachedSelection) releaseEventPreview(detachedSelection);
		});
		try {
			const result = await queryEventPage(filters, token, controller.signal);
			if (controller.signal.aborted || version !== requestVersion) return;
			records = eventRecords(result.hits);
			workflowCounts = result.workflowCounts ?? null;
			normalizedSummary = result.normalizedSummary ?? null;
			semanticSummary = result.semanticSummary ?? null;
			plannerDiagnostics = result.diagnostics ?? null;
			pageIndex = targetPage;
			nextPageToken = result.nextPageToken;
			const relativePage = targetPage - pageTokenBase;
			pageTokens = [...pageTokens.slice(0, relativePage), token];
			if (pageTokens.length > MAX_RETAINED_PAGE_TOKENS) {
				const removed = pageTokens.length - MAX_RETAINED_PAGE_TOKENS;
				pageTokens = pageTokens.slice(removed);
				pageTokenBase += removed;
			}
			let selected = records.find((record) => eventBrowserRecordKey(record) === selectedKey);
			if (!selected && selectedIdentity) {
				const selectedPage = await queryEventPage(filters, '', controller.signal, 1, [
					selectedIdentity.eventId
				]);
				if (controller.signal.aborted || version !== requestVersion) return;
				selectedDetachedRecord =
					eventRecords(selectedPage.hits).find(
						(record) => eventBrowserRecordKey(record) === selectedKey
					) ?? null;
				if (!selectedDetachedRecord && allowDeepLinkDateFallback) {
					const endMs = Date.now();
					const startMs = endMs - 30 * 86_400_000;
					const fallbackPage = await queryEventPage(
						{
							...filters,
							startTime: null,
							endTime: null,
							rangeStartMs: startMs,
							rangeEndMs: endMs
						},
						'',
						controller.signal,
						1,
						[selectedIdentity.eventId]
					);
					if (controller.signal.aborted || version !== requestVersion) return;
					selectedDetachedRecord =
						eventRecords(fallbackPage.hits).find(
							(record) => eventBrowserRecordKey(record) === selectedKey
						) ?? null;
				}
				allowDeepLinkDateFallback = false;
				selected = selectedDetachedRecord ?? undefined;
			}
			if (selected) requestEventPreview(selected);
			else if (selectedIdentity)
				selectionError = 'The selected event is not available on this page.';
			if (records.length === 0) {
				loading = false;
				await findNoResultsSuggestion(version, controller.signal);
			}
		} catch (cause) {
			if (controller.signal.aborted || version !== requestVersion) return;
			const message = cause instanceof Error ? cause.message : 'Failed to load events';
			if (token && recoverToken && /page token|snapshot changed/i.test(message)) {
				recoveryNotice = 'Events changed while you were browsing. Refreshed from the newest page.';
				await loadFirstPage();
				return;
			}
			error = message;
		} finally {
			if (version === requestVersion) {
				loading = false;
				if (loadController === controller) loadController = null;
			}
		}
	}

	function queryEventPage(
		queryFilters: EventBrowserFilters,
		pageToken: string,
		signal: AbortSignal,
		pageSize = EVENT_BROWSER_PAGE_SIZE,
		eventIds: readonly string[] = []
	): Promise<EventPreviewPage> {
		let bounds: { startMs: number; endMs: number };
		try {
			bounds = eventBrowserQueryBounds(queryFilters, Date.now(), activeTimeZone);
		} catch (cause) {
			return Promise.reject(
				cause instanceof Error ? cause : new Error('Event time range is invalid.')
			);
		}
		if (
			!workflowIdentity &&
			((queryFilters.review && queryFilters.review !== 'all') ||
				(queryFilters.bookmarks && queryFilters.bookmarks !== 'all'))
		) {
			return Promise.reject(
				new Error('Event workflow filters are unavailable until this workspace connects.')
			);
		}
		if (activeExpression && eventIds.length === 0) {
			return controlClient.searchEventAdvanced({
				expression: activeExpression,
				streamId: 'main',
				startMs: bounds.startMs,
				endMs: bounds.endMs,
				pageSize,
				pageToken: pageToken || undefined,
				workflow: workflowIdentity
					? {
							review: 'all',
							bookmarkedByMe: false
						}
					: undefined,
				signal
			});
		}
		return controlClient.searchEventMetadata({
			workflow: workflowIdentity
				? {
						review: queryFilters.review ?? 'all',
						bookmarked:
							queryFilters.bookmarks && queryFilters.bookmarks !== 'all' ? true : undefined,
						bookmarkedByMe: queryFilters.bookmarks === 'mine'
					}
				: undefined,
			eventIds,
			sourceIds: queryFilters.cameraId
				? [queryFilters.cameraId]
				: queryFilters.cameraIds && queryFilters.cameraIds.length > 0
					? queryFilters.cameraIds
					: cameras.map((camera) => camera.id),
			streamId: 'main',
			startMs: bounds.startMs,
			endMs: bounds.endMs,
			eventTypes: queryFilters.type ? [queryFilters.type] : [],
			origins: queryFilters.source ? [queryFilters.source] : [],
			zones: queryFilters.zone ? [queryFilters.zone] : [],
			includeMissingZone: queryFilters.missingZone ?? false,
			minimumConfidence: queryFilters.minimumConfidence ?? undefined,
			confidenceBands: queryFilters.confidenceBand ? [queryFilters.confidenceBand] : [],
			image: queryFilters.image,
			text: queryFilters.query || undefined,
			pageSize,
			pageToken: pageToken || undefined,
			signal
		});
	}

	async function showEarlierEvents(): Promise<void> {
		if (!nextPageToken || loadingEarlier) return;
		loadingEarlier = true;
		try {
			const targetPage = pageIndex + 1;
			const token = pageTokens[targetPage - pageTokenBase] ?? nextPageToken;
			await loadPage(token, targetPage);
			syncUrl();
		} finally {
			loadingEarlier = false;
		}
	}

	function showNewerEvents(): void {
		if (pageIndex <= pageTokenBase || loading) return;
		void loadPage(pageTokens[pageIndex - 1 - pageTokenBase] ?? '', pageIndex - 1).then(() =>
			syncUrl()
		);
	}

	function eventRecords(hits: readonly EventPreviewHit[]): EventBrowserRecord[] {
		workflow.hydrate(hits.flatMap((hit) => (hit.workflow ? [hit.workflow] : [])));
		const camerasById = new Map(cameras.map((camera) => [camera.id, camera]));
		return hits.flatMap((hit) => {
			const camera = camerasById.get(hit.sourceId);
			if (!camera) return [];
			const previewKeyframe = hit.canonicalAttachment ? undefined : eventPreviewKeyframe(hit);
			const hasLegacyPreview = hit.canonicalAttachment === null && hit.hasImageAttachment;
			const cached =
				hit.canonicalAttachment && hit.imageAvailability !== 'unavailable'
					? getCachedEventPreview(
							hit.sourceId,
							hit.eventId,
							hit.revision,
							hit.canonicalAttachment.id
						)
					: null;
			const event: RecordingEvent = {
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
				thumbnail_url: cached?.url ?? null,
				thumbnail_blob: cached?.blob,
				attachments: hit.attachments.length
					? hit.attachments
					: hit.canonicalAttachment
						? [hit.canonicalAttachment]
						: hasLegacyPreview
							? [
									{
										id: 'canonical-preview',
										type: 'thumbnail',
										content_type: 'image/jpeg',
										byte_length: previewKeyframe?.byteLength ?? null,
										ordinal: 0,
										timestamp_ms: previewKeyframe?.eventTimeMs ?? hit.startMs
									}
								]
							: [],
				canonical_attachment_id: hit.canonicalAttachment?.id ?? null,
				icon_key: hit.iconKey,
				rejected_icon_key: hit.rejectedIconKey,
				image_availability: hit.imageAvailability
			};
			return [{ camera, event, previewKeyframe, previewObjectUrl: cached !== null }];
		});
	}

	function eventPreviewKeyframe(hit: EventPreviewHit): EventPreviewKeyframe | undefined {
		return hit.keyframes
			.filter((keyframe) => keyframe.byteLength <= MAX_EVENT_KEYFRAME_BYTES)
			.toSorted(
				(left, right) =>
					Math.abs(left.eventTimeMs - hit.startMs) - Math.abs(right.eventTimeMs - hit.startMs)
			)[0];
	}

	function initializeWorkflow(): void {
		if (!capabilities.supports(EVENT_WORKFLOW_CAPABILITY)) return;
		try {
			const identity = controlClient.eventWorkflowIdentity();
			workflow.setActor(identity.actorId);
			workflowIdentity = identity;
		} catch (cause) {
			workflow.error =
				cause instanceof Error ? cause.message : 'Event review identity is unavailable.';
		}
	}

	function workflowRecord(record: EventBrowserRecord): EventBrowserRecord {
		const value = workflowIdentity
			? workflow.stateFor({ sourceId: record.camera.id, eventId: record.event.id })
			: null;
		return { ...record, event: { ...record.event, workflow: value ?? undefined } };
	}

	function workflowChanged(): void {
		void refreshWorkflowResults();
	}

	async function refreshWorkflowResults(): Promise<void> {
		workflowCountsController?.abort();
		const controller = new AbortController();
		workflowCountsController = controller;
		const version = requestVersion;
		const queryKey = eventBrowserSearchParams(filters).toString();
		const filtered =
			(filters.review && filters.review !== 'all') ||
			(filters.bookmarks && filters.bookmarks !== 'all');
		try {
			const result = await queryEventPage(
				filters,
				'',
				controller.signal,
				filtered ? EVENT_BROWSER_PAGE_SIZE : 1
			);
			if (
				destroyed ||
				controller.signal.aborted ||
				version !== requestVersion ||
				queryKey !== eventBrowserSearchParams(filters).toString()
			)
				return;
			workflowCounts = result.workflowCounts ?? null;
			if (filtered) {
				const scrollTop = resultsScroll?.scrollTop ?? 0;
				const previous = records;
				if (selectedRecord) selectedDetachedRecord = selectedRecord;
				records = mergeEventRecords(previous, eventRecords(result.hits));
				pageIndex = 0;
				pageTokenBase = 0;
				pageTokens = [''];
				nextPageToken = result.nextPageToken;
				await tick();
				if (resultsScroll) resultsScroll.scrollTop = scrollTop;
				for (const item of previous) {
					if (
						eventBrowserRecordKey(item) !== selectedKey &&
						!records.some((entry) => eventBrowserRecordKey(entry) === eventBrowserRecordKey(item))
					)
						releaseEventPreview(item);
				}
				syncUrl();
			}
		} catch (cause) {
			if (!controller.signal.aborted) {
				workflowCounts = null;
				workflow.error = `The action was saved, but counts could not be refreshed. ${cause instanceof Error ? cause.message : 'Refresh events to retry.'}`;
			}
		}
	}

	async function reviewScope(scope: 'visible' | 'selected'): Promise<void> {
		const targets = scope === 'visible' ? visibleWorkflowStates : workflow.selectedStates;
		if (await workflow.review(targets, { reviewed: true }, `${targets.length} ${scope}`))
			workflowChanged();
	}

	async function restoreWorkflowSelection(state: EventPageState): Promise<void> {
		if (
			!workflowIdentity ||
			state.eventWorkflowActor !== workflowIdentity.actorId ||
			!Array.isArray(state.eventWorkflowSelection)
		)
			return;
		const targets = state.eventWorkflowSelection
			.slice(0, 128)
			.filter(
				(target) =>
					target &&
					typeof target.sourceId === 'string' &&
					typeof target.eventId === 'string' &&
					target.sourceId.length <= 256 &&
					target.eventId.length <= 256
			);
		if (!targets.length) return;
		const actorId = workflowIdentity.actorId;
		try {
			await workflow.load(targets);
			if (workflowIdentity?.actorId !== actorId) return;
			for (const target of targets) {
				const current = workflow.stateFor(target);
				if (current?.eventPresent) workflow.select(current, true);
			}
		} catch (cause) {
			workflow.error =
				cause instanceof Error ? cause.message : 'Selected event state could not be restored.';
		}
	}

	function selectWorkflowRecord(record: EventBrowserRecord, checked: boolean): void {
		if (record.event.workflow) workflow.select(record.event.workflow, checked);
		syncUrl();
	}

	function clearWorkflowSelection(): void {
		workflow.selected = new Set();
		syncUrl();
	}

	function mergeEventRecords(
		current: readonly EventBrowserRecord[],
		incoming: readonly EventBrowserRecord[]
	): EventBrowserRecord[] {
		const merged = new Map(current.map((record) => [eventBrowserRecordKey(record), record]));
		for (const record of incoming) {
			const key = eventBrowserRecordKey(record);
			const existing = merged.get(key);
			const sameCanonicalRevision =
				existing?.event.revision === record.event.revision &&
				existing?.event.canonical_attachment_id === record.event.canonical_attachment_id;
			const canReuseCanonicalPreview =
				sameCanonicalRevision && record.event.image_availability !== 'unavailable';
			if (existing?.previewObjectUrl && !canReuseCanonicalPreview) {
				previewControllers.get(key)?.abort();
				void tick().then(() => releaseEventPreview(existing));
			}
			merged.set(
				key,
				existing?.previewObjectUrl && canReuseCanonicalPreview
					? {
							...record,
							event: {
								...record.event,
								thumbnail_url: existing.event.thumbnail_url,
								thumbnail_blob: existing.event.thumbnail_blob
							},
							previewObjectUrl: true
						}
					: record
			);
		}
		return incoming.map((record) => merged.get(eventBrowserRecordKey(record)) ?? record);
	}

	function requestEventPreview(record: EventBrowserRecord): void {
		const key = eventBrowserRecordKey(record);
		if (record.event.thumbnail_url || previewKeys.has(key)) return;
		if (!record.previewKeyframe && !record.event.canonical_attachment_id) return;
		previewKeys.add(key);
		setPreviewState(key, 'queued');
		previewQueue.push(record);
		startQueuedPreviews();
	}

	function startQueuedPreviews(): void {
		while (activePreviewCount < maxConcurrentPreviews) {
			const record = previewQueue.shift();
			if (!record) return;
			setPreviewState(eventBrowserRecordKey(record), 'loading');
			activePreviewCount += 1;
			void loadEventPreview(record).finally(() => {
				activePreviewCount -= 1;
				startQueuedPreviews();
			});
		}
	}

	async function loadEventPreview(record: EventBrowserRecord): Promise<void> {
		const key = eventBrowserRecordKey(record);
		const controller = new AbortController();
		previewControllers.set(key, controller);
		try {
			let blob: Blob | undefined;
			let url: string;
			if (record.event.canonical_attachment_id) {
				blob = await controlClient.fetchCanonicalEventAttachment(record.event, controller.signal);
				url = URL.createObjectURL(blob);
			} else {
				const previewKeyframe =
					record.previewKeyframe ?? (await resolveEventPreviewKeyframe(record, controller.signal));
				if (!previewKeyframe) {
					previewKeys.delete(key);
					setPreviewState(key, 'unavailable');
					return;
				}
				const media = await controlClient.fetchEventPreviewKeyframe(
					previewKeyframe,
					controller.signal
				);
				url = await decodeEventKeyframePreview(media);
			}
			const shouldKeep =
				!destroyed &&
				!controller.signal.aborted &&
				(selectedKey === key ||
					visibleRecords.some((candidate) => eventBrowserRecordKey(candidate) === key)) &&
				currentCanonicalRevisionMatches(record);
			if (!shouldKeep) {
				URL.revokeObjectURL(url);
				previewKeys.delete(key);
				return;
			}
			if (record.event.canonical_attachment_id) {
				rememberCachedEventPreview(
					record.camera.id,
					record.event.id,
					record.event.revision ?? 0,
					record.event.canonical_attachment_id,
					url,
					blob
				);
			}
			records = records.map((candidate) =>
				eventBrowserRecordKey(candidate) === key
					? {
							...candidate,
							event: { ...candidate.event, thumbnail_url: url, thumbnail_blob: blob },
							previewObjectUrl: true
						}
					: candidate
			);
			if (selectedDetachedRecord && eventBrowserRecordKey(selectedDetachedRecord) === key) {
				selectedDetachedRecord = {
					...selectedDetachedRecord,
					event: { ...selectedDetachedRecord.event, thumbnail_url: url, thumbnail_blob: blob },
					previewObjectUrl: true
				};
			}
		} catch (cause) {
			if (!controller.signal.aborted) {
				previewKeys.delete(key);
				setPreviewState(key, 'unavailable');
				console.warn('Failed to load event preview', cause);
			}
		} finally {
			if (previewControllers.get(key) === controller) previewControllers.delete(key);
		}
	}

	function currentCanonicalRevisionMatches(record: EventBrowserRecord): boolean {
		const current =
			records.find(
				(candidate) => eventBrowserRecordKey(candidate) === eventBrowserRecordKey(record)
			) ??
			(selectedDetachedRecord &&
			eventBrowserRecordKey(selectedDetachedRecord) === eventBrowserRecordKey(record)
				? selectedDetachedRecord
				: null);
		return (
			current?.event.revision === record.event.revision &&
			current?.event.canonical_attachment_id === record.event.canonical_attachment_id
		);
	}

	async function resolveEventPreviewKeyframe(
		record: EventBrowserRecord,
		signal: AbortSignal
	): Promise<EventPreviewKeyframe | undefined> {
		const startMs = record.event.start_time_ms;
		const endMs = Math.max(startMs + 1, record.event.end_time_ms ?? startMs + 1);
		const result = await controlClient.searchEventMetadata({
			eventIds: [record.event.id],
			sourceIds: [record.camera.id],
			streamId: 'main',
			startMs,
			endMs,
			pageSize: 1,
			includePreviewKeyframes: true,
			signal
		});
		const hit = result.hits.find(
			(candidate) =>
				candidate.eventId === record.event.id && candidate.sourceId === record.camera.id
		);
		return hit ? eventPreviewKeyframe(hit) : undefined;
	}

	function cancelPreviews(retainedKeys: ReadonlySet<string> = new Set()): void {
		previewQueue = previewQueue.filter((record) => retainedKeys.has(eventBrowserRecordKey(record)));
		for (const key of previewKeys) {
			if (!retainedKeys.has(key)) previewKeys.delete(key);
		}
		for (const [key, controller] of previewControllers) {
			if (retainedKeys.has(key)) continue;
			controller.abort();
			previewControllers.delete(key);
		}
		previewStates = Object.fromEntries(
			Object.entries(previewStates).filter(([key]) => retainedKeys.has(key))
		);
	}

	function setPreviewState(key: string, state: EventPreviewState): void {
		previewStates = { ...previewStates, [key]: state };
	}

	function eventPreviewCacheKey(
		sourceId: string,
		eventId: string,
		revision: number,
		attachmentId: string
	): string {
		return `${sourceId}:${eventId}:${revision}:${attachmentId}`;
	}

	function getCachedEventPreview(
		sourceId: string,
		eventId: string,
		revision: number,
		attachmentId: string
	): { url: string; blob?: Blob } | null {
		const cacheKey = eventPreviewCacheKey(sourceId, eventId, revision, attachmentId);
		const entry = eventPreviewCache.get(cacheKey);
		if (!entry) return null;
		eventPreviewCache.delete(cacheKey);
		eventPreviewCache.set(cacheKey, entry);
		return entry;
	}

	function rememberCachedEventPreview(
		sourceId: string,
		eventId: string,
		revision: number,
		attachmentId: string,
		url: string,
		blob?: Blob
	): void {
		const cacheKey = eventPreviewCacheKey(sourceId, eventId, revision, attachmentId);
		const existing = eventPreviewCache.get(cacheKey);
		if (existing && existing.url !== url) {
			cachedPreviewUrls.delete(existing.url);
			if (!isPreviewUrlInUse(existing.url)) URL.revokeObjectURL(existing.url);
		}
		eventPreviewCache.delete(cacheKey);
		eventPreviewCache.set(cacheKey, { url, blob });
		cachedPreviewUrls.add(url);
		// ponytail: Bound in-memory event thumbnails to 96 entries across filter/search changes.
		while (eventPreviewCache.size > MAX_EVENT_PREVIEW_CACHE) {
			const oldest = eventPreviewCache.entries().next().value as
				[string, { url: string; blob?: Blob }] | undefined;
			if (!oldest) break;
			eventPreviewCache.delete(oldest[0]);
			cachedPreviewUrls.delete(oldest[1].url);
			if (!isPreviewUrlInUse(oldest[1].url)) URL.revokeObjectURL(oldest[1].url);
		}
	}

	function isPreviewUrlInUse(url: string): boolean {
		return (
			selectedDetachedRecord?.event.thumbnail_url === url ||
			records.some((record) => record.event.thumbnail_url === url)
		);
	}

	function clearEventPreviewCache(): void {
		for (const entry of eventPreviewCache.values()) URL.revokeObjectURL(entry.url);
		eventPreviewCache.clear();
		cachedPreviewUrls.clear();
	}

	function releaseRecordPreviews(current: readonly EventBrowserRecord[]): void {
		for (const record of current) releaseEventPreview(record);
	}

	function releaseEventPreview(record: EventBrowserRecord): void {
		const url = record.event.thumbnail_url;
		if (record.previewObjectUrl && url?.startsWith('blob:') && !cachedPreviewUrls.has(url)) {
			URL.revokeObjectURL(url);
		}
	}

	function updateFilters(update: Partial<EventBrowserFilters>, debounce = false): void {
		allowDeepLinkDateFallback = false;
		const normalizedUpdate: Partial<EventBrowserFilters> = { ...update };
		const changesDateOrTime = 'date' in update || 'startTime' in update || 'endTime' in update;
		if (changesDateOrTime && !('rangeStartMs' in update) && !('rangeEndMs' in update)) {
			normalizedUpdate.rangeStartMs = null;
			normalizedUpdate.rangeEndMs = null;
		}
		if ('cameraId' in update && !('cameraIds' in update)) {
			normalizedUpdate.cameraIds = [];
		}
		if ('zone' in update && !('missingZone' in update)) {
			normalizedUpdate.missingZone = false;
		}
		if ('minimumConfidence' in update && !('confidenceBand' in update)) {
			normalizedUpdate.confidenceBand = null;
		}
		const next = { ...filters, ...normalizedUpdate };
		if (changesDateOrTime || 'rangeStartMs' in update || 'rangeEndMs' in update) {
			const now = Date.now();
			nowMs = now;
			const detectedPreset = activeEventBrowserPreset(next, now);
			liveRollingPreset = detectedPreset === 'day' ? null : detectedPreset;
		}
		loadController?.abort();
		refreshController?.abort();
		requestVersion += 1;
		cancelPreviews();
		const detachedRecords = records;
		const detachedSelection = selectedDetachedRecord;
		records = [];
		selectedDetachedRecord = null;
		void tick().then(() => {
			releaseRecordPreviews(detachedRecords);
			if (detachedSelection) releaseEventPreview(detachedSelection);
		});
		filters = next;
		selectedKey = null;
		selectedIdentity = null;
		selectionError = null;
		focusedKey = null;
		pageTokens = [''];
		pageTokenBase = 0;
		pageIndex = 0;
		nextPageToken = '';
		loading = true;
		syncUrl();
		if (searchTimer !== undefined) window.clearTimeout(searchTimer);
		if (debounce) {
			searchTimer = window.setTimeout(() => {
				searchTimer = undefined;
				void loadFirstPage();
			}, SEARCH_DEBOUNCE_MS);
		} else {
			void loadFirstPage();
		}
	}

	function selectRecord(record: EventBrowserRecord): void {
		eventContextActions = null;
		selectedKey = eventBrowserRecordKey(record);
		selectedIdentity = { eventId: record.event.id, cameraId: record.camera.id };
		selectionError = null;
		requestEventPreview(record);
		syncUrl('push');
	}

	function selectEventCard(record: EventBrowserRecord): void {
		if (suppressEventCardClick) {
			suppressEventCardClick = false;
			return;
		}
		selectRecord(record);
	}

	function closeDetail(): void {
		const detachedSelection = selectedDetachedRecord;
		selectedKey = null;
		selectedIdentity = null;
		selectedDetachedRecord = null;
		selectionError = null;
		syncUrl();
		if (detachedSelection) void tick().then(() => releaseEventPreview(detachedSelection));
	}

	function handleKeydown(event: KeyboardEvent): void {
		if (event.key !== 'Escape' || event.defaultPrevented) return;
		if (event.target instanceof Element && event.target.closest('dialog, [role="dialog"]')) return;
		if (eventContextActions !== null) eventContextActions = null;
		else if (selectedRecord !== null) closeDetail();
	}

	function showEventContextActions(
		record: EventBrowserRecord,
		position: { x: number; y: number }
	): void {
		eventContextActions = {
			record,
			x: Math.max(8, Math.min(position.x, window.innerWidth - 192)),
			y: Math.max(8, Math.min(position.y, window.innerHeight - 112))
		};
	}

	function eventExportHref(record: EventBrowserRecord): string {
		const returnHref = `${resolve('/events')}?${eventBrowserSearchParams(filters, record)}`;
		return `${resolve('/keep')}?${eventKeepSearchParams(record, 'export', returnHref, resolve('/events'))}`;
	}

	function eventRecordForTarget(target: EventTarget | null): EventBrowserRecord | null {
		const card =
			target instanceof Element ? target.closest<HTMLElement>('[data-event-card]') : null;
		if (!card) return null;
		return (
			visibleRecords.find((record) => eventBrowserRecordKey(record) === card.dataset.eventCard) ??
			null
		);
	}

	function clearEventLongPress(): void {
		if (eventLongPressTimer !== null) clearTimeout(eventLongPressTimer);
		eventLongPressTimer = null;
		eventLongPressOrigin = null;
		eventLongPressRecord = null;
	}

	function handleEventContextMenu(event: MouseEvent): void {
		const record = eventRecordForTarget(event.target);
		if (!record) return;
		event.preventDefault();
		clearEventLongPress();
		showEventContextActions(record, { x: event.clientX, y: event.clientY });
	}

	function handleEventPointerDown(event: PointerEvent): void {
		if (event.pointerType !== 'touch') return;
		const record = eventRecordForTarget(event.target);
		if (!record) return;
		clearEventLongPress();
		eventLongPressOrigin = { x: event.clientX, y: event.clientY };
		eventLongPressRecord = record;
		eventLongPressTimer = setTimeout(() => {
			if (!eventLongPressRecord) return;
			suppressEventCardClick = true;
			showEventContextActions(eventLongPressRecord, {
				x: event.clientX,
				y: event.clientY
			});
			clearEventLongPress();
		}, 500);
	}

	function handleEventPointerMove(event: PointerEvent): void {
		if (
			eventLongPressOrigin &&
			(Math.abs(event.clientX - eventLongPressOrigin.x) > 10 ||
				Math.abs(event.clientY - eventLongPressOrigin.y) > 10)
		) {
			clearEventLongPress();
		}
	}

	onDestroy(clearEventLongPress);

	async function moveEventFocus(event: KeyboardEvent, record: EventBrowserRecord): Promise<void> {
		if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
		event.preventDefault();
		const currentIndex = visibleRecords.findIndex(
			(candidate) => eventBrowserRecordKey(candidate) === eventBrowserRecordKey(record)
		);
		const nextIndex = Math.max(
			0,
			Math.min(visibleRecords.length - 1, currentIndex + (event.key === 'ArrowDown' ? 1 : -1))
		);
		const next = visibleRecords[nextIndex];
		if (!next) return;
		focusedKey = eventBrowserRecordKey(next);
		await tick();
		document.querySelector<HTMLElement>(`[data-event-card="${CSS.escape(focusedKey)}"]`)?.focus();
	}

	function syncUrl(mode: 'push' | 'replace' = 'replace'): void {
		const search = eventBrowserSearchParams(filters, selectedRecord);
		if (!selectedRecord && selectedIdentity) {
			search.set('event', selectedIdentity.eventId);
			search.set('eventCamera', selectedIdentity.cameraId);
		}
		if (activeExpression) {
			const encoded = encodeExpressionUrlParam(activeExpression);
			if (encoded) search.set('expr', encoded);
		}
		if (activeSavedSearchId) {
			search.set('saved', activeSavedSearchId);
		}
		const state: EventPageState = {
			eventPageToken: pageTokens[pageIndex - pageTokenBase] ?? '',
			eventPageTokens: pageTokens,
			eventPageTokenBase: pageTokenBase,
			eventPageIndex: pageIndex,
			eventScrollY: window.scrollY,
			eventResultsScrollTop: resultsScroll?.scrollTop ?? 0,
			eventWorkflowActor: workflowIdentity?.actorId,
			eventWorkflowSelection: workflow.selectedStates.map((item) => ({
				sourceId: item.sourceId,
				eventId: item.eventId
			}))
		};
		const url = `${resolve('/events')}?${search}`;
		restoredHref = new URL(url, window.location.origin).href;
		if (mode === 'push') void goto(url, { state, shallow: true });
		else void goto(url, { state, shallow: true, replace: true });
	}

	function restoreSelection(params: URLSearchParams): void {
		const eventId = params.get('event');
		const cameraId = params.get('eventCamera') ?? params.get('camera');
		selectedIdentity = eventId && cameraId ? { eventId, cameraId } : null;
		selectedKey = selectedIdentity
			? `${encodeURIComponent(selectedIdentity.cameraId)}:${encodeURIComponent(selectedIdentity.eventId)}`
			: null;
	}

	async function findNoResultsSuggestion(version: number, signal: AbortSignal): Promise<void> {
		if (destroyed) return;
		const isSingleDay = activeWindowPreset === 'day' && !hasExplicitRange;
		const candidates: Array<{
			label: string;
			update: Partial<EventBrowserFilters>;
		}> = [
			...(filters.query ? [{ label: `Clear “${filters.query}”`, update: { query: '' } }] : []),
			...(filters.confidenceBand
				? [{ label: 'Any confidence band', update: { confidenceBand: null } }]
				: []),
			...(filters.minimumConfidence !== null
				? [{ label: 'Remove confidence limit', update: { minimumConfidence: null } }]
				: []),
			...(filters.cameraId ? [{ label: 'Any camera', update: { cameraId: null } }] : []),
			...(filters.cameraIds && filters.cameraIds.length > 0
				? [{ label: 'Any camera group', update: { cameraIds: [] } }]
				: []),
			...(filters.type ? [{ label: 'Any event type', update: { type: null } }] : []),
			...(filters.source ? [{ label: 'Any source', update: { source: null } }] : []),
			...(filters.missingZone ? [{ label: 'Any zone state', update: { missingZone: false } }] : []),
			...(filters.zone ? [{ label: 'Any zone', update: { zone: null } }] : []),
			...(filters.image !== 'all'
				? [{ label: 'Any image state', update: { image: 'all' as const } }]
				: []),
			...(filters.rangeStartMs !== null || filters.rangeEndMs !== null
				? [
						{
							label: 'Use the full day',
							update: { rangeStartMs: null, rangeEndMs: null, startTime: null, endTime: null }
						}
					]
				: filters.startTime || filters.endTime
					? [{ label: 'Use the full day', update: { startTime: null, endTime: null } }]
					: []),
			...(isSingleDay
				? [
						{
							label: 'Search last 7 days',
							update: eventBrowserPresetRange('7d')
						},
						{
							label: 'Search last 30 days',
							update: eventBrowserPresetRange('30d')
						}
					]
				: [])
		].slice(0, 4);
		for (const candidate of candidates) {
			try {
				const result = await queryEventPage({ ...filters, ...candidate.update }, '', signal);
				if (destroyed || signal.aborted || version !== requestVersion) return;
				if (result.hits.length === 0) continue;
				const count = result.nextPageToken ? '' : ` · ${result.hits.length} results`;
				noResultsSuggestion = {
					label: `${candidate.label}${count}`,
					update: candidate.update
				};
				return;
			} catch {
				if (signal.aborted || version !== requestVersion) return;
			}
		}
	}

	function cameraLabel(camera: CameraListItem): string {
		return camera.name ?? camera.id;
	}

	function clearFilters(): void {
		activeExpression = null;
		activeSavedSearchId = null;
		normalizedSummary = null;
		semanticSummary = null;
		plannerDiagnostics = null;
		updateFilters({
			review: 'all',
			bookmarks: 'all',
			startTime: null,
			endTime: null,
			rangeStartMs: null,
			rangeEndMs: null,
			cameraId: null,
			cameraIds: [],
			type: null,
			source: null,
			zone: null,
			missingZone: false,
			minimumConfidence: null,
			confidenceBand: null,
			image: 'all',
			query: ''
		});
	}

	function toggleAdvancedSearch(): void {
		if (!advancedOpen) {
			const converted = commonFiltersToExpression(filters);
			if (converted) advancedDraft = converted;
			advancedOpen = true;
			void loadSavedSearches();
			return;
		}
		advancedOpen = false;
	}

	function applyAdvancedSearch(): void {
		if (validateEventExpression(advancedDraft) !== null) return;
		activeExpression = advancedDraft;
		recoveryNotice = null;
		pageTokens = [''];
		pageTokenBase = 0;
		pageIndex = 0;
		nextPageToken = '';
		syncUrl();
		void loadFirstPage();
	}

	function convertAdvancedToCommon(): void {
		const converted = expressionToCommonFilters(advancedDraft, filters);
		if (!converted) return;
		activeExpression = null;
		activeSavedSearchId = null;
		advancedOpen = false;
		normalizedSummary = null;
		semanticSummary = null;
		plannerDiagnostics = null;
		updateFilters(converted);
	}

	async function loadSavedSearches(): Promise<void> {
		if (!capabilities.supports(EVENT_SEARCH_ADVANCED_CAPABILITY)) return;
		try {
			const listed = await controlClient.listSavedEventSearches();
			savedSearches = listed.searches;
			savedSearchError = null;
		} catch (cause) {
			savedSearchError =
				cause instanceof Error ? cause.message : 'Saved searches could not be loaded.';
		}
	}

	function applySavedSearch(record: SavedEventSearch): void {
		activeSavedSearchId = record.searchId;
		savedSearchError = null;
		if (!record.editable || !record.expression) {
			savedSearchError = `Saved search "${record.name}" uses schema v${record.expressionVersion} and is preserved read-only.`;
			return;
		}
		advancedOpen = true;
		advancedDraft = record.expression;
		activeExpression = record.expression;
		syncUrl('push');
		void loadFirstPage();
	}

	async function saveCurrentSearch(name: string, existing: SavedEventSearch | null): Promise<void> {
		if (validateEventExpression(advancedDraft) !== null) return;
		savedSearchBusy = true;
		savedSearchError = null;
		try {
			const saved = await controlClient.saveEventSearch({
				searchId: existing?.searchId,
				expectedRevision: existing?.revision ?? 0,
				name,
				expression: advancedDraft
			});
			activeSavedSearchId = saved.searchId;
			savedSearches = existing
				? savedSearches.map((item) => (item.searchId === saved.searchId ? saved : item))
				: [...savedSearches, saved];
			syncUrl();
		} catch (cause) {
			savedSearchError =
				cause instanceof Error ? cause.message : 'Saved search could not be updated.';
		} finally {
			savedSearchBusy = false;
		}
	}

	async function deleteSavedSearch(record: SavedEventSearch): Promise<void> {
		savedSearchBusy = true;
		savedSearchError = null;
		try {
			await controlClient.deleteSavedEventSearch(record.searchId, record.revision);
			savedSearches = savedSearches.filter((item) => item.searchId !== record.searchId);
			if (activeSavedSearchId === record.searchId) {
				activeSavedSearchId = null;
				syncUrl();
			}
		} catch (cause) {
			savedSearchError =
				cause instanceof Error ? cause.message : 'Saved search could not be deleted.';
		} finally {
			savedSearchBusy = false;
		}
	}

	function updateStartTime(value: string): void {
		const startTime = value || null;
		updateFilters({
			startTime,
			...(startTime && filters.endTime && startTime >= filters.endTime ? { endTime: null } : {})
		});
	}

	function updateEndTime(value: string): void {
		const endTime = value || null;
		updateFilters({
			endTime,
			...(endTime && filters.startTime && endTime <= filters.startTime ? { startTime: null } : {})
		});
	}

	function selectWindowPreset(preset: EventBrowserWindowPreset): void {
		const now = Date.now();
		nowMs = now;
		if (preset === 'day') {
			liveRollingPreset = null;
			updateFilters({
				date: currentDate,
				startTime: null,
				endTime: null,
				rangeStartMs: null,
				rangeEndMs: null
			});
			return;
		}
		liveRollingPreset = preset;
		const range = eventBrowserPresetRange(preset, now);
		updateFilters({
			date: currentDate,
			startTime: null,
			endTime: null,
			rangeStartMs: range.rangeStartMs,
			rangeEndMs: range.rangeEndMs
		});
	}

	function handleDateInputChange(value: string): void {
		if (!value) {
			selectWindowPreset('30d');
			return;
		}
		updateFilters({ date: value, rangeStartMs: null, rangeEndMs: null });
	}

	function stepDate(deltaDays: number): void {
		const nextDate = shiftEventBrowserDate(filters.date, deltaDays, activeTimeZone, nowMs);
		updateFilters({
			date: nextDate > currentDate ? currentDate : nextDate,
			rangeStartMs: null,
			rangeEndMs: null
		});
	}
</script>

<svelte:head>
	<title>Events - KeepPeek</title>
</svelte:head>

<svelte:window onkeydown={handleKeydown} />

<div class="flex h-full min-h-0 flex-col gap-3 overflow-y-auto px-4 py-3 md:overflow-hidden md:p-4">
	<header class="flex min-h-10 shrink-0 flex-wrap items-center gap-3">
		<div>
			<h1 class="text-xl font-semibold">Events</h1>
			<p class="text-xs text-text-muted">Review detections across every camera.</p>
		</div>
		<div class="min-w-2 flex-1"></div>
		<div class="flex min-w-0 flex-wrap items-center gap-1.5 sm:gap-2">
			<DisplayTimeZonePill referenceMs={nowMs} />
			{#if capabilities.supports('keeppeek.activity-analytics.v1')}<a
					href={resolve('/activity')}
					class="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-border px-2.5 text-xs whitespace-nowrap hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none sm:gap-2 sm:px-3"
					><BarChart3Icon class="size-4 shrink-0" />Activity summary</a
				>{/if}
			{#if workflowIdentity}<button
					type="button"
					class="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-border px-2.5 text-xs whitespace-nowrap hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none sm:gap-2 sm:px-3"
					onclick={() => (bookmarkLibraryOpen = true)}
					><BookmarkIcon class="size-4 shrink-0" />Saved bookmarks</button
				>{/if}
			{#if isLiveWindow}
				<span
					class="inline-flex h-8 items-center gap-1.5 px-1 font-mono text-2xs tracking-caps text-text-muted sm:gap-2 sm:px-1.5"
				>
					<span class="size-1.5 rounded-full {refreshDelayed ? 'bg-destructive' : 'bg-primary'}"
					></span>
					{refreshDelayed ? 'UPDATE DELAYED' : refreshing ? 'UPDATING' : 'LIVE'}
				</span>
			{/if}
			<button
				type="button"
				class="grid size-11 shrink-0 place-items-center rounded-sm text-text-muted hover:bg-raised hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-45 md:size-8"
				title="Refresh events"
				aria-label="Refresh events"
				disabled={loading || refreshing}
				onclick={refreshEvents}
			>
				<RefreshCwIcon class="size-3.5 {refreshing ? 'animate-spin' : ''}" />
			</button>
		</div>
	</header>

	<section
		class="shrink-0 space-y-2 rounded-md border border-hairline bg-surface p-3"
		aria-label="Event filters"
	>
		<div class="grid grid-cols-1 gap-2 lg:grid-cols-[minmax(0,1fr)_auto]">
			<label class="relative block">
				<SearchIcon
					class="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-text-faint"
				/>
				<span class="sr-only">Search events</span>
				<input
					type="search"
					value={filters.query}
					placeholder="Search events, text, or camera…"
					class="h-11 w-full rounded-sm border border-hairline bg-raised pr-3 pl-8 text-xs outline-none placeholder:text-text-faint focus:border-ring focus:ring-1 focus:ring-ring md:h-9"
					oninput={(event) => updateFilters({ query: event.currentTarget.value }, true)}
				/>
			</label>
			<div class="flex flex-wrap items-center gap-1.5">
				<div
					class="inline-flex rounded-sm border border-hairline bg-raised p-0.5"
					role="group"
					aria-label="Time window presets"
				>
					{#each [{ id: 'day', label: 'Today' }, { id: '24h', label: '24h' }, { id: '7d', label: '7d' }, { id: '30d', label: '30d' }] as preset (preset.id)}
						{const active = $derived(
							preset.id === 'day' ? isToday : activeWindowPreset === preset.id
						)}
						<button
							type="button"
							aria-pressed={active}
							class="min-h-11 min-w-11 rounded-sm px-2.5 text-xs font-medium transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8 md:min-h-0 md:min-w-0 {active
								? 'bg-primary/20 text-foreground ring-1 ring-primary/50'
								: 'text-text-muted hover:text-foreground'}"
							onclick={() => selectWindowPreset(preset.id as EventBrowserWindowPreset)}
						>
							{preset.label}
						</button>
					{/each}
				</div>
				<div class="flex items-center gap-1">
					<button
						type="button"
						class="grid size-11 place-items-center rounded-sm border border-hairline bg-raised text-xs text-text-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-9 md:w-8"
						title="Previous day"
						aria-label="Previous day"
						onclick={() => stepDate(-1)}
					>
						←
					</button>
					<label class="grid font-mono text-2xs tracking-caps text-text-faint">
						<span class="sr-only">Event date</span>
						<input
							type="date"
							value={activeWindowPreset === 'day' ? filters.date : ''}
							class="h-11 rounded-sm border border-hairline bg-raised px-2 text-xs tracking-normal text-foreground outline-none focus:border-ring focus:ring-1 focus:ring-ring md:h-9"
							onchange={(event) => handleDateInputChange(event.currentTarget.value)}
						/>
					</label>
					<button
						type="button"
						class="grid size-11 place-items-center rounded-sm border border-hairline bg-raised text-xs text-text-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-40 md:h-9 md:w-8"
						title="Next day"
						aria-label="Next day"
						disabled={!canStepNextDay}
						onclick={() => stepDate(1)}
					>
						→
					</button>
				</div>
			</div>
		</div>
		<button
			type="button"
			class="flex h-11 w-full items-center justify-between rounded-sm border border-hairline bg-raised px-3 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:hidden"
			aria-expanded={mobileFiltersOpen}
			onclick={() => (mobileFiltersOpen = !mobileFiltersOpen)}
		>
			<span class="flex items-center gap-2"><SlidersHorizontalIcon class="size-3.5" /> Filters</span
			>
			<span class="font-mono text-2xs text-text-faint">{mobileFiltersOpen ? 'CLOSE' : 'OPEN'}</span>
		</button>
		<div
			class="{mobileFiltersOpen
				? 'grid'
				: 'hidden'} gap-2 md:grid md:grid-cols-2 xl:grid-cols-[8rem_8rem_10rem_9rem_9rem]"
		>
			<label class="grid gap-1 font-mono text-2xs tracking-caps text-text-faint">
				<span>From ({filterZoneBadge})</span>
				<input
					type="time"
					value={filters.startTime ?? ''}
					class="h-11 rounded-sm border border-hairline bg-raised px-2 text-xs tracking-normal text-foreground outline-none focus:border-ring focus:ring-1 focus:ring-ring md:h-9"
					onchange={(event) => updateStartTime(event.currentTarget.value)}
				/>
			</label>
			<label class="grid gap-1 font-mono text-2xs tracking-caps text-text-faint">
				<span>To ({filterZoneBadge})</span>
				<input
					type="time"
					value={filters.endTime ?? ''}
					class="h-11 rounded-sm border border-hairline bg-raised px-2 text-xs tracking-normal text-foreground outline-none focus:border-ring focus:ring-1 focus:ring-ring md:h-9"
					onchange={(event) => updateEndTime(event.currentTarget.value)}
				/>
			</label>
			<label>
				<span class="sr-only">Camera filter</span>
				<select
					value={filters.cameraId ?? ''}
					class="h-11 w-full rounded-sm border border-hairline bg-raised px-2 text-xs outline-none focus:border-ring focus:ring-1 focus:ring-ring md:h-9"
					onchange={(event) => updateFilters({ cameraId: event.currentTarget.value || null })}
				>
					<option value="">All cameras</option>
					{#each cameras as camera (camera.id)}
						<option value={camera.id}>{cameraLabel(camera)}</option>
					{/each}
				</select>
			</label>
			<label>
				<span class="sr-only">Event type filter</span>
				<select
					value={filters.type ?? ''}
					class="h-11 w-full rounded-sm border border-hairline bg-raised px-2 text-xs outline-none focus:border-ring focus:ring-1 focus:ring-ring md:h-9"
					onchange={(event) => updateFilters({ type: event.currentTarget.value || null })}
				>
					{#each eventKinds as kind (kind)}
						{const canonical = $derived(normalizeDetectionType(kind))}
						{const supported = $derived(
							!canonical ||
								!supportedKinds ||
								supportedKinds.has(canonical) ||
								availableTypes.includes(kind) ||
								filters.type === kind
						)}
						{const label = $derived(detectionLabel(kind))}
						<option value={kind === 'all' ? '' : kind} disabled={!supported}>
							{supported ? label : `${label} (unavailable)`}
						</option>
					{/each}
					{#if filters.type && !eventKinds.includes(filters.type as (typeof eventKinds)[number]) && !availableTypes.includes(filters.type)}
						<option value={filters.type}>{filters.type}</option>
					{/if}
					{#each availableTypes.filter((kind) => !eventKinds.includes(kind as (typeof eventKinds)[number])) as kind (kind)}
						<option value={kind}>{kind}</option>
					{/each}
				</select>
			</label>
			<label>
				<span class="sr-only">Image filter</span>
				<select
					value={filters.image}
					class="h-11 w-full rounded-sm border border-hairline bg-raised px-2 text-xs outline-none focus:border-ring focus:ring-1 focus:ring-ring md:h-9"
					onchange={(event) =>
						updateFilters({ image: event.currentTarget.value as EventImageFilter })}
				>
					{#each imageFilters as filter (filter.value)}
						<option value={filter.value}>{filter.label}</option>
					{/each}
				</select>
			</label>
		</div>
		<div class="{mobileFiltersOpen ? 'flex' : 'hidden'} flex-wrap items-center gap-2 md:flex">
			{#if workflowIdentity}
				<label class="flex items-center gap-2 text-xs text-text-muted"
					>Review
					<select
						aria-label="Review filter"
						value={filters.review ?? 'all'}
						class="h-11 rounded-sm border border-hairline bg-raised px-2 text-xs md:h-8"
						onchange={(event) =>
							updateFilters({ review: event.currentTarget.value as EventReviewFilter })}
					>
						<option value="all">All review states</option><option value="unreviewed"
							>Unreviewed</option
						><option value="reviewed">Reviewed</option><option value="dismissed">Dismissed</option>
					</select>
				</label>
				<label class="flex items-center gap-2 text-xs text-text-muted"
					>Bookmarks
					<select
						aria-label="Bookmark filter"
						value={filters.bookmarks ?? 'all'}
						class="h-11 rounded-sm border border-hairline bg-raised px-2 text-xs md:h-8"
						onchange={(event) =>
							updateFilters({
								bookmarks: event.currentTarget.value as EventBrowserFilters['bookmarks']
							})}
					>
						<option value="all">All events</option><option value="bookmarked">Bookmarked</option
						><option value="mine">Bookmarked by me</option>
					</select>
				</label>
			{/if}
			<SlidersHorizontalIcon class="size-3.5 text-text-faint" />
			<label class="flex items-center gap-2 text-xs text-text-muted">
				Minimum confidence
				<input
					type="number"
					min="0"
					max="1"
					step="0.05"
					value={filters.minimumConfidence ?? ''}
					placeholder="Any"
					class="h-11 w-20 rounded-sm border border-hairline bg-raised px-2 font-mono text-xs outline-none focus:border-ring focus:ring-1 focus:ring-ring md:h-8"
					onchange={(event) => {
						const value = event.currentTarget.valueAsNumber;
						updateFilters({ minimumConfidence: Number.isFinite(value) ? value : null });
					}}
				/>
			</label>
			<label class="flex items-center gap-2 text-xs text-text-muted">
				Zone
				<input
					type="text"
					value={filters.zone ?? ''}
					placeholder="Any"
					class="h-11 w-28 rounded-sm border border-hairline bg-raised px-2 text-xs outline-none placeholder:text-text-faint focus:border-ring focus:ring-1 focus:ring-ring md:h-8"
					oninput={(event) => updateFilters({ zone: event.currentTarget.value || null }, true)}
				/>
			</label>
			<label class="flex items-center gap-2 text-xs text-text-muted">
				Reported by
				<select
					value={filters.source ?? ''}
					class="h-11 rounded-sm border border-hairline bg-raised px-2 text-xs outline-none focus:border-ring focus:ring-1 focus:ring-ring md:h-8"
					onchange={(event) =>
						updateFilters({
							source: (event.currentTarget.value as RecordingEvent['source']) || null
						})}
				>
					<option value="">Any source</option>
					<option value="camera">Camera source</option>
					<option value="keeppeek">KeepPeek pipeline</option>
				</select>
			</label>
			{#if advancedSupported}
				<button
					type="button"
					class="h-11 rounded-sm border border-hairline bg-raised px-2.5 text-xs font-medium hover:bg-surface focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8"
					aria-expanded={advancedOpen}
					onclick={toggleAdvancedSearch}
				>
					{advancedOpen ? 'Hide advanced search' : 'Advanced search'}
				</button>
			{/if}
			<button
				type="button"
				class="ml-auto h-11 rounded-sm px-2.5 text-xs text-text-muted hover:bg-raised hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8"
				onclick={clearFilters}
			>
				Clear filters
			</button>
		</div>
	</section>

	{#if advancedSupported && advancedOpen}
		<div class="shrink-0 space-y-2">
			<EventExpressionBuilder
				draft={advancedDraft}
				{cameras}
				canConvertToCommon={convertibleCommonFilters !== null}
				semanticAvailable={semanticSupported}
				{normalizedSummary}
				{semanticSummary}
				diagnostics={plannerDiagnostics}
				onchange={(next) => (advancedDraft = next)}
				onapply={applyAdvancedSearch}
				onconvert={convertAdvancedToCommon}
			/>
			<SavedSearchControls
				searches={savedSearches}
				activeSearchId={activeSavedSearchId}
				draftValid={advancedDraftValid}
				busy={savedSearchBusy}
				error={savedSearchError}
				onload={applySavedSearch}
				onsave={(name, existing) => void saveCurrentSearch(name, existing)}
				ondelete={(record) => void deleteSavedSearch(record)}
			/>
		</div>
	{/if}

	{#if workflowIdentity}
		<div
			class="flex shrink-0 flex-wrap items-center gap-2 border-b border-hairline pb-2"
			role="group"
			aria-label="Bulk event review"
		>
			<button
				type="button"
				class="inline-flex min-h-11 items-center gap-2 rounded-sm border border-hairline px-3 text-xs disabled:opacity-40"
				disabled={workflow.busy || loading || visibleWorkflowStates.length === 0}
				onclick={() => void reviewScope('visible')}
				><CheckCheckIcon class="size-4" />Mark {visibleWorkflowStates.length} visible reviewed</button
			>
			<button
				type="button"
				class="inline-flex min-h-11 items-center gap-2 rounded-sm border border-hairline px-3 text-xs disabled:opacity-40"
				disabled={workflow.busy || workflow.selected.size === 0}
				onclick={() => void reviewScope('selected')}
				><CheckCheckIcon class="size-4" />Mark {workflow.selected.size} selected reviewed</button
			>
			{#if workflow.selected.size > 0}<button
					type="button"
					class="grid size-11 place-items-center rounded-sm text-text-muted hover:bg-raised"
					aria-label="Clear event selection"
					title="Clear event selection"
					onclick={clearWorkflowSelection}><XIcon class="size-4" /></button
				>{/if}
			<span class="ml-auto text-xs text-text-faint"
				>{workflowIdentity.localWorkspaceId ? 'Local workspace' : 'Your review queue'}</span
			>
		</div>
	{/if}
	<EventWorkflowNotice {workflow} onchanged={workflowChanged} />

	<div
		class="flex shrink-0 flex-wrap items-center gap-2 text-xs text-text-muted"
		role="status"
		aria-live="polite"
	>
		<span
			>{loading && records.length === 0
				? loadingEarlier
					? 'Loading earlier events'
					: 'Loading events'
				: workflowCounts
					? nextPageToken
						? `${records.length} of ${workflowCounts.total} events`
						: `${records.length} ${records.length === 1 ? 'event' : 'events'}`
					: `${records.length}${nextPageToken ? '+' : ''} ${records.length === 1 && !nextPageToken ? 'event' : 'events'}`}</span
		>
		<span aria-hidden="true">·</span>
		<span class="min-w-0 break-words"
			>{activeExpression
				? normalizedSummary || summarizeEventExpression(activeExpression)
				: eventFilterSummary(filters, nowMs, activeTimeZone)}</span
		>
		{#if workflowCounts}<span data-workflow-count class="ml-auto shrink-0 font-mono"
				>{workflowCounts.total} matching</span
			>{/if}
	</div>
	{#if recoveryNotice}
		<div class="shrink-0 border-y border-primary/30 bg-primary/10 px-4 py-2 text-xs" role="status">
			{recoveryNotice}
		</div>
	{/if}
	{#if selectionError}
		<div
			class="shrink-0 border-y border-hairline bg-raised px-4 py-2 text-xs text-text-muted"
			role="status"
		>
			{selectionError}
		</div>
	{/if}

	<div bind:this={resultsScroll} data-event-results-scroll class="min-h-0 flex-1 overflow-y-auto">
		{#if error}
			<div
				class="border-y border-destructive/40 bg-destructive/10 px-4 py-3 text-sm text-destructive"
				role="alert"
			>
				{error}
			</div>
		{:else if loading && records.length === 0}
			<div
				role="status"
				class="grid min-h-64 place-items-center border-y border-hairline text-sm text-text-muted"
			>
				{loadingEarlier ? 'Loading earlier events…' : 'Loading events…'}
			</div>
		{:else if records.length === 0}
			<div class="space-y-3">
				<EventNoResultsState
					clauses={noResultsClauses}
					title="No events found."
					description={`No events found for ${eventFilterSummary(filters, nowMs, activeTimeZone)}.`}
					suggestionLabel={noResultsSuggestion?.label}
					onloosen={noResultsSuggestion
						? () => updateFilters(noResultsSuggestion!.update)
						: undefined}
					onclear={clearFilters}
					class="min-h-64 rounded-md border border-dashed border-hairline-strong"
				/>
			</div>
		{:else}
			<div
				class="grid grid-cols-[repeat(auto-fill,minmax(min(100%,14rem),1fr))] gap-3"
				role="group"
				aria-label="Event results"
				oncontextmenu={handleEventContextMenu}
				onpointerdown={handleEventPointerDown}
				onpointermove={handleEventPointerMove}
				onpointerup={clearEventLongPress}
				onpointercancel={clearEventLongPress}
			>
				{#each visibleRecords as record, index (eventBrowserRecordKey(record))}
					<div class="flex min-w-0 flex-col">
						<EventResultCard
							{record}
							timeZone={activeTimeZone}
							previewState={previewStates[eventBrowserRecordKey(record)] ?? 'idle'}
							selected={selectedKey === eventBrowserRecordKey(record)}
							mobileVariant={index === 0 ? 'hero' : 'row'}
							tabindex={focusedKey === eventBrowserRecordKey(record) ||
							(focusedKey === null && index === 0)
								? 0
								: -1}
							onfocus={() => (focusedKey = eventBrowserRecordKey(record))}
							onkeydown={(event) => void moveEventFocus(event, record)}
							onclick={() => selectEventCard(record)}
							onpreviewrequest={() => requestEventPreview(record)}
						/>
						{#if workflowIdentity && record.event.workflow}
							<div class="flex items-center justify-between gap-1 px-1">
								<label class="grid size-11 shrink-0 place-items-center"
									><input
										type="checkbox"
										class="size-4 accent-primary"
										aria-label={`Select ${record.event.kind.replaceAll(/[-_]/g, ' ').trim() || 'event'} from ${cameraLabel(record.camera)}`}
										data-workflow-select={eventWorkflowKey(record.event.workflow)}
										checked={workflow.selected.has(eventWorkflowKey(record.event.workflow))}
										onchange={(event) => selectWorkflowRecord(record, event.currentTarget.checked)}
									/></label
								>
								<EventWorkflowControls
									value={record.event.workflow}
									{workflow}
									identity={workflowIdentity}
									onchanged={workflowChanged}
								/>
							</div>
						{/if}
					</div>
				{/each}
			</div>
			{#if pageIndex > pageTokenBase || nextPageToken || !hasExplicitRange}
				<nav
					class="flex flex-wrap items-center justify-center gap-3 py-2"
					aria-label="Event result pages"
				>
					<button
						type="button"
						class="h-11 rounded-sm border border-hairline px-3 text-xs disabled:opacity-40 md:h-9"
						disabled={pageIndex <= pageTokenBase || loading}
						onclick={showNewerEvents}
					>
						Newer events
					</button>
					<span class="font-mono text-2xs text-text-faint">
						{visibleResultStart}-{visibleResultEnd}{nextPageToken ? '+' : ''}
					</span>
					<button
						type="button"
						class="h-11 rounded-sm border border-hairline px-3 text-xs disabled:opacity-40 md:h-9"
						disabled={loadingEarlier || loading || !nextPageToken}
						onclick={() => void showEarlierEvents()}
					>
						{loadingEarlier ? 'Loading earlier...' : 'Earlier events'}
					</button>
					{#if !nextPageToken && !hasExplicitRange}
						<button
							type="button"
							class="h-11 rounded-sm border border-hairline bg-raised px-3 text-xs hover:bg-surface disabled:opacity-40 md:h-9"
							disabled={loading}
							onclick={() => stepDate(-1)}
						>
							Continue to {previousDayDate}
						</button>
					{/if}
				</nav>
			{/if}
		{/if}
	</div>
</div>

{#if eventContextActions}
	<button
		type="button"
		class="fixed inset-0 z-[70] cursor-default bg-transparent"
		aria-label="Close event actions"
		onclick={() => (eventContextActions = null)}
	></button>
	<div
		data-event-context-actions
		class="fixed z-[75] w-44 overflow-hidden rounded-md border border-hairline-strong bg-surface p-1 shadow-xl"
		style:left={`${eventContextActions.x}px`}
		style:top={`${eventContextActions.y}px`}
		role="menu"
		aria-label="Event actions"
		tabindex="-1"
		onkeydown={(event) => {
			if (event.key === 'Escape') eventContextActions = null;
		}}
	>
		<button
			type="button"
			class="flex min-h-11 w-full items-center rounded-sm px-3 text-left text-xs hover:bg-raised focus-visible:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset md:min-h-9"
			role="menuitem"
			onclick={() => selectRecord(eventContextActions!.record)}
		>
			Open details
		</button>
		{#if capabilities.supports(capabilityActions.exportMoment.capability)}
			<a
				href={eventExportHref(eventContextActions.record)}
				class="flex min-h-11 items-center rounded-sm px-3 text-xs font-semibold hover:bg-raised focus-visible:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset md:min-h-9"
				role="menuitem"
			>
				Export event
			</a>
		{/if}
	</div>
{/if}

{#if bookmarkLibraryOpen && workflowIdentity}
	<EventBookmarkLibrary
		rangeSharing={workflowIdentity.administrator &&
			capabilities.supports(capabilityActions.shareRecordingRange.capability)}
		date={filters.date}
		timeZone={activeTimeZone}
		{cameras}
		{workflow}
		identity={workflowIdentity}
		onclose={() => (bookmarkLibraryOpen = false)}
	/>
{/if}

{#if selectedRecord}
	<button
		type="button"
		class="fixed inset-0 z-[80] cursor-default bg-black/55"
		aria-label="Close event detail backdrop"
		onclick={closeDetail}
	></button>
	{#key eventBrowserRecordKey(selectedRecord)}
		<EventDetailDrawer
			sharingController={capabilities.supports(capabilityActions.shareRecordingRange.capability)
				? controlClient
				: undefined}
			record={workflowRecord(selectedRecord)}
			timeZone={activeTimeZone}
			{workflow}
			{workflowIdentity}
			onworkflowchanged={workflowChanged}
			previewState={previewStates[eventBrowserRecordKey(selectedRecord)] ?? 'idle'}
			returnHref={`${resolve('/events')}?${eventBrowserSearchParams(filters, selectedRecord)}`}
			alreadyExported={exportedEventIds.has(selectedRecord.event.id)}
			onclose={closeDetail}
			onpreviewretry={() => requestEventPreview(selectedRecord)}
			playClip
		/>
	{/key}
{/if}
