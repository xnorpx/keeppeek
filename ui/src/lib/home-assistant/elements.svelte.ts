import { mount, unmount } from 'svelte';
import Card from './Card.svelte';
import styles from './card.css?inline';
import {
	configObject,
	isStubOrIncompleteConfig,
	maxSources,
	parseCardConfig,
	type CardAction,
	type CardConfig,
	type CardSource
} from './config';
import {
	KeepPeekConnectionManager,
	type CardLease,
	type PtzMovement,
	type SessionSnapshot,
	type SourceChoice
} from './connection-manager';
import { DirectSession } from './direct-session';
import type { StoredPlaybackStatus } from './direct-stored-media';
import Editor from './Editor.svelte';
import {
	executeCardAction,
	extractWatchedStates,
	findNewlyTriggeredSource,
	listHomeAssistantEntities,
	watchedEntityIds,
	watchedStatesEqual,
	type HomeAssistantLike,
	type WatchedStateMap
} from './ha-bridge';

export const version: string = import.meta.env.VITE_KEEPPEEK_CARD_VERSION ?? 'development';

export class CardView {
	config = $state.raw<CardConfig | null>(null);
	incomplete = $state(false);
	snapshot = $state.raw<SessionSnapshot | null>(null);
	visible = $state(false);
	watchedStates = $state.raw<WatchedStateMap>(new Map());
	triggeredSourceId = $state<string | null>(null);
}

class EditorView {
	config = $state.raw<Record<string, unknown>>({});
	cameras = $state.raw<readonly SourceChoice[]>([]);
	message = $state<string | null>(null);
	entityIds = $state.raw<readonly string[]>([]);
}

function manager(): KeepPeekConnectionManager {
	const key = Symbol.for('keeppeek.card.connections.v1');
	const existing: unknown = Reflect.get(window, key);
	if (existing instanceof KeepPeekConnectionManager) return existing;
	const created = new KeepPeekConnectionManager(
		(config, notify) => new DirectSession(config, notify)
	);
	Reflect.set(window, key, created);
	return created;
}

function shadow(element: HTMLElement): ShadowRoot {
	const root = element.attachShadow({ mode: 'open' });
	const style = document.createElement('style');
	style.textContent = styles;
	root.append(style);
	return root;
}

