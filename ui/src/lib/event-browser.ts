import type { CameraListItem, RecordingEvent } from './types';
import type { EventPreviewKeyframe } from './control-client';
import {
	civilDateForTimestamp,
	civilDayBounds,
	civilTimeToUtcMs,
	formatFullTimestamp,
	formatTimeZoneBadge,
	isUtcTimeZone,
	parseCivilDateYmd,
	sanitizeTimeZone,
	shiftCivilDate
} from './display-timezone';
import { canonicalEventAttachment } from './event-presentation';
import { keepMomentSearchParams } from './keep-link';
import type { EventReviewFilter } from './event-workflow';
import {
	isEventConfidenceBand,
	MAX_EVENTS_DRILLDOWN_WINDOW_MS,
	type EventConfidenceBand
} from './activity-analytics';

export type EventImageFilter = 'all' | 'with' | 'without';

export type EventPreviewState = 'idle' | 'queued' | 'loading' | 'unavailable';

export type EventBrowserFilters = {
	date: string;
	startTime: string | null;
	endTime: string | null;
	rangeStartMs?: number | null;
	rangeEndMs?: number | null;
	cameraId: string | null;
	cameraIds?: string[];
	type: string | null;
	source: RecordingEvent['source'] | null;
	zone: string | null;
	missingZone?: boolean;
	minimumConfidence: number | null;
	confidenceBand?: EventConfidenceBand | null;
	image: EventImageFilter;
	query: string;
	review?: EventReviewFilter;
	bookmarks?: 'all' | 'bookmarked' | 'mine';
};

export type EventBrowserRecord = {
	camera: CameraListItem;
	event: RecordingEvent;
	previewKeyframe?: EventPreviewKeyframe;
	previewObjectUrl?: boolean;
};

export type EventNoResultsSuggestion = {
	label: string;
	count: number;
	update: Partial<EventBrowserFilters>;
};

const ISO_DATE = /^\d{4}-\d{2}-\d{2}$/;
const UTC_TIME = /^([01]\d|2[0-3]):([0-5]\d)$/;
export const EVENT_BROWSER_PAGE_SIZE = 18;
export const EVENT_BROWSER_INITIAL_WINDOW_MS = 5 * 60_000;
const EVENT_BROWSER_MAX_WINDOW_MS = 6 * 60 * 60_000;

export type EventBrowserWindowPreset = 'day' | '24h' | '7d' | '30d';

const EVENT_BROWSER_PRESET_DURATIONS_MS: Readonly<
	Record<Exclude<EventBrowserWindowPreset, 'day'>, number>
> = {
	'24h': 86_400_000,
	'7d': 7 * 86_400_000,
	'30d': 30 * 86_400_000
};

const EVENT_BROWSER_PRESET_RECENCY_MS = 10 * 60_000;

export function eventBrowserPresetRange(
	preset: Exclude<EventBrowserWindowPreset, 'day'>,
	nowMs = Date.now()
): { rangeStartMs: number; rangeEndMs: number } {
	const durationMs = Math.min(
		EVENT_BROWSER_PRESET_DURATIONS_MS[preset],
		MAX_EVENTS_DRILLDOWN_WINDOW_MS
	);
	return {
		rangeStartMs: nowMs - durationMs,
		rangeEndMs: nowMs
	};
}

export function activeEventBrowserPreset(
	filters: Pick<EventBrowserFilters, 'rangeStartMs' | 'rangeEndMs'>,
	nowMs = Date.now()
): EventBrowserWindowPreset {
	if (
		typeof filters.rangeStartMs !== 'number' ||
		typeof filters.rangeEndMs !== 'number' ||
		!Number.isFinite(filters.rangeStartMs) ||
		!Number.isFinite(filters.rangeEndMs) ||
		Math.abs(nowMs - filters.rangeEndMs) > EVENT_BROWSER_PRESET_RECENCY_MS
	) {
		return 'day';
	}
	const spanMs = filters.rangeEndMs - filters.rangeStartMs;
	for (const preset of ['24h', '7d', '30d'] as const) {
		if (Math.abs(spanMs - EVENT_BROWSER_PRESET_DURATIONS_MS[preset]) <= 60_000) {
			return preset;
		}
	}
	return 'day';
}

