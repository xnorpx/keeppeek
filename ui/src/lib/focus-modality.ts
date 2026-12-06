type FocusEventSource = Pick<EventTarget, 'addEventListener' | 'removeEventListener'>;

const modifierKeys = new Set(['Shift', 'Control', 'Alt', 'Meta']);

let lastInteractionKeyboard = false;
let subscriberCount = 0;
let attachedTarget: FocusEventSource | null = null;

function handleKeydown(event: Event): void {
	const key = (event as Partial<KeyboardEvent>).key;
	if (typeof key !== 'string' || modifierKeys.has(key)) return;
	lastInteractionKeyboard = true;
}

function handlePointerdown(): void {
	lastInteractionKeyboard = false;
}

function detachListeners(): void {
	if (!attachedTarget) return;
	attachedTarget.removeEventListener('keydown', handleKeydown, true);
	attachedTarget.removeEventListener('pointerdown', handlePointerdown, true);
	attachedTarget = null;
}

export function attachFocusModalityTracking(target: FocusEventSource = document): () => void {
	if (subscriberCount === 0) {
		target.addEventListener('keydown', handleKeydown, { capture: true, passive: true });
		target.addEventListener('pointerdown', handlePointerdown, { capture: true, passive: true });
		attachedTarget = target;
	}
	subscriberCount += 1;
	let active = true;
	return () => {
		if (!active) return;
		active = false;
		subscriberCount = Math.max(0, subscriberCount - 1);
		if (subscriberCount === 0) detachListeners();
	};
}

export function shouldRestoreWallFocus(): boolean {
	return lastInteractionKeyboard;
}

export function resetFocusModality(): void {
	lastInteractionKeyboard = false;
}