if (typeof window !== 'undefined') {
	class KeepPeekCard extends HTMLElement {
		#hass: HomeAssistantLike | undefined;
		#watchedIds: readonly string[] = [];
		#triggerTimer: ReturnType<typeof setTimeout> | undefined;
		#root = shadow(this);
		#view = new CardView();
		#mounted: ReturnType<typeof mount> | null = null;
		#events: AbortController | null = null;
		#observer: IntersectionObserver | null = null;
		#intersecting = false;
		#acquisition: AbortController | null = null;
		#lease: CardLease | null = null;
		#sources: CardSource[] = [];
		#audioSources: string[] = [];
		#eventSources: string[] = [];

		get hass(): HomeAssistantLike | undefined {
			return this.#hass;
		}

		set hass(value: HomeAssistantLike | undefined) {
			this.#hass = value;
			if (!this.#view.config || this.#watchedIds.length === 0) return;
			const next = extractWatchedStates(value, this.#watchedIds);
			if (watchedStatesEqual(this.#view.watchedStates, next)) return;
			const triggered = findNewlyTriggeredSource(
				this.#view.config.sources,
				this.#view.watchedStates,
				next
			);
			this.#view.watchedStates = next;
			if (triggered) this.activateTrigger(triggered);
		}

		setConfig(value: unknown): void {
			if (isStubOrIncompleteConfig(value)) {
				this.release();
				this.clearTrigger();
				this.#view.config = null;
				this.#view.incomplete = true;
				this.#view.snapshot = null;
				this.#watchedIds = [];
				this.#view.watchedStates = new Map();
				this.#sources = [];
				return;
			}
			let config: CardConfig;
			try {
				config = parseCardConfig(value);
			} catch (error) {
				this.release();
				this.clearTrigger();
				this.#view.config = null;
				this.#view.incomplete = false;
				this.#watchedIds = [];
				this.#sources = [];
				this.report('Invalid card configuration. Check the endpoint, access key, and sources.');
				throw error;
			}
			if (
				config.endpoint !== this.#view.config?.endpoint ||
				config.token !== this.#view.config?.token
			) {
				this.release();
			}
			this.#view.incomplete = false;
			this.#view.config = config;
			this.#watchedIds = watchedEntityIds(config.sources);
			this.#view.watchedStates = extractWatchedStates(this.#hass, this.#watchedIds);
			this.demand(config.layout === 'single' ? config.sources.slice(0, 1) : config.sources);
			this.activity();
		}

		connectedCallback(): void {
			if (this.#mounted) return;
			this.#mounted = mount(Card, {
				target: this.#root,
				props: this.buildCardProps()
			});
			this.#events = new AbortController();
			const options = { signal: this.#events.signal };
			document.addEventListener('visibilitychange', () => this.activity(), options);
			window.addEventListener('pagehide', () => this.release(), options);
			window.addEventListener('pageshow', () => this.activity(), options);
			this.#observer = new IntersectionObserver((entries) => {
				this.#intersecting = entries.some((entry) => entry.isIntersecting);
				this.activity();
			});
			this.#observer.observe(this);
		}

		private buildCardProps() {
			return {
				state: this.#view,
				onretry: () => {
					if (this.#lease) this.#lease.retry();
					else {
						this.release();
						this.activity();
					}
				},
				ondemand: (sources: CardSource[]) => this.demand(sources),
				onaudio: (sourceIds: string[]) => this.demandAudio(sourceIds),
				onevents: (sourceIds: string[]) => this.demandEvents(sourceIds),
				onquerytimeline: (sourceId: string, startMs: number, endMs: number) =>
					this.#lease?.queryTimeline(sourceId, startMs, endMs) ??
					Promise.resolve({ ranges: [], events: [] }),
				onopentimeline: (
					sourceId: string,
					timestampMs: number,
					endTimeMs: number,
					playbackRate: number,
					onstatus: (status: StoredPlaybackStatus) => void
				) =>
					this.#lease?.openTimelinePlayback(
						sourceId,
						timestampMs,
						endTimeMs,
						playbackRate,
						onstatus
					) ?? Promise.resolve(null),
				onmute: (sourceId: string, muted: boolean) => this.#lease?.setAudioMuted(sourceId, muted),
				onstarttalkback: (sourceId: string) => {
					void this.#lease?.startTalkback(sourceId).catch(() => undefined);
				},
				onstoptalkback: () => {
					void this.#lease?.stopTalkback().catch(() => undefined);
				},
				onplayreply: (sourceId: string, assetId: string) => {
					void this.#lease?.playQuickReply(sourceId, assetId).catch(() => undefined);
				},
				onplaychime: (sourceId: string, assetId: string) => {
					void this.#lease?.playChime(sourceId, assetId).catch(() => undefined);
				},
				onptzmove: (sourceId: string, movement: PtzMovement) => {
					void this.#lease?.ptzContinuous(sourceId, movement).catch(() => undefined);
				},
				onptzstop: (sourceId: string) => {
					void this.#lease?.ptzStop(sourceId).catch(() => undefined);
				},
				onlistpresets: (sourceId: string) =>
					this.#lease?.listPtzPresets(sourceId) ?? Promise.resolve([]),
				ongotopreset: (sourceId: string, presetId: number) => {
					void this.#lease?.gotoPtzPreset(sourceId, presetId).catch(() => undefined);
				},
				onsnapshot: (sourceId: string) =>
					this.#lease?.captureSnapshot(sourceId) ?? Promise.resolve(null),
				ongetstats: (key: string) => this.#lease?.getVideoStats(key) ?? Promise.resolve(null),
				onaction: (action: CardAction) => {
					void executeCardAction(this, this.#hass, action).catch(() => undefined);
				},
				ondismisstrigger: () => this.clearTrigger()
			};
		}

		disconnectedCallback(): void {
			queueMicrotask(() => {
				if (this.isConnected) return;
				this.#events?.abort();
				this.#observer?.disconnect();
				this.#intersecting = false;
				this.clearTrigger();
				this.release();
				if (this.#mounted) void unmount(this.#mounted);
				this.#mounted = null;
			});
		}

		private activateTrigger(source: CardSource): void {
			this.clearTrigger();
			this.#view.triggeredSourceId = source.source_id;
			const seconds = source.untrigger_seconds ?? 30;
			this.#triggerTimer = setTimeout(() => {
				this.#triggerTimer = undefined;
				this.#view.triggeredSourceId = null;
			}, seconds * 1000);
		}

		private clearTrigger(): void {
			clearTimeout(this.#triggerTimer);
			this.#triggerTimer = undefined;
			if (this.#view.triggeredSourceId !== null) this.#view.triggeredSourceId = null;
		}

		private demand(sources: CardSource[]): void {
			this.#sources = sources;
			try {
				this.#lease?.updateSources(sources);
			} catch {
				this.release();
				this.report('Limit this server to 16 simultaneous source and quality selections.');
			}
		}

		private demandAudio(sourceIds: string[]): void {
			this.#audioSources = sourceIds;
			this.#lease?.updateAudioSources(sourceIds);
		}

		private demandEvents(sourceIds: string[]): void {
			this.#eventSources = sourceIds;
			this.#lease?.updateEventSources(sourceIds);
		}

		private activity(): void {
			this.#view.visible =
				this.isConnected && this.#intersecting && document.visibilityState !== 'hidden';
			if (!this.#view.visible) {
				this.release();
				return;
			}
			const config = this.#view.config;
			if (!config || this.#acquisition) return;
			const controller = new AbortController();
			this.#acquisition = controller;
			this.#view.snapshot = null;
			void manager()
				.acquire(
					{ ...config, sources: this.#sources },
					(snapshot) => {
						if (!controller.signal.aborted) this.#view.snapshot = snapshot;
					},
					controller.signal
				)
				.then(async (lease) => {
					if (controller.signal.aborted) {
						await lease.release();
						return;
					}
					this.#lease = lease;
					lease.updateSources(this.#sources);
					if (this.#audioSources.length > 0) lease.updateAudioSources(this.#audioSources);
					if (this.#eventSources.length > 0) lease.updateEventSources(this.#eventSources);
				})
				.catch(() => {
					if (!controller.signal.aborted) {
						this.release();
						this.report(
							'Cannot open this card. Check its settings and the shared connection limits.'
						);
					}
				});
		}

		private release(): void {
			this.#acquisition?.abort();
			this.#acquisition = null;
			const lease = this.#lease;
			this.#lease = null;
			if (lease) {
				void lease.stopTalkback().catch(() => undefined);
				void lease
					.release()
					.catch(() =>
						this.report('The session could not be deleted. Check KeepPeek connectivity.')
					);
			}
		}

		private report(message: string): void {
			this.#view.snapshot = { status: 'error', message, cameras: [], streams: new Map() };
		}

		getCardSize(): number {
			return Math.max(3, Math.ceil(this.getBoundingClientRect().height / 50));
		}
		getGridOptions() {
			return { columns: 12, min_columns: 3, min_rows: 3 };
		}
		static getConfigElement(): HTMLElement {
			return document.createElement('keeppeek-card-editor');
		}
		static getStubConfig() {
			return { endpoint: '', token: '', sources: [], layout: 'grid', columns: 2 };
		}
	}

	class KeepPeekCardEditor extends HTMLElement {
		#hass: HomeAssistantLike | undefined;
		#root = shadow(this);
		#view = new EditorView();
		#mounted: ReturnType<typeof mount> | null = null;
		#acquisition: AbortController | null = null;
		#lease: CardLease | null = null;

		get hass(): HomeAssistantLike | undefined {
			return this.#hass;
		}

		set hass(value: HomeAssistantLike | undefined) {
			this.#hass = value;
			this.#view.entityIds = listHomeAssistantEntities(value);
		}

		setConfig(value: unknown): void {
			const config = configObject(value);
			if (
				Array.isArray(config.sources) &&
				(config.sources.length > maxSources ||
					config.sources.some((source) => !source || typeof source !== 'object'))
			) {
				throw new Error('The editor supports at most 16 source objects.');
			}
			if (
				config.endpoint !== this.#view.config.endpoint ||
				config.token !== this.#view.config.token
			) {
				this.release();
			}
			this.#view.config = { ...config };
		}

		connectedCallback(): void {
			if (this.#mounted) return;
			const state = this.#view;
			this.#mounted = mount(Editor, {
				target: this.#root,
				props: {
					get config() {
						return state.config;
					},
					get cameras() {
						return state.cameras;
					},
					get message() {
						return state.message;
					},
					get entityIds() {
						return state.entityIds;
					},
					version,
					onchange: (config: Record<string, unknown>) => {
						this.setConfig(config);
						this.dispatchEvent(
							new CustomEvent('config-changed', {
								detail: { config },
								bubbles: true,
								composed: true
							})
						);
					},
					ondiscover: () => {
						void this.discover();
					}
				}
			});
		}

		disconnectedCallback(): void {
			queueMicrotask(() => {
				if (this.isConnected) return;
				this.release();
				if (this.#mounted) void unmount(this.#mounted);
				this.#mounted = null;
			});
		}

		private async discover(): Promise<void> {
			this.release();
			let config: CardConfig;
			try {
				config = parseCardConfig({
					...this.#view.config,
					type: 'custom:keeppeek-card',
					sources: [{ source_id: 'discovery' }]
				});
			} catch (error) {
				this.#view.message =
					error instanceof Error ? error.message : 'Check the card configuration.';
				return;
			}
			const controller = new AbortController();
			this.#acquisition = controller;
			try {
				const lease = await manager().acquire(
					{ ...config, sources: [] },
					(snapshot) => {
						if (controller.signal.aborted) return;
						this.#view.cameras = snapshot.cameras;
						this.#view.message = snapshot.message;
					},
					controller.signal
				);
				if (controller.signal.aborted) await lease.release();
				else this.#lease = lease;
			} catch {
				if (!controller.signal.aborted) {
					this.#view.message = 'Cannot load sources. Check the connection settings and limits.';
				}
			}
		}

		private release(): void {
			this.#acquisition?.abort();
			this.#acquisition = null;
			const lease = this.#lease;
			this.#lease = null;
			if (lease) {
				void lease.release().catch(() => {
					this.#view.message = 'The discovery session could not be deleted.';
				});
			}
		}
	}

	if (!customElements.get('keeppeek-card')) customElements.define('keeppeek-card', KeepPeekCard);
	if (!customElements.get('keeppeek-card-editor')) {
		customElements.define('keeppeek-card-editor', KeepPeekCardEditor);
	}
	const cards: Array<{
		type: string;
		name: string;
		description?: string;
		documentationURL?: string;
	}> = Reflect.get(window, 'customCards') ?? [];
	if (!cards.some((card) => card.type === 'keeppeek-card')) {
		cards.push({
			type: 'keeppeek-card',
			name: 'KeepPeek',
			description: 'Direct WebRTC live cameras, audio, talkback, doorbell, PTZ, and HA actions.',
			documentationURL: 'https://github.com/xnorpx/keeppeek/blob/main/docs/home-assistant.md'
		});
	}
	Reflect.set(window, 'customCards', cards);
}
