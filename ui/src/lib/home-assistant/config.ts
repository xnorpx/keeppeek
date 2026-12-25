export const maxSources = 16;
export const maxAudioStreams = 4;
export const maxBadgesPerSource = 4;
export const maxActionsPerSource = 4;
const maxActionDataKeys = 16;
const entityIdPattern = /^[a-z0-9_]+\.[a-z0-9_]+$/;

export type VideoQualityChoice = 'auto' | 'low' | 'high';
export type CardLayout = 'grid' | 'single' | 'hero';
export type CardAspectRatio = '16:9' | '4:3' | '1:1' | 'auto';
export type CardFit = 'contain' | 'cover';
export type ControlsMode = 'auto' | 'always' | 'never';
export type CardActionIcon =
	'power' | 'lock' | 'lock-open' | 'lightbulb' | 'bell' | 'shield' | 'play' | 'external-link';

export const cardActionIcons: readonly CardActionIcon[] = [
	'power',
	'lock',
	'lock-open',
	'lightbulb',
	'bell',
	'shield',
	'play',
	'external-link'
];

export type CardAction = {
	label: string;
	icon?: CardActionIcon;
	action: 'call-service' | 'more-info' | 'navigate';
	service?: string;
	entity_id?: string;
	data?: Record<string, string | number | boolean>;
	navigation_path?: string;
};

export type CardBadge = {
	entity: string;
	label?: string;
};

export type CardFeatures = {
	audio: boolean;
	talkback: boolean;
	doorbell: boolean;
	ptz: boolean;
	digital_zoom: boolean;
	snapshot: boolean;
	fullscreen: boolean;
	events: boolean;
	timeline: boolean;
};

export const defaultFeatures: Readonly<CardFeatures> = Object.freeze({
	audio: true,
	talkback: true,
	doorbell: true,
	ptz: true,
	digital_zoom: true,
	snapshot: true,
	fullscreen: true,
	events: true,
	timeline: true
});

export type CardSource = {
	source_id: string;
	title?: string;
	quality: VideoQualityChoice;
	focus_quality?: VideoQualityChoice;
	trigger_entity?: string;
	trigger_state?: string;
	untrigger_seconds?: number;
	privacy_entity?: string;
	privacy_state?: string;
	badges?: CardBadge[];
	actions?: CardAction[];
};

export type CardConfig = {
	type: 'custom:keeppeek-card';
	endpoint: string;
	token: string;
	sources: CardSource[];
	title?: string;
	layout: CardLayout;
	columns: number;
	aspect_ratio: CardAspectRatio;
	fit: CardFit;
	hide_header: boolean;
	controls_mode: ControlsMode;
	show_name: boolean;
	show_status: boolean;
	show_stats: boolean;
	focus_quality?: VideoQualityChoice;
	cycle_seconds: number;
	keeppeek_link: boolean;
	features: CardFeatures;
	view: 'live' | 'timeline' | 'events';
};

export function configObject(value: unknown): Record<string, unknown> {
	if (!value || typeof value !== 'object' || Array.isArray(value)) {
		throw new Error('Card configuration must be an object.');
	}
	return value as Record<string, unknown>;
}

export function isStubOrIncompleteConfig(value: unknown): boolean {
	if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
	const record = value as Record<string, unknown>;
	const emptyEndpoint = record.endpoint === undefined || record.endpoint === '';
	const emptyToken = record.token === undefined || record.token === '';
	const emptySources =
		record.sources === undefined || (Array.isArray(record.sources) && record.sources.length === 0);
	return emptyEndpoint && emptyToken && emptySources;
}

export function parseEndpoint(value: unknown): string {
	const message = 'Set endpoint to an HTTPS KeepPeek URL without credentials, query, or fragment.';
	if (typeof value !== 'string' || value.length > 2048) throw new Error(message);
	let endpoint: URL;
	try {
		endpoint = new URL(value);
	} catch {
		throw new Error(message);
	}
	const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(endpoint.hostname);
	if (endpoint.protocol !== 'https:' && !(loopback && endpoint.protocol === 'http:')) {
		throw new Error(message);
	}
	if (endpoint.username || endpoint.password || endpoint.search || endpoint.hash) {
		throw new Error(message);
	}
	return endpoint.href.replace(/\/+$/, '');
}

function text(value: unknown, name: string, maxLength = 160): string {
	if (
		typeof value !== 'string' ||
		!value.trim() ||
		value.length > maxLength ||
		/[\r\n\0]/.test(value)
	) {
		throw new Error(`Set a nonempty ${name} of at most ${maxLength} characters.`);
	}
	return value;
}

