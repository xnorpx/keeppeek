import { create, type JsonObject } from '@bufbuild/protobuf';
import {
	GetStateSchema,
	PutStateSchema,
	StateStoreCommandSchema,
	StateStoreErrorCode,
	type Ok,
	type Request,
	type StateEntry
} from './proto/webrtc_pb';
import { StateStoreRequestError } from './state-store-error';

export const homekitCapability = 'keeppeek.homekit.v1' as const;
export const homekitNamespace = 'keeppeek.integrations.homekit' as const;

const configurationKey = 'configuration';
const configurationSchema = 'keeppeek.homekit-configuration.v1';
const revealSetupKey = 'reveal-setup';
const revealSetupSchema = 'keeppeek.homekit-reveal-setup.v1';
const resetPairingsKey = 'reset-pairings';
const resetPairingsSchema = 'keeppeek.homekit-reset-pairings.v1';

export const HOMEKIT_MIN_PORT = 1_024;
export const HOMEKIT_MAX_PORT = 65_535;
export const HOMEKIT_MAX_PORT_SPAN = 256;
export const HOMEKIT_MAX_CAMERA_NAME_CHARS = 64;

export type HomeKitProfile = 'legacy' | 'experimental_2026';
export type HomeKitStreamPreference = 'auto' | 'main' | 'sub';
export type HomeKitCameraState = 'disabled' | 'running' | 'error';

export type HomeKitCameraConfiguration = {
	enabled: boolean;
	name: string | null;
	port: number | null;
	stream_preference: HomeKitStreamPreference;
	audio_enabled: boolean;
	motion_enabled: boolean;
};

export type HomeKitConfiguration = {
	enabled: boolean;
	bind: string;
	port_start: number;
	port_end: number;
	profile: HomeKitProfile;
	cameras: Record<string, HomeKitCameraConfiguration>;
};

export type HomeKitCameraStatus = {
	profile_identity: string;
	camera_id: string;
	camera_name: string;
	display_name: string;
	enabled: boolean;
	state: HomeKitCameraState;
	bind_address: string;
	port: number | null;
	paired: boolean;
	pairing_count: number;
	active_connections: number;
	active_streams: number;
	negotiated_profile: string;
	negotiated_codec: string | null;
	negotiated_resolution: string | null;
	audio_active: boolean;
	transcoding: boolean;
	last_error: string | null;
};

export type HomeKitStatus = {
	enabled: boolean;
	mdns_healthy: boolean;
	mdns_error: string | null;
	cameras: HomeKitCameraStatus[];
};

export type HomeKitIntegration = {
	configuration: HomeKitConfiguration;
	status: HomeKitStatus;
	configuration_revision: string;
};

export type HomeKitConfigurationUpdate = HomeKitConfiguration & {
	expected_configuration_revision?: string;
};

export type HomeKitSetupReveal = {
	profile_identity: string;
	display_name: string;
	setup_code: string;
	setup_uri: string;
	qr_svg: string;
	paired: boolean;
};

type SendRequest = (command: Request['command']) => Promise<Ok['result']>;

export class HomeKitControlClient {
	constructor(private readonly sendRequest: SendRequest) {}

	async get(): Promise<HomeKitIntegration> {
		const command = create(StateStoreCommandSchema, {
			action: {
				case: 'get',
				value: create(GetStateSchema, { namespace: homekitNamespace, key: configurationKey })
			}
		});
		const entry = await this.entry(command);
		return decodeHomeKitIntegration(entry, [configurationKey], [configurationSchema]);
	}

	async update(update: HomeKitConfigurationUpdate): Promise<HomeKitIntegration> {
		const command = create(StateStoreCommandSchema, {
			action: {
				case: 'put',
				value: create(PutStateSchema, {
					namespace: homekitNamespace,
					key: configurationKey,
					schema: configurationSchema,
					value: configurationStateValue(update),
					expectedRevision: parseExpectedRevision(update.expected_configuration_revision)
				})
			}
		});
		const entry = await this.entry(command);
		return decodeHomeKitIntegration(entry, [configurationKey], [configurationSchema]);
	}

	async revealSetup(profileIdentity: string): Promise<HomeKitSetupReveal> {
		const normalizedIdentity = requireProfileIdentity(profileIdentity);
		const command = create(StateStoreCommandSchema, {
			action: {
				case: 'put',
				value: create(PutStateSchema, {
					namespace: homekitNamespace,
					key: revealSetupKey,
					schema: revealSetupSchema,
					value: { profile_identity: normalizedIdentity }
				})
			}
		});
		const entry = await this.entry(command);
		if (
			entry.key !== revealSetupKey ||
			entry.schema !== revealSetupSchema ||
			!isHomeKitSetupReveal(entry.value)
		) {
			throw new Error('Server returned an invalid HomeKit setup reveal response.');
		}
		return {
			profile_identity: entry.value.profile_identity,
			display_name: entry.value.display_name,
			setup_code: entry.value.setup_code,
			setup_uri: entry.value.setup_uri,
			qr_svg: entry.value.qr_svg,
			paired: entry.value.paired
		};
	}

