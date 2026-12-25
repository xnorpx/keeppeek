import { create } from '@bufbuild/protobuf';
import { describe, expect, it } from 'vitest';
import { EventSchema } from '../proto/webrtc_pb';
import { DirectEventBuffer, maxLiveEvents } from './direct-events';

function makeEvent(
	id: string,
	sourceId: string,
	eventType: string,
	startSec: number,
	revision = 1n
) {
	return create(EventSchema, {
		eventId: id,
		sourceId,
		eventType,
		revision,
		startTime: { seconds: BigInt(startSec), nanos: 0 },
		confidence: 0.92
	});
}

describe('DirectEventBuffer', () => {
	it('deduplicates revisions, keeps newest first, and caps at maxLiveEvents', () => {
		const buffer = new DirectEventBuffer();
		for (let i = 0; i < maxLiveEvents + 10; i += 1) {
			buffer.push(makeEvent(`ev-${i}`, 'cam-1', 'motion', 1000 + i));
		}
		const all = buffer.list();
		expect(all).toHaveLength(maxLiveEvents);
		expect(all[0]!.eventId).toBe(`ev-${maxLiveEvents + 9}`);

		buffer.push(makeEvent(`ev-${maxLiveEvents + 9}`, 'cam-1', 'person', 2000, 2n));
		expect(buffer.list()[0]!.eventType).toBe('person');
		expect(buffer.list('person')).toHaveLength(1);
		expect(buffer.latestForSource('cam-1', 2_010_000)?.eventType).toBe('person');
		expect(buffer.latestForSource('cam-1', 2_040_000)).toBeNull();
	});

	it('ignores older revisions for an already stored event', () => {
		const buffer = new DirectEventBuffer();
		buffer.push(makeEvent('ev-1', 'cam-1', 'person', 100, 3n));
		expect(buffer.push(makeEvent('ev-1', 'cam-1', 'motion', 100, 2n))).toBe(false);
		expect(buffer.list()[0]!.eventType).toBe('person');
	});
});