function entityId(value: unknown, name: string): string {
	if (typeof value !== 'string' || value.length > 120 || !entityIdPattern.test(value)) {
		throw new Error(`Set ${name} to a valid Home Assistant entity ID (domain.object_id).`);
	}
	return value;
}

function bool(value: unknown, fallback: boolean, name: string): boolean {
	if (value === undefined) return fallback;
	if (typeof value !== 'boolean') throw new Error(`Set ${name} to true or false.`);
	return value;
}

function intRange(
	value: unknown,
	min: number,
	max: number,
	fallback: number,
	name: string
): number {
	if (value === undefined) return fallback;
	if (typeof value !== 'number' || !Number.isInteger(value) || value < min || value > max) {
		throw new Error(`Set ${name} to an integer between ${min} and ${max}.`);
	}
	return value;
}

function choice<const Value extends string>(
	value: unknown,
	choices: readonly Value[],
	fallback: Value,
	name: string
): Value {
	if (value === undefined) return fallback;
	if (!choices.includes(value as Value)) throw new Error(`Select a supported ${name}.`);
	return value as Value;
}

function parseActionData(value: unknown): Record<string, string | number | boolean> {
	const raw = configObject(value);
	const entries = Object.entries(raw);
	if (entries.length > maxActionDataKeys) {
		throw new Error(`Action data supports at most ${maxActionDataKeys} keys.`);
	}
	const result: Record<string, string | number | boolean> = {};
	for (const [key, item] of entries) {
		if (!key || key.length > 64 || /[\r\n\0]/.test(key)) {
			throw new Error('Action data keys must be nonempty strings up to 64 characters.');
		}
		if (
			typeof item !== 'string' &&
			typeof item !== 'boolean' &&
			!(typeof item === 'number' && Number.isFinite(item))
		) {
			throw new Error('Action data values must be strings, finite numbers, or booleans.');
		}
		result[key] = item;
	}
	return result;
}

function parseActions(value: unknown): CardAction[] {
	if (!Array.isArray(value) || value.length > maxActionsPerSource) {
		throw new Error(`Configure at most ${maxActionsPerSource} actions per camera.`);
	}
	return value.map((item) => {
		const raw = configObject(item);
		const action = choice(
			raw.action,
			['call-service', 'more-info', 'navigate'],
			'call-service',
			'action type'
		);
		const parsed: CardAction = {
			label: text(raw.label, 'action label', 40),
			action,
			...(raw.icon === undefined
				? {}
				: { icon: choice(raw.icon, cardActionIcons, 'power', 'action icon') })
		};
		if (action === 'call-service') {
			if (
				typeof raw.service !== 'string' ||
				raw.service.length > 80 ||
				!entityIdPattern.test(raw.service)
			) {
				throw new Error('Set service to a valid Home Assistant service (domain.service).');
			}
			parsed.service = raw.service;
			if (raw.entity_id !== undefined)
				parsed.entity_id = entityId(raw.entity_id, 'action entity_id');
			if (raw.data !== undefined) parsed.data = parseActionData(raw.data);
		} else if (action === 'more-info') {
			parsed.entity_id = entityId(raw.entity_id, 'action entity_id');
		} else if (action === 'navigate') {
			const path = text(raw.navigation_path, 'navigation path', 256);
			if (!path.startsWith('/') || path.startsWith('//')) {
				throw new Error('Set navigation_path to a relative path starting with /.');
			}
			parsed.navigation_path = path;
		}
		return parsed;
	});
}

function parseBadges(value: unknown): CardBadge[] {
	if (!Array.isArray(value) || value.length > maxBadgesPerSource) {
		throw new Error(`Configure at most ${maxBadgesPerSource} badges per camera.`);
	}
	return value.map((item) => {
		const raw = configObject(item);
		return {
			entity: entityId(raw.entity, 'badge entity'),
			...(raw.label === undefined ? {} : { label: text(raw.label, 'badge label', 40) })
		};
	});
}

