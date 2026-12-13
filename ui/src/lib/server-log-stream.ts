import type { ServerLogEntry } from './types';

export type LogStreamState = 'connecting' | 'connected' | 'reconnecting' | 'closed';

export interface LogStreamCallbacks {
	onentry: (entry: ServerLogEntry) => void;
	onstate: (state: LogStreamState) => void;
	ongap: (dropped: number) => void;
	onreplaytruncated: () => void;
}

export type LogStreamEvent =
	| { type: 'entry'; entry: ServerLogEntry }
	| { type: 'gap'; dropped: number }
	| { type: 'replay-truncated' };

export type LogStreamHandle = {
	unsubscribe: () => Promise<void>;
	replayTruncated: boolean;
};

export type LogStreamSubscriber = (
	options: { afterSequence?: number; tail?: number; signal: AbortSignal },
	onEvent: (event: LogStreamEvent) => void,
	onInterrupted: () => void
) => Promise<LogStreamHandle>;

const reconnectDelayMs = 1_000;

export class ServerLogStream {
	private controller: AbortController | null = null;
	private activeHandle: LogStreamHandle | null = null;
	private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
	private generation = 0;
	private running = false;
	private after: number | undefined;
	private tail = 200;

	constructor(
		private readonly callbacks: LogStreamCallbacks,
		private readonly subscribeStream: LogStreamSubscriber
	) {}

	start(after?: number, tail = 200): void {
		this.close(false);
		this.running = true;
		this.after = after;
		this.tail = tail;
		this.callbacks.onstate('connecting');
		void this.connect(this.generation);
	}

	close(reportState = true): void {
		this.running = false;
		this.generation += 1;
		this.controller?.abort();
		this.controller = null;
		const handle = this.activeHandle;
		this.activeHandle = null;
		if (handle) void handle.unsubscribe().catch(() => undefined);
		if (this.reconnectTimer !== null) clearTimeout(this.reconnectTimer);
		this.reconnectTimer = null;
		if (reportState) this.callbacks.onstate('closed');
	}

	private async connect(generation: number): Promise<void> {
		const controller = new AbortController();
		this.controller = controller;
		try {
			const handle = await this.subscribeStream(
				{ afterSequence: this.after, tail: this.tail, signal: controller.signal },
				(event) => {
					if (!this.current(generation)) return;
					this.dispatch(event);
				},
				() => {
					if (this.current(generation)) {
						this.activeHandle = null;
						this.reconnect(generation);
					}
				}
			);
			if (!this.current(generation)) {
				void handle.unsubscribe().catch(() => undefined);
				return;
			}
			this.activeHandle = handle;
			this.callbacks.onstate('connected');
		} catch (error) {
			if (this.current(generation) && !isAbortError(error)) this.reconnect(generation);
		}
	}

	private dispatch(event: LogStreamEvent): void {
		if (event.type === 'entry') {
			this.after = event.entry.sequence;
			this.callbacks.onentry(event.entry);
			return;
		}
		if (event.type === 'gap') {
			this.callbacks.ongap(event.dropped);
			return;
		}
		this.callbacks.onreplaytruncated();
	}

	private reconnect(generation: number): void {
		this.callbacks.onstate('reconnecting');
		this.reconnectTimer = setTimeout(() => {
			this.reconnectTimer = null;
			if (this.current(generation)) void this.connect(generation);
		}, reconnectDelayMs);
	}

	private current(generation: number): boolean {
		return this.running && this.generation === generation;
	}
}

function isAbortError(error: unknown): boolean {
	return error instanceof DOMException && error.name === 'AbortError';
}
