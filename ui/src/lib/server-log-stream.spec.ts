import { describe, expect, it, vi } from 'vitest';
import {
	ServerLogStream,
	type LogStreamEvent,
	type LogStreamHandle,
	type LogStreamState,
	type LogStreamSubscriber
} from './server-log-stream';

function makeEntry(sequence: number) {
	return {
		sequence,
		timestamp_ms: sequence,
		level: 'info' as const,
		target: 'keeppeek',
		message: 'ready',
		fields: {}
	};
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
		const firstConnected = Promise.withResolvers<void>();
		const secondConnected = Promise.withResolvers<void>();
		let connectedCount = 0;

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
				onstate: (state) => {
					states.push(state);
					if (state === 'connected') {
						connectedCount += 1;
						if (connectedCount === 1) firstConnected.resolve();
						if (connectedCount === 2) secondConnected.resolve();
					}
				},
				ongap: (dropped) => gaps.push(dropped),
				onreplaytruncated: () => (replayTruncated += 1)
			},
			subscribe
		);

		vi.useFakeTimers();
		try {
			stream.start(undefined, 50);
			await firstConnected.promise;

			emitEvent({ type: 'entry', entry: makeEntry(42) });
			emitEvent({ type: 'gap', dropped: 3 });
			emitEvent({ type: 'replay-truncated' });
			interrupt();

			expect(states.at(-1)).toBe('reconnecting');
			expect(requests).toHaveLength(1);

			vi.advanceTimersByTime(1_000);
			await secondConnected.promise;
			stream.close();
		} finally {
			vi.useRealTimers();
		}

		expect(requests).toEqual([
			{ afterSequence: undefined, tail: 50 },
			{ afterSequence: 42, tail: 50 }
		]);
		expect(entries).toEqual([42]);
		expect(gaps).toEqual([3]);
		expect(replayTruncated).toBe(1);
		expect(unsubscribe).toHaveBeenCalled();
	});

	it('retries after a transient subscribe error and ignores stale handles after close', async () => {
		const states: LogStreamState[] = [];
		const entries: number[] = [];
		const staleUnsubscribe = vi.fn(async () => undefined);
		const staleDeferred = Promise.withResolvers<LogStreamHandle>();
		let emitStale: (event: LogStreamEvent) => void = () => {};
		let attempts = 0;
		const reconnecting = Promise.withResolvers<void>();
		const secondStarted = Promise.withResolvers<void>();

		const stream = new ServerLogStream(
			{
				onentry: (entry) => entries.push(entry.sequence),
				onstate: (state) => {
					states.push(state);
					if (state === 'reconnecting') reconnecting.resolve();
				},
				ongap: () => {},
				onreplaytruncated: () => {}
			},
			async (_options, onEvent) => {
				attempts += 1;
				if (attempts === 1) throw new Error('temporary disconnect');
				emitStale = onEvent;
				secondStarted.resolve();
				return staleDeferred.promise;
			}
		);

		vi.useFakeTimers();
		try {
			stream.start(10, 25);
			await reconnecting.promise;
			expect(attempts).toBe(1);

			vi.advanceTimersByTime(1_000);
			await secondStarted.promise;
			stream.close();
			staleDeferred.resolve({ unsubscribe: staleUnsubscribe, replayTruncated: false });
			await Promise.resolve();
			await Promise.resolve();
			emitStale({ type: 'entry', entry: makeEntry(99) });
		} finally {
			vi.useRealTimers();
		}

		expect(staleUnsubscribe).toHaveBeenCalledTimes(1);
		expect(entries).toEqual([]);
		expect(states).toEqual(['connecting', 'reconnecting', 'closed']);
	});

	it('does not reconnect when subscribe rejects with AbortError', async () => {
		const states: LogStreamState[] = [];
		const rejected = Promise.withResolvers<void>();
		const stream = new ServerLogStream(
			{
				onentry: () => {},
				onstate: (state) => states.push(state),
				ongap: () => {},
				onreplaytruncated: () => {}
			},
			async () => {
				rejected.resolve();
				throw new DOMException('aborted', 'AbortError');
			}
		);

		vi.useFakeTimers();
		try {
			stream.start();
			await rejected.promise;
			await Promise.resolve();
			vi.advanceTimersByTime(2_000);
			stream.close(false);
		} finally {
			vi.useRealTimers();
		}

		expect(states).toEqual(['connecting']);
	});
});