	async resetPairings(profileIdentity: string): Promise<HomeKitIntegration> {
		const normalizedIdentity = requireProfileIdentity(profileIdentity);
		const command = create(StateStoreCommandSchema, {
			action: {
				case: 'put',
				value: create(PutStateSchema, {
					namespace: homekitNamespace,
					key: resetPairingsKey,
					schema: resetPairingsSchema,
					value: { profile_identity: normalizedIdentity }
				})
			}
		});
		const entry = await this.entry(command);
		return decodeHomeKitIntegration(
			entry,
			[configurationKey, resetPairingsKey],
			[configurationSchema, resetPairingsSchema]
		);
	}

	private async entry(
		command: ReturnType<typeof create<typeof StateStoreCommandSchema>>
	): Promise<StateEntry> {
		const result = await this.sendRequest({ case: 'stateStoreCommand', value: command });
		if (result.case !== 'stateStoreResult' || result.value.result.case !== 'entry') {
			throw new Error('Server returned an unexpected HomeKit state response.');
		}
		const entry = result.value.result.value;
		if (entry.namespace !== homekitNamespace) {
			throw new Error('Server returned an unexpected HomeKit state namespace.');
		}
		return entry;
	}
}

export function isHomeKitRevisionConflict(cause: unknown): boolean {
	if (cause instanceof StateStoreRequestError) {
		return cause.code === StateStoreErrorCode.CONFLICT;
	}
	if (cause instanceof Error) {
		return /\b409\b|revision conflict|stale revision/i.test(cause.message);
	}
	return false;
}

/**
 * Encodes a server-generated QR SVG into a safe image data URI for `<img src>`.
 * Rejects non-SVG markup and embedded script vectors as defense-in-depth.
 */
