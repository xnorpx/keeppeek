import type { CameraHealth, CameraListItem, CameraSettings } from '$lib/types';

export const HARDWARE_DISCUSSIONS_NEW_URL = 'https://github.com/xnorpx/keeppeek/discussions/new';
export const HARDWARE_DISCUSSIONS_CATEGORY = 'hardware';
export const MAX_GITHUB_PREFILL_URL_LENGTH = 7000;

export type DiscussionCameraStatus = 'working' | 'partial' | 'not-working';

export type DiscussionFeatureKey =
	| 'live'
	| 'recording'
	| 'audio'
	| 'native-ai-events'
	| 'ptz'
	| 'browser-talk'
	| 'homekit'
	| 'home-assistant'
	| 'battery-push';

export type DiscussionFeatureState = 'working' | 'not-working' | 'na';

export type CameraDiscussionDraft = {
	cameraName: string;
	protocol: string;
	status: DiscussionCameraStatus;
	firmware: string;
	features: Record<DiscussionFeatureKey, DiscussionFeatureState>;
	notes: string;
	configToml: string;
};

export const DISCUSSION_STATUS_OPTIONS: ReadonlyArray<{
	value: DiscussionCameraStatus;
	label: string;
	fieldValue: string;
}> = [
	{ value: 'working', label: 'Working', fieldValue: 'working' },
	{ value: 'partial', label: 'Partial', fieldValue: 'partial' },
	{ value: 'not-working', label: 'Not working', fieldValue: 'not working' }
];

export const DISCUSSION_FEATURE_ITEMS: ReadonlyArray<{
	key: DiscussionFeatureKey;
	label: string;
}> = [
	{ key: 'live', label: 'Live video' },
	{ key: 'recording', label: 'Recording' },
	{ key: 'audio', label: 'Audio' },
	{ key: 'native-ai-events', label: 'Native AI / motion events' },
	{ key: 'ptz', label: 'PTZ' },
	{ key: 'browser-talk', label: 'Browser Talk' },
	{ key: 'homekit', label: 'Apple HomeKit' },
	{ key: 'home-assistant', label: 'Home Assistant' },
	{ key: 'battery-push', label: 'Battery / solar push' }
];

const IPV4_PATTERN = /\b(?:\d{1,3}\.){3}\d{1,3}\b/g;
const IPV4_EXACT_PATTERN = /^(?:\d{1,3}\.){3}\d{1,3}$/;
const RTSP_URL_PATTERN = /^(rtsps?:\/\/)(?:([^/@\s:]+):([^/@\s]+)@)?(\[[^\]]+\]|[^/:?\s]+)(.*)$/i;

function escapeTomlString(value: string): string {
	return value.replaceAll('\\', '\\\\').replaceAll('"', '\\"').replaceAll('\n', ' ');
}

function scrubIps(value: string): string {
	return value.replace(IPV4_PATTERN, '<camera_ip>').trim();
}

function toTomlKey(value: string): string {
	const cleaned = value
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, '_')
		.replace(/^_+|_+$/g, '');
	return cleaned.length > 0 ? cleaned.slice(0, 40) : 'camera';
}

export function sanitizeRtspUrlForDiscussion(rawUrl: string): string {
	const trimmed = rawUrl.trim();
	const match = RTSP_URL_PATTERN.exec(trimmed);
	if (!match) {
		return scrubIps(trimmed);
	}
	const [, scheme, user, pass, _host, rest] = match;
	const creds =
		user !== undefined || pass !== undefined
			? '{secret:CAMERA_USERNAME|url}:{secret:CAMERA_PASSWORD|url}@'
			: '';
	return `${scheme}${creds}<camera_ip>${scrubIps(rest)}`;
}

function inferCameraName(camera: CameraListItem, settings: CameraSettings | null): string {
	const manufacturer = (settings?.manufacturer_override ?? camera.manufacturer ?? '').trim();
	const model = (camera.model ?? settings?.model ?? '').trim();
	if (manufacturer && model) {
		if (model.toLowerCase().startsWith(`${manufacturer.toLowerCase()} `)) {
			return scrubIps(model);
		}
		return scrubIps(`${manufacturer} ${model}`);
	}
	if (model && !IPV4_EXACT_PATTERN.test(model)) {
		return scrubIps(model);
	}
	const displayName = (settings?.display_name ?? camera.name ?? '').trim();
	if (displayName && !IPV4_EXACT_PATTERN.test(displayName)) {
		return scrubIps(displayName);
	}
	return manufacturer ? scrubIps(`${manufacturer} Camera`) : 'IP Camera';
}