export function shiftEventBrowserDate(
	date: string,
	deltaDays: number,
	timeZone = 'UTC',
	nowMs = Date.now()
): string {
	if (!parseCivilDateYmd(date) || !Number.isInteger(deltaDays)) {
		return civilDateForTimestamp(nowMs, sanitizeTimeZone(timeZone));
	}
	return shiftCivilDate(date, deltaDays);
}

export type EventBrowserTimeWindow = {
	startMs: number;
	endMs: number;
	nextDurationMs: number;
};

export function eventKeepSearchParams(
	record: EventBrowserRecord,
	mode: 'timeline' | 'export',
	returnHref: string | null,
	eventsPath = '/events'
): URLSearchParams {
	return keepMomentSearchParams(
		{
			cameraId: record.camera.id,
			timestampMs: record.event.start_time_ms,
			eventId: record.event.id,
			streamPreference: 'main',
			mode,
			returnHref
		},
		eventsPath
	);
}

export function eventBrowserDayBounds(
	date: string,
	nowMs = Date.now(),
	timeZone = 'UTC'
): { startMs: number; endMs: number } {
	if (!parseCivilDateYmd(date)) {
		throw new Error('Event date is invalid.');
	}
	const bounds = civilDayBounds(date, sanitizeTimeZone(timeZone));
	return {
		startMs: bounds.startMs,
		endMs: nowMs >= bounds.startMs && nowMs < bounds.endMs ? nowMs : bounds.endMs
	};
}

export function eventBrowserQueryBounds(
	filters: Pick<
		EventBrowserFilters,
		'date' | 'startTime' | 'endTime' | 'rangeStartMs' | 'rangeEndMs'
	>,
	nowMs = Date.now(),
	timeZone = 'UTC'
): { startMs: number; endMs: number } {
	if (
		typeof filters.rangeStartMs === 'number' &&
		typeof filters.rangeEndMs === 'number' &&
		Number.isFinite(filters.rangeStartMs) &&
		Number.isFinite(filters.rangeEndMs) &&
		filters.rangeStartMs < filters.rangeEndMs &&
		filters.rangeEndMs - filters.rangeStartMs <= MAX_EVENTS_DRILLDOWN_WINDOW_MS
	) {
		return { startMs: filters.rangeStartMs, endMs: filters.rangeEndMs };
	}
	const tz = sanitizeTimeZone(timeZone);
	const day = eventBrowserDayBounds(filters.date, nowMs, tz);
	let startMs = day.startMs;
	if (filters.startTime) {
		const resolved = civilTimeToUtcMs(filters.date, filters.startTime, tz, 'earlier');
		if (!resolved.ok) {
			if (resolved.reason === 'nonexistent_dst_gap') {
				throw new Error(
					`Start time ${filters.startTime} does not exist on ${filters.date} in ${tz} due to daylight saving time.`
				);
			}
			throw new Error('Event time range is invalid.');
		}
		startMs = resolved.utcMs;
	}
	let requestedEndMs = day.endMs;
	if (filters.endTime) {
		const resolved = civilTimeToUtcMs(filters.date, filters.endTime, tz, 'later');
		if (!resolved.ok) {
			if (resolved.reason === 'nonexistent_dst_gap') {
				throw new Error(
					`End time ${filters.endTime} does not exist on ${filters.date} in ${tz} due to daylight saving time.`
				);
			}
			throw new Error('Event time range is invalid.');
		}
		requestedEndMs = resolved.utcMs;
	}
	const endMs = Math.min(requestedEndMs, day.endMs);
	if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || startMs >= endMs) {
		throw new Error('Event time range is invalid.');
	}
	return { startMs, endMs };
}

