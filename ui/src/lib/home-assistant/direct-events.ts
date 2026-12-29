import type { Event as ProtoEvent } from '../proto/webrtc_pb';

export const maxLiveEvents = 50;

export type CardLiveEvent = {
	eventId: string;
	revision: number;
	sourceId: string;
	eventType: string;
	startMs: number;
	endMs: number | null;
	confidence: number | null;
	zone: string | null;
};

export function protoTimestampMs(
	timestamp: { seconds: bigint; nanos: number } | undefined
): number | null {
	if (!timestamp) return null;
	return Number(timestamp.seconds) * 1000 + Math.floor(timestamp.nanos / 1_000_000);
}

export function mapProtoEvent(event: ProtoEvent): CardLiveEvent | null {
	const startMs = protoTimestampMs(event.startTime);
	if (!event.eventId || !event.sourceId || !event.eventType || startMs === null) return null;
	return {
		eventId: event.eventId,
		revision: Number(event.revision),
		sourceId: event.sourceId,
		eventType: event.eventType,
		startMs,
		endMs: protoTimestampMs(event.endTime),
		confidence: event.confidence ?? null,
		zone: event.zone ?? null
	};
}

// Bounded ring buffer deduplicated by eventId, keeping newest events first.
export class DirectEventBuffer {
	#events: CardLiveEvent[] = [];

	push(event: ProtoEvent): boolean {
		const mapped = mapProtoEvent(event);
		if (!mapped) return false;
		const existingIndex = this.#events.findIndex((item) => item.eventId === mapped.eventId);
		if (existingIndex !== -1) {
			if (mapped.revision < this.#events[existingIndex]!.revision) return false;
			this.#events.splice(existingIndex, 1);
		}
		this.#events.unshift(mapped);
		this.#events.sort((left, right) => right.startMs - left.startMs);
		if (this.#events.length > maxLiveEvents) this.#events.length = maxLiveEvents;
		return true;
	}

	latestForSource(sourceId: string, nowMs: number, maxAgeMs = 30_000): CardLiveEvent | null {
		for (const event of this.#events) {
			if (event.sourceId !== sourceId) continue;
			if (nowMs - event.startMs <= maxAgeMs) return event;
		}
		return null;
	}

	list(filterType?: string): readonly CardLiveEvent[] {
		if (!filterType || filterType === 'all') return [...this.#events];
		const target = filterType.toLowerCase();
		return this.#events.filter((item) => item.eventType.toLowerCase() === target);
	}

	clear(): void {
		this.#events = [];
	}
}
