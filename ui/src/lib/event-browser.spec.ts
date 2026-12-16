import { describe, expect, it } from 'vitest';
import type { CameraListItem, RecordingEvent } from './types';
import {
	EVENT_BROWSER_INITIAL_WINDOW_MS,
	activeEventBrowserPreset,
	eventBrowserDayBounds,
	eventBrowserPresetRange,
	eventBrowserQueryBounds,
	eventBrowserRecordKey,
	eventBrowserSearchParams,
	eventFilterSummary,
	eventKeepSearchParams,
	eventNoResultsSuggestion,
	filterEventBrowserRecords,
	parseEventBrowserFilters,
	previousEventBrowserWindow,
	shiftEventBrowserDate,
	type EventBrowserRecord
} from './event-browser';

const camera: CameraListItem = {
	id: 'front-door',
	ip: '192.0.2.1',
	name: 'Front Door',
	manufacturer: null,
	model: null,
	firmware_version: null,
	is_reolink: false,
	profiles: []
};

function record(
	id: string,
	kind: string,
	confidence: number | null,
	thumbnailUrl: string | null,
	startTimeMs: number
): EventBrowserRecord {
	const event: RecordingEvent = {
		id,
		source: 'camera',
		kind,
		start_time_ms: startTimeMs,
		end_time_ms: null,
		confidence,
		bbox: null,
		zone: 'porch',
		thumbnail_url: thumbnailUrl
	};
	return { camera, event };
}