export function previousEventBrowserWindow(
	dayStartMs: number,
	cursorMs: number,
	durationMs: number
): EventBrowserTimeWindow | null {
	if (cursorMs <= dayStartMs) return null;
	return {
		startMs: Math.max(dayStartMs, cursorMs - durationMs),
		endMs: cursorMs,
		nextDurationMs: Math.min(durationMs * 2, EVENT_BROWSER_MAX_WINDOW_MS)
	};
}

export function parseEventBrowserFilters(
	params: Pick<URLSearchParams, 'get'>,
	fallbackDate: string
): EventBrowserFilters {
	const requestedDate = params.get('date');
	const confidenceValue = params.get('confidence');
	const parsedConfidence = confidenceValue === null ? Number.NaN : Number(confidenceValue);
	const requestedSource = params.get('source');
	const requestedImage = params.get('image');
	const requestedStartTime = params.get('from');
	const requestedEndTime = params.get('to');
	const requestedReview = params.get('review');
	const requestedBookmarks = params.get('bookmarks');
	const parsedRangeStart = params.get('startMs');
	const parsedRangeEnd = params.get('endMs');
	const rangeStartMs = parsedRangeStart !== null ? Number(parsedRangeStart) : Number.NaN;
	const rangeEndMs = parsedRangeEnd !== null ? Number(parsedRangeEnd) : Number.NaN;
	const hasValidRange =
		Number.isFinite(rangeStartMs) &&
		Number.isFinite(rangeEndMs) &&
		rangeStartMs < rangeEndMs &&
		rangeEndMs - rangeStartMs <= MAX_EVENTS_DRILLDOWN_WINDOW_MS;
	const rawCameras = params.get('cameras');
	const cameraIds = rawCameras
		? [
				...new Set(
					rawCameras
						.split(',')
						.map((entry) => entry.trim())
						.filter((entry) => entry.length > 0)
				)
			].slice(0, 127)
		: [];
	const requestedBand = params.get('confidenceBand');
	const confidenceBand = isEventConfidenceBand(requestedBand) ? requestedBand : null;
	const missingZone = params.get('missingZone') === '1';
	const startTime =
		requestedStartTime !== null && UTC_TIME.test(requestedStartTime) ? requestedStartTime : null;
	const endTime =
		requestedEndTime !== null && UTC_TIME.test(requestedEndTime) ? requestedEndTime : null;
	const validTimeRange = startTime === null || endTime === null || startTime < endTime;
	return {
		date: requestedDate !== null && ISO_DATE.test(requestedDate) ? requestedDate : fallbackDate,
		...(hasValidRange ? { rangeStartMs, rangeEndMs } : {}),
		...(cameraIds.length > 0 ? { cameraIds } : {}),
		...(missingZone ? { missingZone: true } : {}),
		...(confidenceBand ? { confidenceBand } : {}),
		...(requestedReview === 'unreviewed' ||
		requestedReview === 'reviewed' ||
		requestedReview === 'dismissed'
			? { review: requestedReview }
			: {}),
		...(requestedBookmarks === 'bookmarked' || requestedBookmarks === 'mine'
			? { bookmarks: requestedBookmarks }
			: {}),
		startTime: validTimeRange ? startTime : null,
		endTime: validTimeRange ? endTime : null,
		cameraId: clean(params.get('camera')),
		type: clean(params.get('type')),
		source: requestedSource === 'camera' || requestedSource === 'keeppeek' ? requestedSource : null,
		zone: clean(params.get('zone')),
		minimumConfidence:
			Number.isFinite(parsedConfidence) && parsedConfidence >= 0 && parsedConfidence <= 1
				? parsedConfidence
				: null,
		image: requestedImage === 'with' || requestedImage === 'without' ? requestedImage : 'all',
		query: params.get('q')?.trim() ?? ''
	};
}

