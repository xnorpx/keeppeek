export type DisplayTimeZonePreference = 'utc' | 'site' | 'browser';

export const DISPLAY_TIMEZONE_STORAGE_KEY = 'keeppeek-display-timezone';

export type DisplayTimeZoneOption = {
	id: DisplayTimeZonePreference;
	label: string;
	description: string;
};

export const DISPLAY_TIMEZONE_OPTIONS: readonly DisplayTimeZoneOption[] = [
	{
		id: 'utc',
		label: 'UTC',
		description: 'Always display coordinated universal time (storage canonical).'
	},
	{
		id: 'site',
		label: 'Site',
		description: 'Use the server site time zone reported in live server health.'
	},
	{
		id: 'browser',
		label: 'Browser',
		description: 'Use this browser operating system time zone.'
	}
];

export type ResolvedDisplayTimeZone = {
	mode: DisplayTimeZonePreference;
	timeZone: string;
	label: string;
	shortLabel: string;
	fallbackReason: string | null;
};

export type CivilDayBounds = {
	date: string;
	timeZone: string;
	startMs: number;
	endMs: number;
	durationMs: number;
	hasSpringGap: boolean;
	hasFallFold: boolean;
};

export type CivilTimeCandidate = {
	utcMs: number;
	offsetMs: number;
	offsetLabel: string;
};

export type CivilTimeResolution =
	| {
			ok: true;
			utcMs: number;
			ambiguous: boolean;
			candidates: CivilTimeCandidate[];
	  }
	| {
			ok: false;
			reason: 'nonexistent_dst_gap' | 'invalid_format';
	  };

export type CivilTimePartsInput = {
	hour: number;
	minute: number;
	second?: number;
	millisecond?: number;
	offsetMs?: number;
};

export type CivilParts = {
	year: number;
	month: number;
	day: number;
	hour: number;
	minute: number;
	second: number;
};

