import { describe, expect, it, vi } from 'vitest';
import { SharedProfileWatch, type ProfileSubscription } from './runtime-profile-shared-watch';

describe('SharedProfileWatch', () => {
	it('shares one open watch across subscribers and delivers the cached snapshot immediately', async () => {
		const watch = new SharedProfileWatch<string>();
		let emit: ((value: string) => void) | undefined;
		const closeUnderlying = vi.fn(async () => undefined);
		const open = vi.fn(async (listener: (value: string) => void): Promise<ProfileSubscription> => {
			emit = listener;
			return { close: closeUnderlying };
		});

		const firstValues: string[] = [];
		const secondValues: string[] = [];
		const subA = await watch.subscribe((value) => firstValues.push(value), open);
		emit?.('rev-1');

		const subB = await watch.subscribe((value) => secondValues.push(value), open);
		emit?.('rev-2');

		expect(open).toHaveBeenCalledTimes(1);
		expect(firstValues).toEqual(['rev-1', 'rev-2']);
		expect(secondValues).toEqual(['rev-1', 'rev-2']);

		await subA.close();
		expect(closeUnderlying).not.toHaveBeenCalled();

		await subB.close();
		expect(closeUnderlying).toHaveBeenCalledTimes(1);

		await subB.close();
		expect(closeUnderlying).toHaveBeenCalledTimes(1);
	});

	it('clears or publishes snapshots via invalidateSnapshot without duplicate pending emissions', async () => {
		const watch = new SharedProfileWatch<string>();
		watch.invalidateSnapshot('ignored-without-group');

		let emit: ((value: string) => void) | undefined;
		const open = vi.fn(async (listener: (value: string) => void): Promise<ProfileSubscription> => {
			emit = listener;
			return { close: async () => undefined };
		});

		const firstValues: string[] = [];
		const subA = await watch.subscribe((value) => firstValues.push(value), open);
		emit?.('snapshot-1');

		watch.invalidateSnapshot('pending');
		watch.invalidateSnapshot('pending');
		expect(firstValues).toEqual(['snapshot-1', 'pending']);

		watch.invalidateSnapshot();
		const lateValues: string[] = [];
		const subB = await watch.subscribe((value) => lateValues.push(value), open);
		expect(lateValues).toEqual([]);

		emit?.('snapshot-2');
		expect(lateValues).toEqual(['snapshot-2']);

		await subA.close();
		await subB.close();
	});

	it('pauses by retiring the active watch, ignores retired emissions, and resumes cleanly', async () => {
		const watch = new SharedProfileWatch<string>();
		const emitters: Array<(value: string) => void> = [];
		const closes = [vi.fn(async () => undefined), vi.fn(async () => undefined)];
		let openCalls = 0;

		const open = vi.fn(async (listener: (value: string) => void): Promise<ProfileSubscription> => {
			const idx = openCalls++;
			emitters.push(listener);
			return { close: closes[idx]! };
		});

		const received: string[] = [];
		const sub = await watch.subscribe((value) => received.push(value), open);
		emitters[0]?.('live-1');

		watch.pause('paused-placeholder');
		watch.pause('paused-placeholder');
		emitters[0]?.('stale-after-pause');

		await watch.resume();
		await watch.resume();
		emitters[1]?.('live-2');

		expect(open).toHaveBeenCalledTimes(2);
		expect(closes[0]).toHaveBeenCalledTimes(1);
		expect(received).toEqual(['live-1', 'paused-placeholder', 'live-2']);

		await sub.close();
		expect(closes[1]).toHaveBeenCalledTimes(1);
	});

	it('closes a stale-epoch subscription when pause or unsubscribe happens mid-open', async () => {
		const watch = new SharedProfileWatch<string>();
		const openStarted = Promise.withResolvers<void>();
		const deferredOpen = Promise.withResolvers<ProfileSubscription>();
		const staleClose = vi.fn(async () => undefined);
		let staleEmit: ((value: string) => void) | undefined;

		const received: string[] = [];
		const subscribePromise = watch.subscribe(
			(value) => received.push(value),
			async (emit) => {
				staleEmit = emit;
				openStarted.resolve();
				return deferredOpen.promise;
			}
		);

		await openStarted.promise;
		watch.pause();
		deferredOpen.resolve({ close: staleClose });
		const sub = await subscribePromise;
		staleEmit?.('should-be-dropped');

		expect(staleClose).toHaveBeenCalledTimes(1);
		expect(received).toEqual([]);

		await sub.close();
	});

	it('propagates initial open errors, cleans up failed subscribers, and retries on next subscribe', async () => {
		const watch = new SharedProfileWatch<string>();
		const firstFailure = new Error('initial open failed');
		let attempt = 0;
		const closeGood = vi.fn(async () => undefined);

		const open = vi.fn(async (emit: (value: string) => void): Promise<ProfileSubscription> => {
			attempt += 1;
			if (attempt === 1) throw firstFailure;
			emit('recovered');
			return { close: closeGood };
		});

		const failedValues: string[] = [];
		await expect(watch.subscribe((value) => failedValues.push(value), open)).rejects.toThrow(
			firstFailure
		);
		expect(failedValues).toEqual([]);

		const recoveredValues: string[] = [];
		const sub = await watch.subscribe((value) => recoveredValues.push(value), open);
		expect(recoveredValues).toEqual(['recovered']);
		expect(open).toHaveBeenCalledTimes(2);

		await sub.close();
		expect(closeGood).toHaveBeenCalledTimes(1);
	});

	it('reports resume errors to active listeners and retries when a new subscriber joins', async () => {
		const watch = new SharedProfileWatch<string>();
		const resumeFailure = new Error('resume unavailable');
		let attempt = 0;

		const open = vi.fn(async (emit: (value: string) => void): Promise<ProfileSubscription> => {
			attempt += 1;
			if (attempt === 2) throw resumeFailure;
			emit(`attempt-${attempt}`);
			return { close: async () => undefined };
		});

		const errors: unknown[] = [];
		const valuesA: string[] = [];
		const subA = await watch.subscribe(
			(value) => valuesA.push(value),
			open,
			(error) => errors.push(error)
		);

		watch.pause();
		await watch.resume();
		expect(errors).toEqual([resumeFailure]);

		const valuesB: string[] = [];
		const subB = await watch.subscribe((value) => valuesB.push(value), open);
		expect(attempt).toBe(3);
		expect(valuesB).toContain('attempt-3');
		expect(valuesA).toEqual(['attempt-1', 'attempt-3']);

		await subA.close();
		await subB.close();
	});

	it('handles pause and resume safely when no group is active', async () => {
		const watch = new SharedProfileWatch<number>();
		watch.pause(0);
		await expect(watch.resume()).resolves.toBeUndefined();
	});
});