describe('Events browser contract', () => {
	it('starts with a recent window and expands backward without crossing the day', () => {
		const { startMs, endMs } = eventBrowserDayBounds(
			'2026-08-18',
			Date.parse('2026-08-18T12:00:00Z')
		);
		const recent = previousEventBrowserWindow(startMs, endMs, EVENT_BROWSER_INITIAL_WINDOW_MS);
		expect(recent).toEqual({
			startMs: Date.parse('2026-08-18T11:55:00Z'),
			endMs,
			nextDurationMs: 10 * 60_000
		});
		expect(previousEventBrowserWindow(startMs, startMs + 1_000, 10 * 60_000)).toEqual({
			startMs,
			endMs: startMs + 1_000,
			nextDurationMs: 20 * 60_000
		});
		expect(previousEventBrowserWindow(startMs, startMs, 10 * 60_000)).toBeNull();
	});

	it('parses known structured filters and rejects invalid values', () => {
		const filters = parseEventBrowserFilters(
			new URLSearchParams(
				'date=2026-08-18&from=06%3A15&to=12%3A30&camera=front-door&type=person&source=camera&zone=porch&confidence=0.8&image=without&q=porch'
			),
			'2026-08-19'
		);

		expect(filters).toEqual({
			date: '2026-08-18',
			startTime: '06:15',
			endTime: '12:30',
			cameraId: 'front-door',
			type: 'person',
			source: 'camera',
			zone: 'porch',
			minimumConfidence: 0.8,
			image: 'without',
			query: 'porch'
		});
		expect(
			parseEventBrowserFilters(
				new URLSearchParams('date=nope&from=18%3A00&to=06%3A00&confidence=4'),
				'2026-08-19'
			)
		).toMatchObject({
			date: '2026-08-19',
			startTime: null,
			endTime: null,
			minimumConfidence: null
		});
	});

	it('builds a bounded UTC time range within the selected day', () => {
		expect(
			eventBrowserQueryBounds(
				{ date: '2026-08-18', startTime: '06:15', endTime: '12:30' },
				Date.parse('2026-08-19T00:00:00Z')
			)
		).toEqual({
			startMs: Date.parse('2026-08-18T06:15:00Z'),
			endMs: Date.parse('2026-08-18T12:30:00Z')
		});
	});

	it('serializes filters and selected evidence without defaults', () => {
		const selected = record('person/1', 'person', 0.9, '/thumb.jpg', 1);
		const params = eventBrowserSearchParams(
			{
				date: '2026-08-18',
				startTime: '06:15',
				endTime: '12:30',
				cameraId: null,
				type: 'person',
				source: null,
				zone: 'porch',
				minimumConfidence: null,
				image: 'all',
				query: ''
			},
			selected
		);

		expect(params.toString()).toBe(
			'date=2026-08-18&from=06%3A15&to=12%3A30&type=person&zone=porch&event=person%2F1&eventCamera=front-door'
		);
	});

	it('preserves event export identity and a local return route', () => {
		const selected = record(
			'person/1',
			'person',
			0.9,
			'/thumb.jpg',
			Date.parse('2026-08-18T06:37:23Z')
		);

		expect(
			eventKeepSearchParams(
				selected,
				'export',
				'/events?date=2026-08-18&event=person%2F1'
			).toString()
		).toBe(
			'camera=front-door&date=2026-08-18&at=1787035043000&event=person%2F1&stream=main&mode=export&returnTo=%2Fevents%3Fdate%3D2026-08-18%26event%3Dperson%252F1'
		);
	});

	it('uses the canonical moment route and drops private return query fields', () => {
		const selected = record('person/1', 'person', 0.9, null, Date.parse('2026-08-18T06:37:23Z'));
		const params = eventKeepSearchParams(
			selected,
			'timeline',
			'/events?event=person%2F1&token=private&session=temporary'
		);
		expect(params.get('at')).toBe(String(selected.event.start_time_ms));
		expect(params.get('returnTo')).toBe('/events?event=person%2F1');
		expect(params.toString()).not.toContain('private');
		expect(params.toString()).not.toContain('temporary');
	});

	it('filters all structured fields and orders newest first', () => {
		const records = [
			record('old', 'person', 0.7, null, 10),
			record('new', 'person', 0.9, '/thumb.jpg', 30),
			record('motion', 'motion', null, null, 20)
		];
		const filtered = filterEventBrowserRecords(records, {
			date: '2026-08-18',
			startTime: null,
			endTime: null,
			cameraId: 'front-door',
			type: 'person',
			source: 'camera',
			zone: 'porch',
			minimumConfidence: 0.8,
			image: 'with',
			query: 'porch'
		});

		expect(filtered.map((item) => item.event.id)).toEqual(['new']);
	});

	it('creates stable escaped keys and names active no-results clauses', () => {
		const item = record('person/1', 'person', 0.9, null, 1);

		expect(eventBrowserRecordKey(item)).toBe('front-door:person%2F1');
		expect(
			eventFilterSummary({
				date: '2026-08-18',
				startTime: null,
				endTime: null,
				cameraId: null,
				type: 'person',
				source: null,
				zone: null,
				minimumConfidence: 0.8,
				image: 'without',
				query: ''
			})
		).toBe('type person, confidence at least 0.8, without images on 2026-08-18');
	});

	it('suggests the smallest single-clause loosening with a computed result count', () => {
		const records = [
			record('person', 'person', 0.7, null, 10),
			record('motion', 'motion', null, null, 20)
		];
		expect(
			eventNoResultsSuggestion(records, {
				date: '2026-08-18',
				startTime: null,
				endTime: null,
				cameraId: null,
				type: 'person',
				source: null,
				zone: null,
				minimumConfidence: null,
				image: 'all',
				query: 'missing'
			})
		).toEqual({ label: 'Clear “missing” · 1 results', count: 1, update: { query: '' } });
	});

	it('computes rolling multi-day backwards presets and day steps cleanly', () => {
		const nowMs = Date.parse('2026-12-06T02:00:00Z');
		const range7d = eventBrowserPresetRange('7d', nowMs);
		expect(range7d).toEqual({
			rangeStartMs: nowMs - 7 * 86_400_000,
			rangeEndMs: nowMs
		});
		expect(activeEventBrowserPreset(range7d, nowMs)).toBe('7d');
		expect(activeEventBrowserPreset({ rangeStartMs: null, rangeEndMs: null }, nowMs)).toBe('day');
		const historical24h = {
			rangeStartMs: nowMs - 15 * 86_400_000,
			rangeEndMs: nowMs - 14 * 86_400_000
		};
		expect(activeEventBrowserPreset(historical24h, nowMs)).toBe('day');
		expect(shiftEventBrowserDate('2026-12-06', -1)).toBe('2026-12-05');
		expect(shiftEventBrowserDate('2026-12-05', 1)).toBe('2026-12-06');
		expect(
			eventFilterSummary(
				{
					date: '2026-12-06',
					startTime: null,
					endTime: null,
					...range7d,
					cameraId: null,
					type: null,
					source: null,
					zone: null,
					minimumConfidence: null,
					image: 'all',
					query: 'ftp'
				},
				nowMs
			)
		).toBe('in the last 7 days, matching “ftp”');
		expect(
			eventFilterSummary(
				{
					date: '2026-11-22',
					startTime: null,
					endTime: null,
					...historical24h,
					cameraId: null,
					type: null,
					source: null,
					zone: null,
					minimumConfidence: null,
					image: 'all',
					query: ''
				},
				nowMs
			)
		).toBe('2026-11-21T02:00:00.000Z to 2026-11-22T02:00:00.000Z');
	});

	it('computes DST-safe civil day and From/To query bounds in non-UTC time zones', () => {
		const pacific = 'America/Los_Angeles';
		expect(
			eventBrowserDayBounds('2026-08-18', Date.parse('2026-08-20T00:00:00Z'), pacific)
		).toEqual({
			startMs: Date.parse('2026-08-18T07:00:00Z'),
			endMs: Date.parse('2026-08-19T07:00:00Z')
		});

		const springDay = eventBrowserDayBounds(
			'2026-03-08',
			Date.parse('2026-03-10T00:00:00Z'),
			pacific
		);
		expect(springDay.endMs - springDay.startMs).toBe(23 * 3_600_000);

		const fallDay = eventBrowserDayBounds(
			'2026-11-01',
			Date.parse('2026-11-03T00:00:00Z'),
			pacific
		);
		expect(fallDay.endMs - fallDay.startMs).toBe(25 * 3_600_000);

		expect(
			eventBrowserQueryBounds(
				{ date: '2026-08-18', startTime: '17:30', endTime: '23:15' },
				Date.parse('2026-08-20T00:00:00Z'),
				pacific
			)
		).toEqual({
			startMs: Date.parse('2026-08-19T00:30:00Z'),
			endMs: Date.parse('2026-08-19T06:15:00Z')
		});

		// Fall-back fold: From uses earlier (-07:00), To uses later (-08:00) so the entire repeated hour is covered.
		expect(
			eventBrowserQueryBounds(
				{ date: '2026-11-01', startTime: '01:00', endTime: '01:59' },
				Date.parse('2026-11-03T00:00:00Z'),
				pacific
			)
		).toEqual({
			startMs: Date.parse('2026-11-01T08:00:00Z'),
			endMs: Date.parse('2026-11-01T09:59:00Z')
		});

		expect(() =>
			eventBrowserQueryBounds(
				{ date: '2026-03-08', startTime: '02:30', endTime: '04:00' },
				Date.parse('2026-03-10T00:00:00Z'),
				pacific
			)
		).toThrow(/daylight saving time/i);

		expect(
			shiftEventBrowserDate('not-a-date', -1, pacific, Date.parse('2026-08-19T01:00:00Z'))
		).toBe('2026-08-18');
		expect(
			eventFilterSummary(
				{
					date: '2026-08-18',
					startTime: '17:30',
					endTime: '23:15',
					cameraId: null,
					type: 'person',
					source: null,
					zone: null,
					minimumConfidence: null,
					image: 'all',
					query: ''
				},
				Date.parse('2026-08-20T00:00:00Z'),
				pacific
			)
		).toContain('from 17:30 PDT / UTC-7, until 23:15 PDT / UTC-7');
	});
});