export function eventBrowserSearchParams(
	filters: EventBrowserFilters,
	selected: EventBrowserRecord | null = null
): URLSearchParams {
	return new URLSearchParams({
		date: filters.date,
		...(typeof filters.rangeStartMs === 'number' && typeof filters.rangeEndMs === 'number'
			? {
					startMs: String(Math.trunc(filters.rangeStartMs)),
					endMs: String(Math.trunc(filters.rangeEndMs))
				}
			: {}),
		...(filters.review && filters.review !== 'all' ? { review: filters.review } : {}),
		...(filters.bookmarks && filters.bookmarks !== 'all' ? { bookmarks: filters.bookmarks } : {}),
		...(filters.startTime ? { from: filters.startTime } : {}),
		...(filters.endTime ? { to: filters.endTime } : {}),
		...(filters.cameraId ? { camera: filters.cameraId } : {}),
		...(filters.cameraIds && filters.cameraIds.length > 0 && !filters.cameraId
			? { cameras: filters.cameraIds.join(',') }
			: {}),
		...(filters.type ? { type: filters.type } : {}),
		...(filters.source ? { source: filters.source } : {}),
		...(filters.zone ? { zone: filters.zone } : {}),
		...(filters.missingZone ? { missingZone: '1' } : {}),
		...(filters.minimumConfidence === null
			? {}
			: { confidence: String(filters.minimumConfidence) }),
		...(filters.confidenceBand ? { confidenceBand: filters.confidenceBand } : {}),
		...(filters.image === 'all' ? {} : { image: filters.image }),
		...(filters.query ? { q: filters.query } : {}),
		...(selected ? { event: selected.event.id, eventCamera: selected.camera.id } : {})
	});
}

export function filterEventBrowserRecords(
	records: readonly EventBrowserRecord[],
	filters: EventBrowserFilters
): EventBrowserRecord[] {
	const query = filters.query.toLocaleLowerCase();
	return records
		.filter((record) => {
			if (filters.cameraId !== null && record.camera.id !== filters.cameraId) return false;
			if (
				filters.type !== null &&
				record.event.kind.toLocaleLowerCase() !== filters.type.toLocaleLowerCase()
			) {
				return false;
			}
			if (filters.source !== null && record.event.source !== filters.source) return false;
			if (
				filters.zone !== null &&
				record.event.zone?.toLocaleLowerCase() !== filters.zone.toLocaleLowerCase()
			) {
				return false;
			}
			if (
				filters.minimumConfidence !== null &&
				(record.event.confidence === null || record.event.confidence < filters.minimumConfidence)
			) {
				return false;
			}
			if (filters.image === 'with' && !eventHasImage(record.event)) return false;
			if (filters.image === 'without' && eventHasImage(record.event)) return false;
			if (!query) return true;
			return [
				record.event.kind,
				record.event.source,
				record.event.zone,
				record.camera.id,
				record.camera.name
			]
				.filter((value): value is string => value !== null)
				.some((value) => value.toLocaleLowerCase().includes(query));
		})
		.toSorted((left, right) => right.event.start_time_ms - left.event.start_time_ms);
}

export function eventHasImage(event: RecordingEvent): boolean {
	return (
		event.thumbnail_url !== null ||
		canonicalEventAttachment(event.attachments ?? [], event.canonical_attachment_id) !== null
	);
}

export function eventBrowserRecordKey(record: EventBrowserRecord): string {
	return `${encodeURIComponent(record.camera.id)}:${encodeURIComponent(record.event.id)}`;
}

