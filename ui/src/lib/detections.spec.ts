import { describe, expect, it } from 'vitest';
import {
	CANONICAL_DETECTION_TYPES,
	alignCameraDetections,
	detectionLabel,
	normalizeDetectionType,
	supportedDetectionSet
} from './detections';
import type { CameraListItem } from './types';

function makeCamera(id: string, eventTypes?: string[]): CameraListItem {
	return {
		id,
		ip: '192.0.2.10',
		name: id,
		manufacturer: null,
		model: null,
		firmware_version: null,
		is_reolink: false,
		...(eventTypes ? { event_types: eventTypes } : {}),
		profiles: []
	};
}

describe('detections alignment helpers', () => {
	it('normalizes aliases and formats canonical detection labels', () => {
		expect(normalizeDetectionType('Human')).toBe('person');
		expect(normalizeDetectionType('dog_cat')).toBe('animal');
		expect(normalizeDetectionType('linecrossing')).toBe('line_crossing');
		expect(normalizeDetectionType('field')).toBe('intrusion');
		expect(normalizeDetectionType('Tamper')).toBe('tamper');
		expect(normalizeDetectionType('unknown')).toBeNull();

		expect(detectionLabel('line_crossing')).toBe('Line crossing');
		expect(detectionLabel('all')).toBe('All types');
	});

	it('aligns all 8 canonical types in order and marks missing ones unsupported', () => {
		const rows = alignCameraDetections(
			{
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
			},
			['person', 'tamper']
		);

		expect(rows.map((row) => row.detection_type)).toEqual([...CANONICAL_DETECTION_TYPES]);
		expect(rows.find((row) => row.detection_type === 'motion')?.enabled).toBe(true);
		expect(rows.find((row) => row.detection_type === 'person')).toMatchObject({
			supported: true,
			controllable: false
		});
		expect(rows.find((row) => row.detection_type === 'line_crossing')).toMatchObject({
			supported: true,
			controllable: true,
			enabled: false
		});
		expect(rows.find((row) => row.detection_type === 'tamper')?.supported).toBe(true);
		expect(rows.find((row) => row.detection_type === 'intrusion')?.supported).toBe(false);
		expect(rows.find((row) => row.detection_type === 'package')?.supported).toBe(false);
	});

	it('computes supported detection set across selected or all cameras', () => {
		const cameras = [makeCamera('cam-1', ['motion', 'person']), makeCamera('cam-2', ['tamper'])];
		const all = supportedDetectionSet(cameras, null);
		expect(all?.has('motion')).toBe(true);
		expect(all?.has('person')).toBe(true);
		expect(all?.has('tamper')).toBe(true);
		expect(all?.has('intrusion')).toBe(false);

		const cam1 = supportedDetectionSet(cameras, 'cam-1');
		expect(cam1?.has('person')).toBe(true);
		expect(cam1?.has('tamper')).toBe(false);

		expect(supportedDetectionSet([makeCamera('no-caps')], null)).toBeNull();
	});
});
