import { describe, expect, it } from 'vitest';
import {
	availableCivilDatesFromRanges,
	civilDateForTimestamp,
	civilDayBounds,
	civilTimeToUtcMs,
	DISPLAY_TIMEZONE_STORAGE_KEY,
	formatAxisTick,
	formatDateTimeInputValue,
	formatFullTimestamp,
	formatPreciseFrameTimeNs,
	formatTimeOfDay,
	formatTimeZoneBadge,
	generateTimelineTicks,
	isFoldInstant,
	isValidIanaTimeZone,
	normalizeDisplayTimeZonePreference,
	parseDateTimeInputInTimeZone,
	resolveDisplayTimeZone,
	shiftCivilDate
} from './display-timezone';
import { keepMomentSearchParams, parseKeepRoute } from './keep-link';

describe('display-timezone', () => {
	it('defaults storage key and preference safely to UTC', () => {
		expect(DISPLAY_TIMEZONE_STORAGE_KEY).toBe('keeppeek-display-timezone');
		expect(normalizeDisplayTimeZonePreference(null)).toBe('utc');
		expect(normalizeDisplayTimeZonePreference('unexpected')).toBe('utc');
		expect(normalizeDisplayTimeZonePreference('site')).toBe('site');
		expect(normalizeDisplayTimeZonePreference('browser')).toBe('browser');
	});

	it('validates IANA timezones and fails safe to UTC when site/browser timezone is unavailable or invalid', () => {
		expect(isValidIanaTimeZone('UTC')).toBe(true);
		expect(isValidIanaTimeZone('America/Los_Angeles')).toBe(true);
		expect(isValidIanaTimeZone('Asia/Kolkata')).toBe(true);
		expect(isValidIanaTimeZone('Asia/Kathmandu')).toBe(true);
		expect(isValidIanaTimeZone('Australia/Sydney')).toBe(true);
		expect(isValidIanaTimeZone('')).toBe(false);
		expect(isValidIanaTimeZone(' America/Los_Angeles ')).toBe(false);
		expect(isValidIanaTimeZone('Mars/Olympus_Mons')).toBe(false);
		expect(isValidIanaTimeZone('UTC\n')).toBe(false);
		expect(isValidIanaTimeZone('A'.repeat(129))).toBe(false);

		const refMs = Date.parse('2026-08-18T12:00:00Z');
		expect(resolveDisplayTimeZone('utc', 'America/Los_Angeles', 'Asia/Tokyo', refMs)).toEqual({
			mode: 'utc',
			timeZone: 'UTC',
			label: 'UTC',
			shortLabel: 'UTC',
			fallbackReason: null
		});

		const siteResolved = resolveDisplayTimeZone('site', 'America/Los_Angeles', 'Asia/Tokyo', refMs);
		expect(siteResolved.mode).toBe('site');
		expect(siteResolved.timeZone).toBe('America/Los_Angeles');
		expect(siteResolved.shortLabel).toContain('UTC-7');
		expect(siteResolved.fallbackReason).toBeNull();

		const missingSite = resolveDisplayTimeZone('site', null, 'Asia/Tokyo', refMs);
		expect(missingSite.timeZone).toBe('UTC');
		expect(missingSite.shortLabel).toBe('UTC');
		expect(missingSite.fallbackReason).toContain('unavailable');

		const invalidSite = resolveDisplayTimeZone('site', 'Not/A_Zone', 'Asia/Tokyo', refMs);
		expect(invalidSite.timeZone).toBe('UTC');
		expect(invalidSite.fallbackReason).toContain('unrecognized');

		const browserResolved = resolveDisplayTimeZone(
			'browser',
			'America/Los_Angeles',
			'Asia/Tokyo',
			refMs
		);
		expect(browserResolved.timeZone).toBe('Asia/Tokyo');
		expect(browserResolved.shortLabel).toContain('UTC+9');
	});

	it('computes exact civil day bounds across negative, positive, :30, :45, and southern hemisphere zones', () => {
		const laSummer = civilDayBounds('2026-08-18', 'America/Los_Angeles');
		expect(laSummer.startMs).toBe(Date.parse('2026-08-18T07:00:00Z'));
		expect(laSummer.endMs).toBe(Date.parse('2026-08-19T07:00:00Z'));
		expect(laSummer.durationMs).toBe(86_400_000);
		expect(laSummer.hasSpringGap).toBe(false);
		expect(laSummer.hasFallFold).toBe(false);

		const tokyo = civilDayBounds('2026-08-18', 'Asia/Tokyo');
		expect(tokyo.startMs).toBe(Date.parse('2026-08-17T15:00:00Z'));
		expect(tokyo.endMs).toBe(Date.parse('2026-08-18T15:00:00Z'));
		expect(tokyo.durationMs).toBe(86_400_000);

		const kolkata = civilDayBounds('2026-08-18', 'Asia/Kolkata');
		expect(kolkata.startMs).toBe(Date.parse('2026-08-17T18:30:00Z'));
		expect(kolkata.endMs).toBe(Date.parse('2026-08-18T18:30:00Z'));
		expect(kolkata.durationMs).toBe(86_400_000);

		const kathmandu = civilDayBounds('2026-08-18', 'Asia/Kathmandu');
		expect(kathmandu.startMs).toBe(Date.parse('2026-08-17T18:15:00Z'));
		expect(kathmandu.endMs).toBe(Date.parse('2026-08-18T18:15:00Z'));
		expect(kathmandu.durationMs).toBe(86_400_000);

		const sydneyFall = civilDayBounds('2026-04-05', 'Australia/Sydney');
		expect(sydneyFall.startMs).toBe(Date.parse('2026-04-04T13:00:00Z'));
		expect(sydneyFall.endMs).toBe(Date.parse('2026-04-05T14:00:00Z'));
		expect(sydneyFall.durationMs).toBe(90_000_000);
		expect(sydneyFall.hasFallFold).toBe(true);

		const sydneySpring = civilDayBounds('2026-10-04', 'Australia/Sydney');
		expect(sydneySpring.startMs).toBe(Date.parse('2026-10-03T14:00:00Z'));
		expect(sydneySpring.endMs).toBe(Date.parse('2026-10-04T13:00:00Z'));
		expect(sydneySpring.durationMs).toBe(82_800_000);
		expect(sydneySpring.hasSpringGap).toBe(true);
	});

	it('handles 23-hour spring-forward DST days and rejects nonexistent local times', () => {
		const spring = civilDayBounds('2026-03-08', 'America/Los_Angeles');
		expect(spring.startMs).toBe(Date.parse('2026-03-08T08:00:00Z'));
		expect(spring.endMs).toBe(Date.parse('2026-03-09T07:00:00Z'));
		expect(spring.durationMs).toBe(82_800_000);
		expect(spring.hasSpringGap).toBe(true);
		expect(spring.hasFallFold).toBe(false);

		expect(civilTimeToUtcMs('2026-03-08', '02:30', 'America/Los_Angeles')).toEqual({
			ok: false,
			reason: 'nonexistent_dst_gap'
		});
		expect(civilTimeToUtcMs('2026-03-08', '02:00:00', 'America/Los_Angeles')).toEqual({
			ok: false,
			reason: 'nonexistent_dst_gap'
		});
		expect(civilTimeToUtcMs('2026-03-08', '01:59:59', 'America/Los_Angeles')).toMatchObject({
			ok: true,
			utcMs: Date.parse('2026-03-08T09:59:59Z'),
			ambiguous: false
		});
		expect(civilTimeToUtcMs('2026-03-08', '03:00:00', 'America/Los_Angeles')).toMatchObject({
			ok: true,
			utcMs: Date.parse('2026-03-08T10:00:00Z'),
			ambiguous: false
		});

		const hourlyTicks = generateTimelineTicks(
			spring.startMs,
			spring.endMs,
			60 * 60_000,
			6,
			'America/Los_Angeles',
			false
		);
		const labels = hourlyTicks.map((tick) =>
			formatAxisTick(tick.timestampMs, spring.endMs, 'America/Los_Angeles', false)
		);
		expect(labels).toContain('01:00');
		expect(labels).not.toContain('02:00');
		expect(labels).toContain('03:00');
		expect(labels.at(-1)).toBe('24:00');
		expect(hourlyTicks).toHaveLength(24);
	});

	it('handles 25-hour fall-back DST days with explicit fold candidates and axis offset markers', () => {
		const fall = civilDayBounds('2026-11-01', 'America/Los_Angeles');
		expect(fall.startMs).toBe(Date.parse('2026-11-01T07:00:00Z'));
		expect(fall.endMs).toBe(Date.parse('2026-11-02T08:00:00Z'));
		expect(fall.durationMs).toBe(90_000_000);
		expect(fall.hasSpringGap).toBe(false);
		expect(fall.hasFallFold).toBe(true);

		const earlier = civilTimeToUtcMs('2026-11-01', '01:30:00', 'America/Los_Angeles', 'earlier');
		expect(earlier).toEqual({
			ok: true,
			utcMs: Date.parse('2026-11-01T08:30:00Z'),
			ambiguous: true,
			candidates: [
				{ utcMs: Date.parse('2026-11-01T08:30:00Z'), offsetMs: -25_200_000, offsetLabel: '-07:00' },
				{ utcMs: Date.parse('2026-11-01T09:30:00Z'), offsetMs: -28_800_000, offsetLabel: '-08:00' }
			]
		});

		const later = civilTimeToUtcMs('2026-11-01', '01:30:00', 'America/Los_Angeles', 'later');
		expect(later).toMatchObject({
			ok: true,
			utcMs: Date.parse('2026-11-01T09:30:00Z'),
			ambiguous: true
		});

		const explicitSecond = civilTimeToUtcMs('2026-11-01', '01:30:00 -08:00', 'America/Los_Angeles');
		expect(explicitSecond).toMatchObject({
			ok: true,
			utcMs: Date.parse('2026-11-01T09:30:00Z'),
			ambiguous: false
		});

		expect(isFoldInstant(Date.parse('2026-11-01T08:00:00Z'), 'America/Los_Angeles')).toBe(true);
		expect(isFoldInstant(Date.parse('2026-11-01T09:00:00Z'), 'America/Los_Angeles')).toBe(true);
		expect(isFoldInstant(Date.parse('2026-11-01T10:00:00Z'), 'America/Los_Angeles')).toBe(false);

		expect(
			formatAxisTick(Date.parse('2026-11-01T08:00:00Z'), fall.endMs, 'America/Los_Angeles', true)
		).toBe('01:00 (-07)');
		expect(
			formatAxisTick(Date.parse('2026-11-01T09:00:00Z'), fall.endMs, 'America/Los_Angeles', true)
		).toBe('01:00 (-08)');
		expect(
			formatAxisTick(Date.parse('2026-11-01T10:00:00Z'), fall.endMs, 'America/Los_Angeles', true)
		).toBe('02:00');

		const hourlyTicks = generateTimelineTicks(
			fall.startMs,
			fall.endMs,
			60 * 60_000,
			6,
			'America/Los_Angeles',
			true
		);
		expect(hourlyTicks).toHaveLength(26);
		const labels = hourlyTicks.map((tick) =>
			formatAxisTick(tick.timestampMs, fall.endMs, 'America/Los_Angeles', true)
		);
		expect(labels).toContain('01:00 (-07)');
		expect(labels).toContain('01:00 (-08)');
	});

	it('aligns local top-of-hour ticks for half-hour and 45-minute offset zones', () => {
		const kolkata = civilDayBounds('2026-08-18', 'Asia/Kolkata');
		const ticks = generateTimelineTicks(
			kolkata.startMs,
			kolkata.endMs,
			60 * 60_000,
			6,
			'Asia/Kolkata',
			false
		);
		expect(ticks).toHaveLength(25);
		expect(
			ticks
				.filter((tick) => tick.major)
				.map((tick) => formatAxisTick(tick.timestampMs, kolkata.endMs, 'Asia/Kolkata', false))
		).toEqual(['00:00', '06:00', '12:00', '18:00', '24:00']);

		const kathmandu = civilDayBounds('2026-08-18', 'Asia/Kathmandu');
		const kathmanduTicks = generateTimelineTicks(
			kathmandu.startMs,
			kathmandu.endMs,
			60 * 60_000,
			6,
			'Asia/Kathmandu',
			false
		);
		expect(kathmanduTicks).toHaveLength(25);
		expect(
			kathmanduTicks
				.filter((tick) => tick.major)
				.map((tick) => formatAxisTick(tick.timestampMs, kathmandu.endMs, 'Asia/Kathmandu', false))
		).toEqual(['00:00', '06:00', '12:00', '18:00', '24:00']);
	});

	it('derives civil calendar dots accurately from half-open UTC ranges near midnight', () => {
		// 2026-08-19T01:00Z..02:00Z is 18:00..19:00 PDT on 2026-08-18 in Los Angeles,
		// and 10:00..11:00 JST on 2026-08-19 in Tokyo.
		const eveningUtc = [
			{
				startMs: Date.parse('2026-08-19T01:00:00Z'),
				endMs: Date.parse('2026-08-19T02:00:00Z')
			}
		];
		expect(availableCivilDatesFromRanges(eveningUtc, 'UTC')).toEqual(['2026-08-19']);
		expect(availableCivilDatesFromRanges(eveningUtc, 'America/Los_Angeles')).toEqual([
			'2026-08-18'
		]);
		expect(availableCivilDatesFromRanges(eveningUtc, 'Asia/Tokyo')).toEqual(['2026-08-19']);

		// Half-open range ending at exact local midnight must not create a false-positive dot on the next day.
		const exactMidnightEnd = [
			{
				startMs: Date.parse('2026-08-19T06:00:00Z'),
				endMs: Date.parse('2026-08-19T07:00:00Z')
			}
		];
		expect(availableCivilDatesFromRanges(exactMidnightEnd, 'America/Los_Angeles')).toEqual([
			'2026-08-18'
		]);

		// Crossing local midnight lights up both days newest-first; empty/negative ranges are ignored.
		const crossingLocalMidnight = [
			{
				startMs: Date.parse('2026-08-19T06:30:00Z'),
				endMs: Date.parse('2026-08-19T07:30:00Z')
			},
			{ startMs: 1_000, endMs: 1_000 },
			{ startMs: 2_000, endMs: 1_000 }
		];
		expect(availableCivilDatesFromRanges(crossingLocalMidnight, 'America/Los_Angeles')).toEqual([
			'2026-08-19',
			'2026-08-18'
		]);
	});

	it('preserves nanosecond precision and explicit timezone/offset badges across modes', () => {
		const utcNs = BigInt(Date.parse('2026-11-01T08:30:00Z')) * 1_000_000n + 123_456_789n;
		expect(formatPreciseFrameTimeNs(utcNs, 'UTC')).toBe('2026-11-01T08:30:00.123456789Z');
		const pdtText = formatPreciseFrameTimeNs(utcNs, 'America/Los_Angeles');
		expect(pdtText).toContain('2026-11-01T01:30:00.123456789-07:00');
		expect(pdtText).toContain('UTC-7');

		const secondOccurrenceNs = utcNs + 3_600_000_000_000n;
		const pstText = formatPreciseFrameTimeNs(secondOccurrenceNs, 'America/Los_Angeles');
		expect(pstText).toContain('2026-11-01T01:30:00.123456789-08:00');
		expect(pstText).toContain('UTC-8');

		expect(formatTimeZoneBadge(Date.parse('2026-08-18T12:00:00Z'), 'UTC')).toBe('UTC');
		expect(formatTimeZoneBadge(Date.parse('2026-08-18T12:00:00Z'), 'Asia/Kolkata')).toContain(
			'UTC+5:30'
		);
		expect(formatTimeZoneBadge(Date.parse('2026-08-18T12:00:00Z'), 'Asia/Kathmandu')).toContain(
			'UTC+5:45'
		);
		const utcFull = formatFullTimestamp(Date.parse('2026-08-18T06:37:23Z'), 'UTC');
		expect(utcFull).toBe('18 Aug 2026, 06:37:23 UTC');
		expect(utcFull).not.toContain(' at ');
		expect(
			formatFullTimestamp(Date.parse('2026-09-05T06:37:23.042Z'), 'UTC', {
				includeYear: false,
				milliseconds: true
			})
		).toBe('5 Sep, 06:37:23.042 UTC');
		expect(formatFullTimestamp(Date.parse('2026-08-18T06:37:23Z'), 'UTC', { seconds: false })).toBe(
			'18 Aug 2026, 06:37 UTC'
		);
		expect(
			formatTimeOfDay(Date.parse('2026-08-19T01:15:30.250Z'), 'America/Los_Angeles', {
				seconds: true,
				milliseconds: true,
				includeZone: true
			})
		).toMatch(/^18:15:30\.250 .*UTC-7$/);
	});

	it('round-trips datetime-local inputs and canonical ?at=<ms> deep links across timezones', () => {
		const instantMs = Date.parse('2026-08-19T02:15:30.456Z');
		const inputVal = formatDateTimeInputValue(instantMs, 'America/Los_Angeles', true);
		expect(inputVal).toBe('2026-08-18T19:15:30.456');
		expect(parseDateTimeInputInTimeZone(inputVal, 'America/Los_Angeles')).toMatchObject({
			ok: true,
			utcMs: instantMs
		});

		const params = keepMomentSearchParams({
			cameraId: 'front-door',
			timestampMs: instantMs,
			streamPreference: 'main',
			mode: 'timeline'
		});
		const route = parseKeepRoute(`?${params}`);
		expect(route.timestampMs).toBe(instantMs);
		expect(civilDateForTimestamp(route.timestampMs!, 'UTC')).toBe('2026-08-19');
		expect(civilDateForTimestamp(route.timestampMs!, 'America/Los_Angeles')).toBe('2026-08-18');
		expect(civilDateForTimestamp(route.timestampMs!, 'Asia/Tokyo')).toBe('2026-08-19');
		expect(shiftCivilDate('2026-02-28', 1)).toBe('2026-03-01');
		expect(shiftCivilDate('2024-02-28', 1)).toBe('2024-02-29');
	});
});