function inferProtocolLabel(
	camera: CameraListItem,
	health: CameraHealth | null,
	settings: CameraSettings | null
): string {
	if (health?.dimensions?.battery_configured) {
		return 'Battery / solar push';
	}
	const backend = settings?.backend ?? camera.backend ?? health?.backend ?? 'auto';
	const transport = (settings?.transport ?? camera.transport ?? health?.transport ?? 'tcp')
		.toLowerCase()
		.trim();
	const transportSuffix = transport === 'udp' ? 'UDP' : 'TCP';
	if (backend === 'reo-proto' || (camera.is_reolink && backend === 'auto')) {
		return `reo-proto (${transportSuffix})`;
	}
	const brand = (settings?.manufacturer_override ?? camera.manufacturer ?? '').toLowerCase();
	if (brand.includes('tapo') || brand.includes('tp-link')) {
		return 'TP-Link Tapo';
	}
	if (brand.includes('dahua') || brand.includes('empiretech')) {
		return 'Dahua / EmpireTech CGI';
	}
	if (brand.includes('hikvision') || brand.includes('annke')) {
		return 'Hikvision / Annke ISAPI';
	}
	return 'ONVIF / RTSP';
}

function inferCameraStatus(health: CameraHealth | null): DiscussionCameraStatus {
	if (!health) return 'working';
	if (health.dimensions?.battery_sleeping === true || health.state === 'healthy') {
		return 'working';
	}
	if (health.state === 'degraded' || health.state === 'stale') {
		return 'partial';
	}
	if (health.state === 'offline') {
		return 'not-working';
	}
	return 'working';
}

function inferFeatures(
	camera: CameraListItem,
	health: CameraHealth | null,
	settings: CameraSettings | null
): Record<DiscussionFeatureKey, DiscussionFeatureState> {
	const hasAudio =
		camera.capabilities?.audio === true ||
		camera.profiles.some((profile) => profile.audio != null) ||
		health?.streams.some((stream) => stream.type.toLowerCase().startsWith('audio')) === true;
	const liveWorking =
		health?.dimensions?.decodable === true ||
		health?.state === 'healthy' ||
		(health?.streams.some((stream) => (stream.frames ?? 0) > 0) ?? false);
	const recordingWorking =
		health?.dimensions?.recording_progressing === true ||
		(camera.capabilities?.recording === true && settings?.recording_mode !== 'off');
	const hasEvents = camera.capabilities?.events === true || (camera.event_types?.length ?? 0) > 0;

	return {
		live: liveWorking ? 'working' : health?.state === 'offline' ? 'not-working' : 'na',
		recording: recordingWorking ? 'working' : 'na',
		audio: hasAudio ? 'working' : 'na',
		'native-ai-events': hasEvents ? 'working' : 'na',
		ptz: camera.capabilities?.ptz ? 'working' : 'na',
		'browser-talk': camera.capabilities?.two_way_audio ? 'working' : 'na',
		homekit: 'na',
		'home-assistant': 'na',
		'battery-push': health?.dimensions?.battery_configured ? 'working' : 'na'
	};
}

function appendAudioOffsetSection(
	lines: string[],
	cameraKey: string,
	section: 'live_audio' | 'recorded_audio',
	offsets: CameraSettings['live_audio']
): void {
	if (!offsets) return;
	const entries: string[] = [];
	if (offsets.default_offset_ms) entries.push(`default_offset_ms = ${offsets.default_offset_ms}`);
	if (offsets.main_offset_ms) entries.push(`main_offset_ms = ${offsets.main_offset_ms}`);
	if (offsets.sub_offset_ms) entries.push(`sub_offset_ms = ${offsets.sub_offset_ms}`);
	if (entries.length === 0) return;
	lines.push('', `[cameras.${cameraKey}.${section}]`, ...entries);
}

