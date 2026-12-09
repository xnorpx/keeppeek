import type { CameraListItem, DetectionControl, MotionDetection } from './types';

export const CANONICAL_DETECTION_TYPES = [
	'motion',
	'person',
	'vehicle',
	'animal',
	'package',
	'line_crossing',
	'intrusion',
	'tamper'
] as const;

export type CanonicalDetectionType = (typeof CANONICAL_DETECTION_TYPES)[number];

const LABELS: Readonly<Record<string, string>> = {
	all: 'All types',
	motion: 'Motion',
	person: 'Person',
	vehicle: 'Vehicle',
	animal: 'Animal',
	package: 'Package',
	line_crossing: 'Line crossing',
	intrusion: 'Intrusion',
	tamper: 'Tamper',
	story: 'Story'
};

export function normalizeDetectionType(raw: string): CanonicalDetectionType | null {
	const normalized = raw.trim().toLocaleLowerCase('en-US');
	switch (normalized) {
		case 'motion':
			return 'motion';
		case 'person':
		case 'people':
		case 'human':
			return 'person';
		case 'vehicle':
		case 'car':
			return 'vehicle';
		case 'animal':
		case 'pet':
		case 'dog_cat':
			return 'animal';
		case 'package':
			return 'package';
		case 'line_crossing':
		case 'linecrossing':
		case 'line':
			return 'line_crossing';
		case 'intrusion':
		case 'field':
		case 'field_detection':
			return 'intrusion';
		case 'tamper':
			return 'tamper';
		default:
			return null;
	}
}

export function detectionLabel(kind: string): string {
	const normalized = kind.trim().toLocaleLowerCase('en-US');
	const known = LABELS[normalized];
	if (known) return known;
	return normalized
		.split(/[_-]+/)
		.filter(Boolean)
		.map((word) => word.charAt(0).toLocaleUpperCase('en-US') + word.slice(1))
		.join(' ');
}

export function alignCameraDetections(
	motion: MotionDetection | null | undefined,
	cameraEventTypes?: readonly string[]
): DetectionControl[] {
	const byType = new Map<CanonicalDetectionType, DetectionControl>();
	for (const item of motion?.detections ?? []) {
		const canonical = normalizeDetectionType(item.detection_type);
		if (canonical && !byType.has(canonical)) {
			byType.set(canonical, { ...item, detection_type: canonical });
		}
	}
	const discovered = new Set<CanonicalDetectionType>();
	for (const raw of cameraEventTypes ?? []) {
		const canonical = normalizeDetectionType(raw);
		if (canonical) discovered.add(canonical);
	}
	return CANONICAL_DETECTION_TYPES.map((kind) => {
		const reported = byType.get(kind);
		if (reported) {
			return {
				...reported,
				supported: reported.supported || discovered.has(kind)
			};
		}
		if (kind === 'motion') {
			return {
				detection_type: 'motion',
				supported: Boolean(motion?.supported) || discovered.has('motion'),
				controllable: Boolean(motion?.controllable),
				enabled: motion?.enabled ?? null,
				error: motion?.error ?? null
			};
		}
		return {
			detection_type: kind,
			supported: discovered.has(kind),
			controllable: false,
			enabled: null,
			error: null
		};
	});
}

export function supportedDetectionSet(
	cameras: readonly CameraListItem[],
	selectedCameraId: string | null
): ReadonlySet<CanonicalDetectionType> | null {
	const pool = selectedCameraId
		? cameras.filter((camera) => camera.id === selectedCameraId)
		: cameras;
	const withCapabilities = pool.filter((camera) => Array.isArray(camera.event_types));
	if (withCapabilities.length === 0) return null;
	const supported = new Set<CanonicalDetectionType>();
	for (const camera of withCapabilities) {
		for (const raw of camera.event_types ?? []) {
			const canonical = normalizeDetectionType(raw);
			if (canonical) supported.add(canonical);
		}
	}
	return supported;
}