const DAY_MS = 86_400_000;
const HOUR_MS = 3_600_000;
const MINUTE_MS = 60_000;
const PROBE_WINDOW_MS = 3 * HOUR_MS;
const MAX_TIMEZONE_NAME_BYTES = 128;
const MAX_CIVIL_DATE_SPAN_DAYS = 36_600;
const MAX_FORMATTER_CACHE_ENTRIES = 128;
const MAX_VALIDITY_CACHE_ENTRIES = 128;
const MAX_TIMELINE_TICKS = 4_096;
const ISO_DATE_RE = /^(\d{4})-(\d{2})-(\d{2})$/;
const TIME_INPUT_RE =
	/^(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?(?:\s*(Z|[+-]\d{2}(?::?\d{2})?))?$/i;
// ponytail: fixed English month abbreviations keep full and short timestamps byte-identical across OS ICU/CLDR versions (e.g. macOS " at " vs ", " and "Sept" vs "Sep").
const SHORT_MONTHS = [
	'Jan',
	'Feb',
	'Mar',
	'Apr',
	'May',
	'Jun',
	'Jul',
	'Aug',
	'Sep',
	'Oct',
	'Nov',
	'Dec'
] as const;

// ponytail: bounded FIFO cache avoids per-tick Intl.DateTimeFormat allocations; switch to LRU if operator profiles cycle >128 zones.
const formatterCache = new Map<string, Intl.DateTimeFormat>();
const validityCache = new Map<string, boolean>();

function cachedFormatter(
	locale: string | undefined,
	key: string,
	options: Intl.DateTimeFormatOptions
): Intl.DateTimeFormat {
	const cacheKey = `${locale ?? 'default'}|${key}`;
	const existing = formatterCache.get(cacheKey);
	if (existing) return existing;
	const created = new Intl.DateTimeFormat(locale, options);
	if (formatterCache.size >= MAX_FORMATTER_CACHE_ENTRIES) {
		const oldestKey = formatterCache.keys().next().value;
		if (oldestKey !== undefined) formatterCache.delete(oldestKey);
	}
	formatterCache.set(cacheKey, created);
	return created;
}

export function clearDisplayTimeZoneCachesForTest(): void {
	formatterCache.clear();
	validityCache.clear();
}

export function normalizeDisplayTimeZonePreference(
	value: string | null | undefined
): DisplayTimeZonePreference {
	return value === 'site' || value === 'browser' ? value : 'utc';
}

export function isValidIanaTimeZone(value: string | null | undefined): value is string {
	if (typeof value !== 'string') return false;
	const trimmed = value.trim();
	if (trimmed.length === 0 || trimmed.length !== value.length) return false;
	if (trimmed.length > MAX_TIMEZONE_NAME_BYTES) return false;
	for (let index = 0; index < trimmed.length; index += 1) {
		const code = trimmed.charCodeAt(index);
		if (code < 0x21 || code === 0x7f) return false;
	}
	const cached = validityCache.get(trimmed);
	if (cached !== undefined) return cached;
	let valid = false;
	try {
		new Intl.DateTimeFormat('en-US', { timeZone: trimmed });
		valid = true;
	} catch {
		valid = false;
	}
	if (validityCache.size >= MAX_VALIDITY_CACHE_ENTRIES) {
		const oldestKey = validityCache.keys().next().value;
		if (oldestKey !== undefined) validityCache.delete(oldestKey);
	}
	validityCache.set(trimmed, valid);
	return valid;
}

export function detectBrowserTimeZone(): string | null {
	try {
		const candidate = Intl.DateTimeFormat().resolvedOptions().timeZone;
		return isValidIanaTimeZone(candidate) ? candidate : null;
	} catch {
		return null;
	}
}

export function isUtcTimeZone(timeZone: string): boolean {
	return timeZone === 'UTC' || timeZone === 'Etc/UTC' || timeZone === 'Etc/GMT';
}

export function sanitizeTimeZone(timeZone: string | null | undefined): string {
	return isValidIanaTimeZone(timeZone) ? timeZone : 'UTC';
}

export function resolveDisplayTimeZone(
	preference: DisplayTimeZonePreference,
	serverTimeZoneName: string | null | undefined,
	browserTimeZoneName: string | null | undefined,
	referenceMs = Date.now()
): ResolvedDisplayTimeZone {
	if (preference === 'utc') {
		return {
			mode: 'utc',
			timeZone: 'UTC',
			label: 'UTC',
			shortLabel: 'UTC',
			fallbackReason: null
		};
	}
	if (preference === 'site') {
		if (isValidIanaTimeZone(serverTimeZoneName)) {
			const shortLabel = formatTimeZoneBadge(referenceMs, serverTimeZoneName);
			return {
				mode: 'site',
				timeZone: serverTimeZoneName,
				label: isUtcTimeZone(serverTimeZoneName) ? 'UTC' : `${serverTimeZoneName} (${shortLabel})`,
				shortLabel,
				fallbackReason: null
			};
		}
		return {
			mode: 'site',
			timeZone: 'UTC',
			label: 'UTC (site unavailable)',
			shortLabel: 'UTC',
			fallbackReason: serverTimeZoneName
				? 'The server reported an unrecognized time zone. Displaying UTC.'
				: 'Server time zone is unavailable. Displaying UTC.'
		};
	}
	if (isValidIanaTimeZone(browserTimeZoneName)) {
		const shortLabel = formatTimeZoneBadge(referenceMs, browserTimeZoneName);
		return {
			mode: 'browser',
			timeZone: browserTimeZoneName,
			label: isUtcTimeZone(browserTimeZoneName) ? 'UTC' : `${browserTimeZoneName} (${shortLabel})`,
			shortLabel,
			fallbackReason: null
		};
	}
	return {
		mode: 'browser',
		timeZone: 'UTC',
		label: 'UTC (browser unavailable)',
		shortLabel: 'UTC',
		fallbackReason: 'Browser time zone is unavailable. Displaying UTC.'
	};
}

export function civilPartsAt(utcMs: number, timeZone: string): CivilParts {
	const tz = sanitizeTimeZone(timeZone);
	if (isUtcTimeZone(tz)) {
		const date = new Date(utcMs);
		return {
			year: date.getUTCFullYear(),
			month: date.getUTCMonth() + 1,
			day: date.getUTCDate(),
			hour: date.getUTCHours(),
			minute: date.getUTCMinutes(),
			second: date.getUTCSeconds()
		};
	}
	const formatter = cachedFormatter('en-CA', `parts|${tz}`, {
		timeZone: tz,
		year: 'numeric',
		month: '2-digit',
		day: '2-digit',
		hour: '2-digit',
		minute: '2-digit',
		second: '2-digit',
		hourCycle: 'h23'
	});
	const parts = formatter.formatToParts(utcMs);
	let year = 1970;
	let month = 1;
	let day = 1;
	let hour = 0;
	let minute = 0;
	let second = 0;
	for (const part of parts) {
		if (part.type === 'year') year = Number(part.value);
		else if (part.type === 'month') month = Number(part.value);
		else if (part.type === 'day') day = Number(part.value);
		else if (part.type === 'hour') hour = Number(part.value) % 24;
		else if (part.type === 'minute') minute = Number(part.value);
		else if (part.type === 'second') second = Number(part.value);
	}
	return { year, month, day, hour, minute, second };
}

export function timeZoneOffsetMs(utcMs: number, timeZone: string): number {
	const tz = sanitizeTimeZone(timeZone);
	if (isUtcTimeZone(tz)) return 0;
	const wholeSecondsMs = Math.floor(utcMs / 1_000) * 1_000;
	const parts = civilPartsAt(wholeSecondsMs, tz);
	const wallAsUtcMs = Date.UTC(
		parts.year,
		parts.month - 1,
		parts.day,
		parts.hour,
		parts.minute,
		parts.second,
		0
	);
	return wallAsUtcMs - wholeSecondsMs;
}

export function formatOffsetColon(offsetMs: number): string {
	const sign = offsetMs >= 0 ? '+' : '-';
	const totalMinutes = Math.round(Math.abs(offsetMs) / MINUTE_MS);
	const hours = String(Math.floor(totalMinutes / 60)).padStart(2, '0');
	const minutes = String(totalMinutes % 60).padStart(2, '0');
	return `${sign}${hours}:${minutes}`;
}

export function formatOffsetCompact(offsetMs: number): string {
	const sign = offsetMs >= 0 ? '+' : '-';
	const totalMinutes = Math.round(Math.abs(offsetMs) / MINUTE_MS);
	const hours = Math.floor(totalMinutes / 60);
	const minutes = totalMinutes % 60;
	const paddedHours = String(hours).padStart(2, '0');
	return minutes === 0
		? `${sign}${paddedHours}`
		: `${sign}${paddedHours}:${String(minutes).padStart(2, '0')}`;
}

export function formatUtcOffsetShort(offsetMs: number): string {
	if (offsetMs === 0) return 'UTC';
	const sign = offsetMs > 0 ? '+' : '-';
	const totalMinutes = Math.round(Math.abs(offsetMs) / MINUTE_MS);
	const hours = Math.floor(totalMinutes / 60);
	const minutes = totalMinutes % 60;
	return minutes === 0
		? `UTC${sign}${hours}`
		: `UTC${sign}${hours}:${String(minutes).padStart(2, '0')}`;
}

export function formatTimeZoneBadge(utcMs: number, timeZone: string): string {
	const tz = sanitizeTimeZone(timeZone);
	if (isUtcTimeZone(tz)) return 'UTC';
	const offsetMs = timeZoneOffsetMs(utcMs, tz);
	const utcOffset = formatUtcOffsetShort(offsetMs);
	const formatter = cachedFormatter('en-US', `tzname|${tz}`, {
		timeZone: tz,
		hour: '2-digit',
		timeZoneName: 'short'
	});
	const zoneName =
		formatter
			.formatToParts(utcMs)
			.find((part) => part.type === 'timeZoneName')
			?.value.trim() ?? '';
	if (!zoneName || /^(?:GMT|UTC)(?:[+-]|$)/i.test(zoneName)) {
		return utcOffset;
	}
	return `${zoneName} / ${utcOffset}`;
}

export function parseCivilDateYmd(
	dateYmd: string
): { year: number; month: number; day: number } | null {
	const match = ISO_DATE_RE.exec(dateYmd);
	if (!match) return null;
	const year = Number(match[1]);
	const month = Number(match[2]);
	const day = Number(match[3]);
	const probe = new Date(Date.UTC(year, month - 1, day));
	if (
		probe.getUTCFullYear() !== year ||
		probe.getUTCMonth() + 1 !== month ||
		probe.getUTCDate() !== day
	) {
		return null;
	}
	return { year, month, day };
}

function formatYmd(year: number, month: number, day: number): string {
	return `${String(year).padStart(4, '0')}-${String(month).padStart(2, '0')}-${String(day).padStart(2, '0')}`;
}

export function civilDateForTimestamp(utcMs: number, timeZone: string): string {
	const parts = civilPartsAt(utcMs, timeZone);
	return formatYmd(parts.year, parts.month, parts.day);
}

export function shiftCivilDate(dateYmd: string, deltaDays: number): string {
	const parsed = parseCivilDateYmd(dateYmd);
	if (!parsed || !Number.isInteger(deltaDays)) {
		throw new Error(`Invalid civil date shift: ${dateYmd} by ${deltaDays} days.`);
	}
	const shifted = new Date(Date.UTC(parsed.year, parsed.month - 1, parsed.day + deltaDays));
	return formatYmd(shifted.getUTCFullYear(), shifted.getUTCMonth() + 1, shifted.getUTCDate());
}

function resolveCivilWallClockCandidates(
	year: number,
	month: number,
	day: number,
	hour: number,
	minute: number,
	second: number,
	millisecond: number,
	timeZone: string
): CivilTimeCandidate[] {
	const tz = sanitizeTimeZone(timeZone);
	const wallAsUtcMs = Date.UTC(year, month - 1, day, hour, minute, second, 0);
	if (isUtcTimeZone(tz)) {
		return [{ utcMs: wallAsUtcMs + millisecond, offsetMs: 0, offsetLabel: '+00:00' }];
	}
	const initialOffsetMs = timeZoneOffsetMs(wallAsUtcMs, tz);
	const guessMs = wallAsUtcMs - initialOffsetMs;
	const seen = new Map<number, CivilTimeCandidate>();
	for (const probeMs of [guessMs - PROBE_WINDOW_MS, guessMs, guessMs + PROBE_WINDOW_MS]) {
		const offsetMs = timeZoneOffsetMs(probeMs, tz);
		const candidateWholeMs = wallAsUtcMs - offsetMs;
		if (seen.has(candidateWholeMs)) continue;
		const verified = civilPartsAt(candidateWholeMs, tz);
		if (
			verified.year === year &&
			verified.month === month &&
			verified.day === day &&
			verified.hour === hour &&
			verified.minute === minute &&
			verified.second === second
		) {
			seen.set(candidateWholeMs, {
				utcMs: candidateWholeMs + millisecond,
				offsetMs,
				offsetLabel: formatOffsetColon(offsetMs)
			});
		}
	}
	return [...seen.values()].toSorted((left, right) => left.utcMs - right.utcMs);
}

function startOfCivilDayUtcMs(dateYmd: string, timeZone: string): number {
	const parsed = parseCivilDateYmd(dateYmd);
	if (!parsed) throw new Error(`Invalid civil date: ${dateYmd}`);
	const tz = sanitizeTimeZone(timeZone);
	if (isUtcTimeZone(tz)) {
		return Date.UTC(parsed.year, parsed.month - 1, parsed.day, 0, 0, 0, 0);
	}
	const candidates = resolveCivilWallClockCandidates(
		parsed.year,
		parsed.month,
		parsed.day,
		0,
		0,
		0,
		0,
		tz
	);
	if (candidates.length > 0) return candidates[0]!.utcMs;

	// Rare midnight spring-forward gap (e.g. America/Havana): locate exact second civil date begins.
	const wallAsUtcMs = Date.UTC(parsed.year, parsed.month - 1, parsed.day, 0, 0, 0, 0);
	const guessMs = wallAsUtcMs - timeZoneOffsetMs(wallAsUtcMs, tz);
	let lowSec = Math.floor((guessMs - PROBE_WINDOW_MS) / 1_000);
	let highSec = Math.ceil((guessMs + PROBE_WINDOW_MS) / 1_000);
	for (let step = 0; step < 32 && lowSec < highSec; step += 1) {
		const midSec = Math.floor((lowSec + highSec) / 2);
		if (civilDateForTimestamp(midSec * 1_000, tz) < dateYmd) {
			lowSec = midSec + 1;
		} else {
			highSec = midSec;
		}
	}
	return lowSec * 1_000;
}

export function civilDayBounds(dateYmd: string, timeZone: string): CivilDayBounds {
	const tz = sanitizeTimeZone(timeZone);
	const startMs = startOfCivilDayUtcMs(dateYmd, tz);
	const nextDate = shiftCivilDate(dateYmd, 1);
	const endMs = startOfCivilDayUtcMs(nextDate, tz);
	const durationMs = endMs - startMs;
	return {
		date: dateYmd,
		timeZone: tz,
		startMs,
		endMs,
		durationMs,
		hasSpringGap: durationMs < DAY_MS,
		hasFallFold: durationMs > DAY_MS
	};
}

function parseExplicitOffsetMs(raw: string | undefined): number | undefined {
	if (!raw) return undefined;
	if (raw.toUpperCase() === 'Z') return 0;
	const sign = raw.startsWith('-') ? -1 : 1;
	const digits = raw.slice(1).replace(':', '');
	const hours = Number(digits.slice(0, 2));
	const minutes = digits.length === 4 ? Number(digits.slice(2, 4)) : 0;
	if (hours > 14 || minutes > 59) return Number.NaN;
	return sign * (hours * 60 + minutes) * MINUTE_MS;
}

function parseTimeInput(input: string | CivilTimePartsInput): {
	hour: number;
	minute: number;
	second: number;
	millisecond: number;
	offsetMs?: number;
} | null {
	if (typeof input !== 'string') {
		const hour = input.hour;
		const minute = input.minute;
		const second = input.second ?? 0;
		const millisecond = input.millisecond ?? 0;
		if (
			!Number.isInteger(hour) ||
			!Number.isInteger(minute) ||
			!Number.isInteger(second) ||
			!Number.isInteger(millisecond) ||
			hour < 0 ||
			hour > 23 ||
			minute < 0 ||
			minute > 59 ||
			second < 0 ||
			second > 59 ||
			millisecond < 0 ||
			millisecond > 999
		) {
			return null;
		}
		return { hour, minute, second, millisecond, offsetMs: input.offsetMs };
	}
	const match = TIME_INPUT_RE.exec(input.trim());
	if (!match) return null;
	const hour = Number(match[1]);
	const minute = Number(match[2]);
	const second = match[3] ? Number(match[3]) : 0;
	const millisecond = match[4] ? Number(match[4].padEnd(3, '0')) : 0;
	const offsetMs = parseExplicitOffsetMs(match[5]);
	if (
		hour > 23 ||
		minute > 59 ||
		second > 59 ||
		(offsetMs !== undefined && !Number.isFinite(offsetMs))
	) {
		return null;
	}
	return { hour, minute, second, millisecond, offsetMs };
}

export function civilTimeToUtcMs(
	dateYmd: string,
	time: string | CivilTimePartsInput,
	timeZone: string,
	foldPreference: 'earlier' | 'later' | number = 'earlier'
): CivilTimeResolution {
	const parsedDate = parseCivilDateYmd(dateYmd);
	const parsedTime = parseTimeInput(time);
	if (!parsedDate || !parsedTime) {
		return { ok: false, reason: 'invalid_format' };
	}
	const candidates = resolveCivilWallClockCandidates(
		parsedDate.year,
		parsedDate.month,
		parsedDate.day,
		parsedTime.hour,
		parsedTime.minute,
		parsedTime.second,
		parsedTime.millisecond,
		timeZone
	);
	if (candidates.length === 0) {
		return { ok: false, reason: 'nonexistent_dst_gap' };
	}
	const explicitOffsetMs = parsedTime.offsetMs;
	if (explicitOffsetMs !== undefined) {
		const matched = candidates.find((candidate) => candidate.offsetMs === explicitOffsetMs);
		if (!matched) return { ok: false, reason: 'invalid_format' };
		return {
			ok: true,
			utcMs: matched.utcMs,
			ambiguous: false,
			candidates
		};
	}
	const ambiguous = candidates.length > 1;
	let chosen = candidates[0]!;
	if (ambiguous) {
		if (foldPreference === 'later') {
			chosen = candidates[candidates.length - 1]!;
		} else if (typeof foldPreference === 'number') {
			chosen = candidates.find((candidate) => candidate.offsetMs === foldPreference) ?? chosen;
		}
	}
	return {
		ok: true,
		utcMs: chosen.utcMs,
		ambiguous,
		candidates
	};
}

export function isFoldInstant(utcMs: number, timeZone: string): boolean {
	const tz = sanitizeTimeZone(timeZone);
	if (isUtcTimeZone(tz)) return false;
	const parts = civilPartsAt(utcMs, tz);
	return (
		resolveCivilWallClockCandidates(
			parts.year,
			parts.month,
			parts.day,
			parts.hour,
			parts.minute,
			parts.second,
			0,
			tz
		).length > 1
	);
}

export function availableCivilDatesFromRanges(
	ranges: ReadonlyArray<{ startMs: number; endMs: number }>,
	timeZone: string
): string[] {
	const tz = sanitizeTimeZone(timeZone);
	const dates = new Set<string>();
	for (const range of ranges) {
		if (
			!Number.isFinite(range.startMs) ||
			!Number.isFinite(range.endMs) ||
			range.endMs <= range.startMs
		) {
			continue;
		}
		const startDate = civilDateForTimestamp(range.startMs, tz);
		const endDate = civilDateForTimestamp(range.endMs - 1, tz);
		let cursor = startDate;
		for (let step = 0; step < MAX_CIVIL_DATE_SPAN_DAYS; step += 1) {
			dates.add(cursor);
			if (cursor >= endDate) break;
			cursor = shiftCivilDate(cursor, 1);
		}
	}
	return [...dates].toSorted().toReversed();
}

export function formatTimeOfDay(
	utcMs: number,
	timeZone: string,
	options: {
		seconds?: boolean;
		milliseconds?: boolean | 'always';
		includeZone?: boolean;
		includeFoldOffset?: boolean;
	} = {}
): string {
	const tz = sanitizeTimeZone(timeZone);
	const parts = civilPartsAt(utcMs, tz);
	const hh = String(parts.hour).padStart(2, '0');
	const mm = String(parts.minute).padStart(2, '0');
	let text = `${hh}:${mm}`;
	if (options.seconds || options.milliseconds) {
		const ss = String(parts.second).padStart(2, '0');
		text += `:${ss}`;
		if (options.milliseconds) {
			const ms = Math.floor(((utcMs % 1_000) + 1_000) % 1_000);
			if (options.milliseconds === 'always' || ms > 0) {
				text += `.${String(ms).padStart(3, '0')}`;
			}
		}
	}
	if (options.includeFoldOffset && isFoldInstant(utcMs, tz)) {
		text += ` (${formatOffsetCompact(timeZoneOffsetMs(utcMs, tz))})`;
	}
	if (options.includeZone) {
		text += ` ${formatTimeZoneBadge(utcMs, tz)}`;
	}
	return text;
}

export function formatAxisTick(
	utcMs: number,
	dayEndMs: number,
	timeZone: string,
	isFoldDay = false
): string {
	if (utcMs === dayEndMs) return '24:00';
	return formatTimeOfDay(utcMs, timeZone, {
		seconds: false,
		includeFoldOffset: isFoldDay
	});
}

export function formatFullTimestamp(
	utcMs: number,
	timeZone: string,
	options: { seconds?: boolean; milliseconds?: boolean; includeYear?: boolean } = {}
): string {
	const tz = sanitizeTimeZone(timeZone);
	const parts = civilPartsAt(utcMs, tz);
	const includeSeconds = options.seconds ?? true;
	const includeYear = options.includeYear ?? true;
	const month = SHORT_MONTHS[parts.month - 1] ?? '';
	const datePart = includeYear ? `${parts.day} ${month} ${parts.year}` : `${parts.day} ${month}`;
	const hh = String(parts.hour).padStart(2, '0');
	const mm = String(parts.minute).padStart(2, '0');
	let timePart = `${hh}:${mm}`;
	if (includeSeconds || options.milliseconds) {
		timePart += `:${String(parts.second).padStart(2, '0')}`;
	}
	if (options.milliseconds) {
		const ms = Math.floor(((utcMs % 1_000) + 1_000) % 1_000);
		timePart += `.${String(ms).padStart(3, '0')}`;
	}
	return `${datePart}, ${timePart} ${formatTimeZoneBadge(utcMs, tz)}`;
}

export function formatShortDayMonth(utcMs: number, timeZone: string): string {
	const parts = civilPartsAt(utcMs, timeZone);
	const month = SHORT_MONTHS[parts.month - 1] ?? '';
	return `${parts.day} ${month}`;
}

export function formatCivilDate(
	dateYmd: string,
	style: 'compact' | 'medium' | 'long' | 'month' = 'medium'
): string {
	const parsed = parseCivilDateYmd(dateYmd);
	if (!parsed) return dateYmd;
	const noonUtcMs = Date.UTC(parsed.year, parsed.month - 1, parsed.day, 12, 0, 0);
	const options: Intl.DateTimeFormatOptions =
		style === 'compact'
			? { day: 'numeric', month: 'short', timeZone: 'UTC' }
			: style === 'long'
				? { weekday: 'long', month: 'long', day: 'numeric', year: 'numeric', timeZone: 'UTC' }
				: style === 'month'
					? { month: 'long', year: 'numeric', timeZone: 'UTC' }
					: { weekday: 'short', month: 'short', day: 'numeric', year: 'numeric', timeZone: 'UTC' };
	return cachedFormatter(undefined, `civil-date|${style}`, options).format(noonUtcMs);
}

export function formatPreciseFrameTimeNs(ns: bigint, timeZone: string): string {
	const NANOS_PER_SECOND = 1_000_000_000n;
	const fraction = ((ns % NANOS_PER_SECOND) + NANOS_PER_SECOND) % NANOS_PER_SECOND;
	const wholeMs = Number((ns - fraction) / 1_000_000n);
	const fractionText = fraction.toString().padStart(9, '0');
	const tz = sanitizeTimeZone(timeZone);
	if (isUtcTimeZone(tz)) {
		const iso = new Date(wholeMs).toISOString();
		return iso.replace(/\.000Z$/, `.${fractionText}Z`);
	}
	const parts = civilPartsAt(wholeMs, tz);
	const offsetColon = formatOffsetColon(timeZoneOffsetMs(wholeMs, tz));
	const badge = formatTimeZoneBadge(wholeMs, tz);
	const dateText = formatYmd(parts.year, parts.month, parts.day);
	const timeText = `${String(parts.hour).padStart(2, '0')}:${String(parts.minute).padStart(2, '0')}:${String(parts.second).padStart(2, '0')}`;
	return `${dateText}T${timeText}.${fractionText}${offsetColon} (${badge})`;
}

export function formatDateTimeInputValue(
	utcMs: number,
	timeZone: string,
	includeMs = true
): string {
	const tz = sanitizeTimeZone(timeZone);
	const parts = civilPartsAt(utcMs, tz);
	const dateText = formatYmd(parts.year, parts.month, parts.day);
	const hh = String(parts.hour).padStart(2, '0');
	const mm = String(parts.minute).padStart(2, '0');
	const ss = String(parts.second).padStart(2, '0');
	if (!includeMs) return `${dateText}T${hh}:${mm}`;
	const ms = Math.floor(((utcMs % 1_000) + 1_000) % 1_000);
	return `${dateText}T${hh}:${mm}:${ss}.${String(ms).padStart(3, '0')}`;
}

export function parseDateTimeInputInTimeZone(
	value: string,
	timeZone: string,
	foldPreference: 'earlier' | 'later' = 'earlier'
): CivilTimeResolution {
	const trimmed = value.trim();
	const separator = trimmed.indexOf('T');
	if (separator <= 0) return { ok: false, reason: 'invalid_format' };
	const dateYmd = trimmed.slice(0, separator);
	const timePart = trimmed.slice(separator + 1);
	return civilTimeToUtcMs(dateYmd, timePart, timeZone, foldPreference);
}

export type TimelineAxisTick = {
	timestampMs: number;
	major: boolean;
};

export function generateTimelineTicks(
	renderStartMs: number,
	renderEndMs: number,
	tickMs: number,
	majorEvery: number,
	timeZone: string,
	isFoldDay = false
): TimelineAxisTick[] {
	const tz = sanitizeTimeZone(timeZone);
	if (
		!Number.isFinite(renderStartMs) ||
		!Number.isFinite(renderEndMs) ||
		renderEndMs < renderStartMs ||
		tickMs <= 0
	) {
		return [];
	}
	if (isUtcTimeZone(tz)) {
		const values: TimelineAxisTick[] = [];
		const first = Math.ceil(renderStartMs / tickMs) * tickMs;
		for (
			let timestampMs = first;
			timestampMs <= renderEndMs && values.length < MAX_TIMELINE_TICKS;
			timestampMs += tickMs
		) {
			values.push({
				timestampMs,
				major: Math.floor(timestampMs / tickMs) % majorEvery === 0
			});
		}
		return values;
	}

	const values: TimelineAxisTick[] = [];
	if (tickMs >= HOUR_MS) {
		// Align hourly ticks to local top-of-hour even in :30/:45 offset zones and 30m DST zones.
		const quarterMs = 15 * MINUTE_MS;
		let cursorMs = Math.ceil(renderStartMs / quarterMs) * quarterMs;
		let guard = 0;
		while (cursorMs <= renderEndMs && guard < 128) {
			guard += 1;
			const parts = civilPartsAt(cursorMs, tz);
			if (parts.minute === 0 && parts.second === 0) {
				const major = parts.hour % majorEvery === 0 || (isFoldDay && isFoldInstant(cursorMs, tz));
				values.push({ timestampMs: cursorMs, major });
				cursorMs += HOUR_MS;
				const nextParts = civilPartsAt(cursorMs, tz);
				if (nextParts.minute !== 0) {
					cursorMs = Math.floor((cursorMs - 45 * MINUTE_MS) / quarterMs) * quarterMs;
				}
			} else {
				cursorMs += quarterMs;
			}
		}
		return values;
	}

	// Sub-hour tickMs (15s, 1m, 5m, 15m) all divide 15 minutes, so epoch grid aligns with every IANA offset.
	const first = Math.ceil(renderStartMs / tickMs) * tickMs;
	const majorSpanSeconds = Math.round((tickMs * majorEvery) / 1_000);
	for (
		let timestampMs = first;
		timestampMs <= renderEndMs && values.length < MAX_TIMELINE_TICKS;
		timestampMs += tickMs
	) {
		const parts = civilPartsAt(timestampMs, tz);
		const localSeconds = parts.hour * 3_600 + parts.minute * 60 + parts.second;
		const major =
			majorSpanSeconds > 0
				? localSeconds % majorSpanSeconds === 0
				: parts.minute === 0 && parts.second === 0;
		values.push({ timestampMs, major });
	}
	return values;
}