function parseFeatures(value: unknown): CardFeatures {
	if (value === undefined) return { ...defaultFeatures };
	const raw = configObject(value);
	return {
		audio: bool(raw.audio, defaultFeatures.audio, 'features.audio'),
		talkback: bool(raw.talkback, defaultFeatures.talkback, 'features.talkback'),
		doorbell: bool(raw.doorbell, defaultFeatures.doorbell, 'features.doorbell'),
		ptz: bool(raw.ptz, defaultFeatures.ptz, 'features.ptz'),
		digital_zoom: bool(raw.digital_zoom, defaultFeatures.digital_zoom, 'features.digital_zoom'),
		snapshot: bool(raw.snapshot, defaultFeatures.snapshot, 'features.snapshot'),
		fullscreen: bool(raw.fullscreen, defaultFeatures.fullscreen, 'features.fullscreen'),
		events: bool(raw.events, defaultFeatures.events, 'features.events'),
		timeline: bool(raw.timeline, defaultFeatures.timeline, 'features.timeline')
	};
}

function parseSource(item: unknown): CardSource {
	const raw = configObject(item);
	const source: CardSource = {
		source_id: text(raw.source_id, 'source ID'),
		...(raw.title === undefined ? {} : { title: text(raw.title, 'source title') }),
		quality: choice(raw.quality, ['auto', 'low', 'high'], 'auto', 'video quality')
	};
	if (raw.focus_quality !== undefined) {
		source.focus_quality = choice(
			raw.focus_quality,
			['auto', 'low', 'high'],
			'high',
			'focus quality'
		);
	}
	if (raw.trigger_entity !== undefined) {
		source.trigger_entity = entityId(raw.trigger_entity, 'trigger entity');
		source.trigger_state =
			raw.trigger_state === undefined ? 'on' : text(raw.trigger_state, 'trigger state', 64);
		source.untrigger_seconds = intRange(raw.untrigger_seconds, 5, 300, 30, 'untrigger_seconds');
	}
	if (raw.privacy_entity !== undefined) {
		source.privacy_entity = entityId(raw.privacy_entity, 'privacy entity');
		source.privacy_state =
			raw.privacy_state === undefined ? 'on' : text(raw.privacy_state, 'privacy state', 64);
	}
	if (raw.badges !== undefined) source.badges = parseBadges(raw.badges);
	if (raw.actions !== undefined) source.actions = parseActions(raw.actions);
	return source;
}

function parseSources(value: unknown): CardSource[] {
	if (!Array.isArray(value) || value.length < 1 || value.length > maxSources) {
		throw new Error(`Select between 1 and ${maxSources} camera sources.`);
	}
	const sources = value.map(parseSource);
	if (new Set(sources.map((source) => source.source_id)).size !== sources.length) {
		throw new Error('Select each source ID only once per card.');
	}
	return sources;
}

function parseCycleSeconds(value: unknown): number {
	if (value === undefined || value === 0) return 0;
	return intRange(value, 5, 300, 0, 'cycle_seconds');
}

export function parseCardConfig(value: unknown): CardConfig {
	const config = configObject(value);
	if (config.type !== 'custom:keeppeek-card') throw new Error('Set type to custom:keeppeek-card.');
	const endpoint = parseEndpoint(config.endpoint);
	if (typeof config.token !== 'string' || !/^[\x21-\x7e]{1,512}$/.test(config.token)) {
		throw new Error('Set a KeepPeek access key in token. YAML secret references must be resolved.');
	}
	const result: CardConfig = {
		type: 'custom:keeppeek-card',
		endpoint,
		token: config.token,
		sources: parseSources(config.sources),
		...(config.title === undefined ? {} : { title: text(config.title, 'card title') }),
		layout: choice(config.layout, ['grid', 'single', 'hero'], 'grid', 'layout'),
		columns: intRange(config.columns, 1, 4, 2, 'columns'),
		aspect_ratio: choice(
			config.aspect_ratio,
			['16:9', '4:3', '1:1', 'auto'],
			'16:9',
			'aspect ratio'
		),
		fit: choice(config.fit, ['contain', 'cover'], 'contain', 'fit mode'),
		hide_header: bool(config.hide_header, false, 'hide_header'),
		controls_mode: choice(
			config.controls_mode,
			['auto', 'always', 'never'],
			'auto',
			'controls mode'
		),
		show_name: bool(config.show_name, true, 'show_name'),
		show_status: bool(config.show_status, true, 'show_status'),
		show_stats: bool(config.show_stats, false, 'show_stats'),
		cycle_seconds: parseCycleSeconds(config.cycle_seconds),
		keeppeek_link: bool(config.keeppeek_link, false, 'keeppeek_link'),
		features: parseFeatures(config.features),
		view: choice(config.view, ['live', 'timeline', 'events'], 'live', 'view')
	};
	if (config.focus_quality !== undefined) {
		result.focus_quality = choice(
			config.focus_quality,
			['auto', 'low', 'high'],
			'high',
			'focus quality'
		);
	}
	return result;
}
