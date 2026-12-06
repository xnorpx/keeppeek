import { afterEach, describe, expect, it } from 'vitest';
import {
	attachFocusModalityTracking,
	resetFocusModality,
	shouldRestoreWallFocus
} from './focus-modality';

function keyEvent(key: string): Event {
	const event = new Event('keydown');
	Object.defineProperty(event, 'key', { value: key });
	return event;
}

describe('focus modality tracking', () => {
	let cleanups: Array<() => void> = [];

	afterEach(() => {
		for (const cleanup of cleanups) cleanup();
		cleanups = [];
		resetFocusModality();
	});

	it('defaults to pointer modality until a non-modifier key is pressed', () => {
		const target = new EventTarget();
		cleanups.push(attachFocusModalityTracking(target));

		expect(shouldRestoreWallFocus()).toBe(false);

		for (const modifier of ['Shift', 'Control', 'Alt', 'Meta']) {
			target.dispatchEvent(keyEvent(modifier));
			expect(shouldRestoreWallFocus()).toBe(false);
		}

		target.dispatchEvent(keyEvent('ArrowUp'));
		expect(shouldRestoreWallFocus()).toBe(true);
	});

	it('clears keyboard modality on pointerdown', () => {
		const target = new EventTarget();
		cleanups.push(attachFocusModalityTracking(target));

		target.dispatchEvent(keyEvent('Escape'));
		expect(shouldRestoreWallFocus()).toBe(true);

		target.dispatchEvent(new Event('pointerdown'));
		expect(shouldRestoreWallFocus()).toBe(false);
	});

	it('preserves modality across overlapping subscriptions and detaches idempotently', () => {
		const target = new EventTarget();
		const stopFirst = attachFocusModalityTracking(target);
		const stopSecond = attachFocusModalityTracking(target);
		cleanups.push(stopFirst, stopSecond);

		target.dispatchEvent(keyEvent('Enter'));
		expect(shouldRestoreWallFocus()).toBe(true);

		stopFirst();
		stopFirst();
		target.dispatchEvent(new Event('pointerdown'));
		expect(shouldRestoreWallFocus()).toBe(false);

		target.dispatchEvent(keyEvent('ArrowDown'));
		expect(shouldRestoreWallFocus()).toBe(true);

		stopSecond();
		target.dispatchEvent(new Event('pointerdown'));
		expect(shouldRestoreWallFocus()).toBe(true);
	});
});
