import { describe, expect, it, vi } from 'vitest';
import {
	ServerLogStream,
	type LogStreamEvent,
	type LogStreamState,
	type LogStreamSubscriber
} from './server-log-stream';

async function waitUntil(predicate: () => boolean, timeoutMs = 2_500): Promise<void> {
	const deadline = Date.now() + timeoutMs;
	while (!predicate()) {
		if (Date.now() >= deadline) {
			throw new Error('Timed out waiting for ServerLogStream condition');
		}
		await new Promise((resolve) => setTimeout(resolve, 10));
	}
}

describe('ServerLogStream', () => {
	it('delivers WebRTC log stream events and retains the reconnect sequence cursor', async () => {
		const states: LogStreamState[] = [];
		const entries: number[] = [];
		const gaps: number[] = [];
		let replayTruncated = 0;
		const requests: Array<{ afterSequence?: number; tail?: number }> = [];
		const unsubscribe = vi.fn(async () => undefined);
		let emitEvent: (event: LogStreamEvent) => void = () => {};
		let interrupt: () => void = () => {};

		const subscribe: LogStreamSubscriber = async (options, onEvent, onInterrupted) => {
			requests.push({
				afterSequence: options.afterSequence,
				tail: options.tail
			});
			emitEvent = onEvent;
			interrupt = onInterrupted;
			return { unsubscribe, replayTruncated: false };
		};

		const stream = new ServerLogStream(
			{
				onentry: (entry) => entries.push(entry.sequence),
				onstate: (state) => states.push(state),
				ongap: (dropped) => gaps.push(dropped),
				onreplaytruncated: () => (replayTruncated += 1)
			},
			subscribe
		);

		stream.start(undefined, 50);
		await waitUntil(() => states.at(-1) === 'connected');

		emitEvent({
			type: 'entry',
			entry: {
				sequence: 42,
				timestamp_ms: 1,
				level: 'info',
				target: 'keeppeek',
				message: 'ready',
				fields: {}
			}
		});
		emitEvent({ type: 'gap', dropped: 3 });
		emitEvent({ type: 'replay-truncated' });
		interrupt();

		await waitUntil(() => states.at(-1) === 'reconnecting');
		await waitUntil(() => requests.length === 2, 2_500);
		stream.close();

		expect(requests).toEqual([
			{ afterSequence: undefined, tail: 50 },
			{ afterSequence: 42, tail: 50 }
		]);
		expect(entries).toEqual([42]);
		expect(gaps).toEqual([3]);
		expect(replayTruncated).toBe(1);
		expect(unsubscribe).toHaveBeenCalled();
	});
});