export function buildSanitizedCameraToml(
	camera: CameraListItem,
	settings: CameraSettings | null
): string {
	const cameraName = inferCameraName(camera, settings);
	const rawDisplayName = (settings?.display_name ?? camera.name ?? '').trim();
	const safeDisplayName =
		rawDisplayName && !IPV4_EXACT_PATTERN.test(rawDisplayName)
			? scrubIps(rawDisplayName)
			: cameraName;
	const keySeed =
		!IPV4_EXACT_PATTERN.test(camera.id) && camera.id.trim().length > 0 ? camera.id : cameraName;
	const cameraKey = toTomlKey(keySeed);
	const manufacturer = (settings?.manufacturer_override ?? camera.manufacturer ?? '').trim();
	const backend = settings?.backend ?? camera.backend ?? 'auto';
	const transport = settings?.transport ?? camera.transport ?? 'tcp';
	const recordingMode = settings?.recording_mode ?? 'event-boost';

	const lines: string[] = [
		`[cameras.${cameraKey}]`,
		'ip = "<camera_ip>"',
		`display_name = "${escapeTomlString(safeDisplayName)}"`
	];
	if (manufacturer) {
		lines.push(`manufacturer = "${escapeTomlString(scrubIps(manufacturer))}"`);
	}
	if (settings?.username_configured !== false) {
		lines.push('username = "{secret:CAMERA_USERNAME}"');
	}
	if (settings?.password_configured !== false) {
		lines.push('password = "{secret:CAMERA_PASSWORD}"');
	}
	if (settings?.uid_configured) {
		lines.push('uid = "95270001EXAMPLE0"');
	}
	lines.push(
		`backend = "${escapeTomlString(backend)}"`,
		`transport = "${escapeTomlString(transport)}"`,
		`recording_mode = "${escapeTomlString(recordingMode)}"`
	);
	if (settings?.onvif_port) lines.push(`onvif_port = ${settings.onvif_port}`);
	if (settings?.http_port) lines.push(`http_port = ${settings.http_port}`);
	if (settings?.record_generic_motion_events) {
		lines.push('record_generic_motion_events = true');
	}
	if (settings?.main_rtsp_url) {
		lines.push(
			`main_rtsp_url = "${escapeTomlString(sanitizeRtspUrlForDiscussion(settings.main_rtsp_url))}"`
		);
	}
	if (settings?.sub_rtsp_url) {
		lines.push(
			`sub_rtsp_url = "${escapeTomlString(sanitizeRtspUrlForDiscussion(settings.sub_rtsp_url))}"`
		);
	}
	appendAudioOffsetSection(lines, cameraKey, 'live_audio', settings?.live_audio);
	appendAudioOffsetSection(lines, cameraKey, 'recorded_audio', settings?.recorded_audio);
	return lines.join('\n');
}

export function buildCameraDiscussionDraft(
	camera: CameraListItem,
	health: CameraHealth | null,
	settings: CameraSettings | null
): CameraDiscussionDraft {
	const talkback = camera.capabilities?.talkback;
	const notes =
		talkback?.status === 'supported' && talkback.method
			? `Talkback: ${scrubIps(talkback.label)}`
			: '';
	return {
		cameraName: inferCameraName(camera, settings),
		protocol: inferProtocolLabel(camera, health, settings),
		status: inferCameraStatus(health),
		firmware: scrubIps(camera.firmware_version ?? health?.firmware_version ?? ''),
		features: inferFeatures(camera, health, settings),
		notes,
		configToml: buildSanitizedCameraToml(camera, settings)
	};
}

export function formatCameraDiscussionMarkdown(draft: CameraDiscussionDraft): string {
	const statusEntry =
		DISCUSSION_STATUS_OPTIONS.find((option) => option.value === draft.status) ??
		DISCUSSION_STATUS_OPTIONS[0];
	const headerLines = [
		`Camera: ${scrubIps(draft.cameraName) || 'IP Camera'}`,
		`Protocol: ${draft.protocol.trim() || 'ONVIF / RTSP'}`,
		`Status: ${statusEntry.fieldValue}`
	];
	if (draft.firmware.trim()) {
		headerLines.push(`Firmware: ${scrubIps(draft.firmware)}`);
	}

	const checklistLines = DISCUSSION_FEATURE_ITEMS.map(({ key, label }) => {
		const checked = draft.features[key] === 'working' ? 'x' : ' ';
		return `- [${checked}] ${label}`;
	});
	const notWorkingLabels = DISCUSSION_FEATURE_ITEMS.filter(
		({ key }) => draft.features[key] === 'not-working'
	).map(({ label }) => label);

	const footerLines = [
		`Not working: ${notWorkingLabels.length > 0 ? notWorkingLabels.join(', ') : 'none'}`
	];
	if (draft.notes.trim()) {
		footerLines.push(`Notes: ${scrubIps(draft.notes)}`);
	}

	return [
		headerLines.join('\n'),
		'',
		checklistLines.join('\n'),
		'',
		footerLines.join('\n'),
		'',
		'```toml',
		draft.configToml.trim(),
		'```'
	].join('\n');
}

export function buildGitHubDiscussionUrl(
	draft: CameraDiscussionDraft,
	markdown = formatCameraDiscussionMarkdown(draft)
): { url: string; bodyIncluded: boolean } {
	const title = scrubIps(draft.cameraName) || 'IP Camera';
	const fullParams = new URLSearchParams({
		category: HARDWARE_DISCUSSIONS_CATEGORY,
		title,
		body: markdown
	});
	const fullUrl = `${HARDWARE_DISCUSSIONS_NEW_URL}?${fullParams.toString()}`;
	if (fullUrl.length <= MAX_GITHUB_PREFILL_URL_LENGTH) {
		return { url: fullUrl, bodyIncluded: true };
	}
	const fallbackParams = new URLSearchParams({
		category: HARDWARE_DISCUSSIONS_CATEGORY,
		title
	});
	return {
		url: `${HARDWARE_DISCUSSIONS_NEW_URL}?${fallbackParams.toString()}`,
		bodyIncluded: false
	};
}