export function eventFilterSummary(
	filters: EventBrowserFilters,
	nowMs = Date.now(),
	timeZone = 'UTC'
): string {
	const tz = sanitizeTimeZone(timeZone);
	const utc = isUtcTimeZone(tz);
	const zoneBadge = utc
		? 'UTC'
		: formatTimeZoneBadge(
				parseCivilDateYmd(filters.date) ? civilDayBounds(filters.date, tz).startMs : nowMs,
				tz
			);
	const hasExplicitRange =
		typeof filters.rangeStartMs === 'number' &&
		typeof filters.rangeEndMs === 'number' &&
		filters.rangeStartMs < filters.rangeEndMs;
	const activePreset = activeEventBrowserPreset(filters, nowMs);
	const presetLabel =
		activePreset === '24h'
			? 'in the last 24 hours'
			: activePreset === '7d'
				? 'in the last 7 days'
				: activePreset === '30d'
					? 'in the last 30 days'
					: null;
	const clauses = [
		filters.review && filters.review !== 'all' ? filters.review : null,
		filters.bookmarks === 'mine'
			? 'bookmarked by me'
			: filters.bookmarks === 'bookmarked'
				? 'bookmarked'
				: null,
		hasExplicitRange
			? (presetLabel ??
				(utc
					? `${new Date(filters.rangeStartMs!).toISOString()} to ${new Date(filters.rangeEndMs!).toISOString()}`
					: `${formatFullTimestamp(filters.rangeStartMs!, tz)} to ${formatFullTimestamp(filters.rangeEndMs!, tz)}`))
			: null,
		!hasExplicitRange && filters.startTime ? `from ${filters.startTime} ${zoneBadge}` : null,
		!hasExplicitRange && filters.endTime ? `until ${filters.endTime} ${zoneBadge}` : null,
		filters.cameraId
			? `camera ${filters.cameraId}`
			: filters.cameraIds && filters.cameraIds.length > 0
				? `${filters.cameraIds.length} cameras`
				: null,
		filters.type ? `type ${filters.type}` : null,
		filters.source ? `source ${filters.source}` : null,
		filters.missingZone ? 'missing zone' : filters.zone ? `zone ${filters.zone}` : null,
		filters.confidenceBand ? `confidence band ${filters.confidenceBand}` : null,
		filters.minimumConfidence === null ? null : `confidence at least ${filters.minimumConfidence}`,
		filters.image === 'with'
			? 'with images'
			: filters.image === 'without'
				? 'without images'
				: null,
		filters.query ? `matching “${filters.query}”` : null
	].filter((clause): clause is string => clause !== null);
	if (hasExplicitRange) return clauses.join(', ');
	const dateSuffix = utc ? `on ${filters.date}` : `on ${filters.date} (${zoneBadge})`;
	return clauses.length === 0 ? dateSuffix : `${clauses.join(', ')} ${dateSuffix}`;
}

export function eventNoResultsSuggestion(
	records: readonly EventBrowserRecord[],
	filters: EventBrowserFilters
): EventNoResultsSuggestion | null {
	const candidates: Array<{
		label: (count: number) => string;
		update: Partial<EventBrowserFilters>;
	}> = [
		...(filters.query
			? [
					{
						label: (count: number) => `Clear “${filters.query}” · ${count} results`,
						update: { query: '' }
					}
				]
			: []),
		...(filters.minimumConfidence !== null
			? [
					{
						label: (count: number) => `Remove confidence limit · ${count} results`,
						update: { minimumConfidence: null }
					}
				]
			: []),
		...(filters.cameraId
			? [{ label: (count: number) => `Any camera · ${count} results`, update: { cameraId: null } }]
			: []),
		...(filters.type
			? [{ label: (count: number) => `Any event type · ${count} results`, update: { type: null } }]
			: []),
		...(filters.source
			? [{ label: (count: number) => `Any source · ${count} results`, update: { source: null } }]
			: []),
		...(filters.zone
			? [{ label: (count: number) => `Any zone · ${count} results`, update: { zone: null } }]
			: []),
		...(filters.image !== 'all'
			? [
					{
						label: (count: number) => `Any image state · ${count} results`,
						update: { image: 'all' as const }
					}
				]
			: [])
	];
	return (
		candidates
			.map((candidate) => {
				const count = filterEventBrowserRecords(records, {
					...filters,
					...candidate.update
				}).length;
				return { label: candidate.label(count), count, update: candidate.update };
			})
			.filter((candidate) => candidate.count > 0)
			.toSorted((left, right) => left.count - right.count)[0] ?? null
	);
}

function clean(value: string | null): string | null {
	const cleaned = value?.trim() ?? '';
	return cleaned ? cleaned : null;
}
