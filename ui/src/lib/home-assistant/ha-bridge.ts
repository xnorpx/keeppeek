import type { CardAction, CardBadge, CardSource } from './config';

export type HomeAssistantEntityState = {
	state: string;
	attributes?: Record<string, unknown>;
};

export type HomeAssistantLike = {
	states?: Record<string, HomeAssistantEntityState | undefined>;
	callService?: (
		domain: string,
		service: string,
		serviceData?: Record<string, unknown>,
		target?: Record<string, unknown>
	) => Promise<unknown> | void;
};

export type WatchedEntitySnapshot = {
	state: string;
	unit: string;
	friendlyName: string;
};

export type WatchedStateMap = ReadonlyMap<string, WatchedEntitySnapshot>;

const maxAutocompleteEntities = 2000;
const inactiveStates = new Set([
	'off',
	'unavailable',
	'unknown',
	'locked',
	'closed',
	'idle',
	'none'
]);

export function watchedEntityIds(sources: readonly CardSource[]): readonly string[] {
	const ids = new Set<string>();
	for (const source of sources) {
		if (source.trigger_entity) ids.add(source.trigger_entity);
		if (source.privacy_entity) ids.add(source.privacy_entity);
		for (const badge of source.badges ?? []) ids.add(badge.entity);
	}
	return [...ids];
}

export function extractWatchedStates(
	hass: HomeAssistantLike | undefined,
	entityIds: readonly string[]
): WatchedStateMap {
	const next = new Map<string, WatchedEntitySnapshot>();
	if (!hass?.states || entityIds.length === 0) return next;
	for (const id of entityIds) {
		const entry = hass.states[id];
		if (!entry) continue;
		const attrs = entry.attributes;
		next.set(id, {
			state: String(entry.state),
			unit: typeof attrs?.unit_of_measurement === 'string' ? attrs.unit_of_measurement : '',
			friendlyName: typeof attrs?.friendly_name === 'string' ? attrs.friendly_name : ''
		});
	}
	return next;
}

export function watchedStatesEqual(left: WatchedStateMap, right: WatchedStateMap): boolean {
	if (left.size !== right.size) return false;
	for (const [id, leftEntry] of left) {
		const rightEntry = right.get(id);
		if (
			!rightEntry ||
			leftEntry.state !== rightEntry.state ||
			leftEntry.unit !== rightEntry.unit ||
			leftEntry.friendlyName !== rightEntry.friendlyName
		) {
			return false;
		}
	}
	return true;
}

export function listHomeAssistantEntities(hass: HomeAssistantLike | undefined): readonly string[] {
	if (!hass?.states) return [];
	return Object.keys(hass.states).slice(0, maxAutocompleteEntities).sort();
}

export function isSourcePrivate(source: CardSource, states: WatchedStateMap): boolean {
	if (!source.privacy_entity) return false;
	const entry = states.get(source.privacy_entity);
	if (!entry) return false;
	return entry.state === (source.privacy_state ?? 'on');
}

export function findNewlyTriggeredSource(
	sources: readonly CardSource[],
	previous: WatchedStateMap,
	next: WatchedStateMap
): CardSource | null {
	for (const source of sources) {
		if (!source.trigger_entity || isSourcePrivate(source, next)) continue;
		const targetState = source.trigger_state ?? 'on';
		const prevState = previous.get(source.trigger_entity)?.state;
		const nextState = next.get(source.trigger_entity)?.state;
		if (nextState === targetState && prevState !== targetState) {
			return source;
		}
	}
	return null;
}

export function resolveBadgeText(
	badge: CardBadge,
	states: WatchedStateMap
): { label: string; value: string; active: boolean } | null {
	const entry = states.get(badge.entity);
	if (!entry) return null;
	const value = entry.unit ? `${entry.state} ${entry.unit}` : entry.state;
	const label = badge.label || entry.friendlyName || badge.entity;
	const active = !inactiveStates.has(entry.state.toLowerCase());
	return { label, value, active };
}

// Actions run strictly from explicit local user clicks, never from remote KeepPeek data.
export async function executeCardAction(
	host: HTMLElement,
	hass: HomeAssistantLike | undefined,
	action: CardAction
): Promise<void> {
	if (action.action === 'more-info' && action.entity_id) {
		host.dispatchEvent(
			new CustomEvent('hass-more-info', {
				detail: { entityId: action.entity_id },
				bubbles: true,
				composed: true
			})
		);
		return;
	}
	if (action.action === 'navigate' && action.navigation_path) {
		if (!action.navigation_path.startsWith('/') || action.navigation_path.startsWith('//')) return;
		window.history.pushState(null, '', action.navigation_path);
		window.dispatchEvent(new CustomEvent('location-changed', { bubbles: true, composed: true }));
		return;
	}
	if (action.action === 'call-service' && action.service) {
		if (!hass?.callService) throw new Error('Home Assistant service calls are unavailable.');
		const [domain, service] = action.service.split('.');
		if (!domain || !service) throw new Error('Invalid Home Assistant service name.');
		const target = action.entity_id ? { entity_id: action.entity_id } : undefined;
		await hass.callService(domain, service, action.data ?? {}, target);
	}
}