export function homeKitQrDataUri(svg: string): string | null {
	const trimmed = svg.trim();
	if (!trimmed.startsWith('<svg') || !trimmed.endsWith('</svg>')) {
		return null;
	}
	if (/<script\b|javascript:|foreignObject\b|\son[a-z]+\s*=/i.test(trimmed)) {
		return null;
	}
	return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(trimmed)}`;
}

function requireProfileIdentity(profileIdentity: string): string {
	const trimmed = profileIdentity.trim();
	if (!trimmed) {
		throw new Error('Camera profile identity is required.');
	}
	return trimmed;
}

function parseExpectedRevision(revision: string | undefined): bigint | undefined {
	if (revision === undefined) return undefined;
	const trimmed = revision.trim();
	if (!trimmed) return undefined;
	if (!/^\d+$/.test(trimmed)) {
		throw new Error('Expected HomeKit configuration revision must be a non-negative integer.');
	}
	return BigInt(trimmed);
}

function configurationStateValue(update: HomeKitConfigurationUpdate): JsonObject {
	const { expected_configuration_revision: _revision, ...value } = update;
	return JSON.parse(JSON.stringify(value)) as JsonObject;
}

function decodeHomeKitIntegration(
	entry: StateEntry,
	allowedKeys: readonly string[],
	allowedSchemas: readonly string[]
): HomeKitIntegration {
	if (!allowedKeys.includes(entry.key) || !allowedSchemas.includes(entry.schema)) {
		throw new Error('Server returned invalid HomeKit settings.');
	}
	const parsed = parseHomeKitState(entry.value);
	if (!parsed) {
		throw new Error('Server returned invalid HomeKit settings.');
	}
	return {
		...parsed,
		configuration_revision: entry.revision.toString()
	};
}

function parseHomeKitState(
	value: unknown
): Omit<HomeKitIntegration, 'configuration_revision'> | null {
	if (!isRecord(value)) return null;
	const configuration = parseHomeKitConfiguration(value.configuration);
	const status = parseHomeKitStatus(value.status);
	if (!configuration || !status) return null;
	return { configuration, status };
}

function parseHomeKitConfiguration(value: unknown): HomeKitConfiguration | null {
	if (!isRecord(value)) return null;
	if (
		typeof value.enabled !== 'boolean' ||
		typeof value.bind !== 'string' ||
		!isFiniteNumber(value.port_start) ||
		!isFiniteNumber(value.port_end) ||
		!isHomeKitProfile(value.profile)
	) {
		return null;
	}
	const camerasRaw = value.cameras ?? {};
	if (!isRecord(camerasRaw)) return null;
	const cameras: Record<string, HomeKitCameraConfiguration> = {};
	for (const [identity, cameraValue] of Object.entries(camerasRaw)) {
		const camera = parseHomeKitCameraConfiguration(cameraValue);
		if (!camera) return null;
		cameras[identity] = camera;
	}
	return {
		enabled: value.enabled,
		bind: value.bind,
		port_start: value.port_start,
		port_end: value.port_end,
		profile: value.profile,
		cameras
	};
}

function parseHomeKitCameraConfiguration(value: unknown): HomeKitCameraConfiguration | null {
	if (!isRecord(value)) return null;
	if (
		typeof value.enabled !== 'boolean' ||
		!isNullableString(value.name) ||
		!isNullableNumber(value.port) ||
		!isHomeKitStreamPreference(value.stream_preference) ||
		typeof value.audio_enabled !== 'boolean' ||
		typeof value.motion_enabled !== 'boolean'
	) {
		return null;
	}
	return {
		enabled: value.enabled,
		name: value.name ?? null,
		port: value.port ?? null,
		stream_preference: value.stream_preference,
		audio_enabled: value.audio_enabled,
		motion_enabled: value.motion_enabled
	};
}

function parseHomeKitStatus(value: unknown): HomeKitStatus | null {
	if (!isRecord(value)) return null;
	if (
		typeof value.enabled !== 'boolean' ||
		typeof value.mdns_healthy !== 'boolean' ||
		!isNullableString(value.mdns_error) ||
		!Array.isArray(value.cameras)
	) {
		return null;
	}
	const cameras: HomeKitCameraStatus[] = [];
	for (const item of value.cameras) {
		const camera = parseHomeKitCameraStatus(item);
		if (!camera) return null;
		cameras.push(camera);
	}
	return {
		enabled: value.enabled,
		mdns_healthy: value.mdns_healthy,
		mdns_error: value.mdns_error ?? null,
		cameras
	};
}

function parseHomeKitCameraStatus(value: unknown): HomeKitCameraStatus | null {
	if (!isRecord(value)) return null;
	if (
		typeof value.profile_identity !== 'string' ||
		typeof value.camera_id !== 'string' ||
		typeof value.camera_name !== 'string' ||
		typeof value.display_name !== 'string' ||
		typeof value.enabled !== 'boolean' ||
		!isHomeKitCameraState(value.state) ||
		typeof value.bind_address !== 'string' ||
		!isNullableNumber(value.port) ||
		typeof value.paired !== 'boolean' ||
		!isFiniteNumber(value.pairing_count) ||
		!isFiniteNumber(value.active_connections) ||
		!isFiniteNumber(value.active_streams) ||
		typeof value.negotiated_profile !== 'string' ||
		!isNullableString(value.negotiated_codec) ||
		!isNullableString(value.negotiated_resolution) ||
		typeof value.audio_active !== 'boolean' ||
		typeof value.transcoding !== 'boolean' ||
		!isNullableString(value.last_error)
	) {
		return null;
	}
	return {
		profile_identity: value.profile_identity,
		camera_id: value.camera_id,
		camera_name: value.camera_name,
		display_name: value.display_name,
		enabled: value.enabled,
		state: value.state,
		bind_address: value.bind_address,
		port: value.port ?? null,
		paired: value.paired,
		pairing_count: value.pairing_count,
		active_connections: value.active_connections,
		active_streams: value.active_streams,
		negotiated_profile: value.negotiated_profile,
		negotiated_codec: value.negotiated_codec ?? null,
		negotiated_resolution: value.negotiated_resolution ?? null,
		audio_active: value.audio_active,
		transcoding: value.transcoding,
		last_error: value.last_error ?? null
	};
}

function isHomeKitSetupReveal(value: unknown): value is HomeKitSetupReveal {
	if (!isRecord(value)) return false;
	return (
		typeof value.profile_identity === 'string' &&
		typeof value.display_name === 'string' &&
		typeof value.setup_code === 'string' &&
		typeof value.setup_uri === 'string' &&
		typeof value.qr_svg === 'string' &&
		typeof value.paired === 'boolean'
	);
}

function isHomeKitProfile(value: unknown): value is HomeKitProfile {
	return value === 'legacy' || value === 'experimental_2026';
}

function isHomeKitStreamPreference(value: unknown): value is HomeKitStreamPreference {
	return value === 'auto' || value === 'main' || value === 'sub';
}

function isHomeKitCameraState(value: unknown): value is HomeKitCameraState {
	return value === 'disabled' || value === 'running' || value === 'error';
}

function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isFiniteNumber(value: unknown): value is number {
	return typeof value === 'number' && Number.isFinite(value);
}

function isNullableString(value: unknown): value is string | null | undefined {
	return value === undefined || value === null || typeof value === 'string';
}

function isNullableNumber(value: unknown): value is number | null | undefined {
	return value === undefined || value === null || isFiniteNumber(value);
}
