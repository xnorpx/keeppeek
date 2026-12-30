import { create, type MessageInitShape } from '@bufbuild/protobuf';
import {
	RemoteRelayCommandSchema,
	RemoteRelayState,
	type Ok,
	type RemoteRelayPairingResult,
	type RemoteRelaySettings,
	type RemoteRelayStatus,
	type Request
} from './proto/webrtc_pb';

export const remoteRelayCapability = 'keeppeek.remote-relay.v1' as const;
export const DEFAULT_REMOTE_RELAY_ORIGIN = 'https://keeppeek.app' as const;
export const MIN_KEEPALIVE_SECS = 30;
export const MAX_KEEPALIVE_SECS = 45;

const CROCKFORD_ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';

export type ValidationResult = {
	valid: boolean;
	normalized: string;
	error: string | null;
};

type Send = (command: Request['command'], timeoutMs?: number) => Promise<Ok['result']>;
const invalidResponseMessage = 'Server returned an invalid remote relay response.';

export function formatPairingCode(raw: string): string {
	const compact = raw
		.toUpperCase()
		.replace(/[\s-]+/g, '')
		.slice(0, 8);
	return compact.length > 4 ? `${compact.slice(0, 4)}-${compact.slice(4)}` : compact;
}

export function validatePairingCode(raw: string): ValidationResult {
	let normalized = '';
	for (const ch of raw) {
		if (ch === '-' || ch === ' ') continue;
		const upper = ch.toUpperCase();
		const mapped = upper === 'I' || upper === 'L' ? '1' : upper === 'O' ? '0' : upper;
		if (!CROCKFORD_ALPHABET.includes(mapped)) {
			return {
				valid: false,
				normalized: '',
				error: 'Remove invalid characters from the pairing code.'
			};
		}
		if (normalized.length >= 8) {
			return {
				valid: false,
				normalized: '',
				error: 'Enter an 8-character pairing code.'
			};
		}
		normalized += mapped;
	}
	if (normalized.length !== 8) {
		return {
			valid: false,
			normalized: '',
			error: 'Enter an 8-character pairing code.'
		};
	}
	return { valid: true, normalized, error: null };
}

export function validateRelayOrigin(raw: string): ValidationResult {
	const trimmed = raw.trim().replace(/\/+$/, '');
	if (!trimmed) {
		return { valid: false, normalized: '', error: 'Enter a relay service URL.' };
	}
	let parsed: URL;
	try {
		parsed = new URL(trimmed);
	} catch {
		return { valid: false, normalized: '', error: 'Enter a valid https:// relay URL.' };
	}
	if (parsed.protocol !== 'https:') {
		return { valid: false, normalized: '', error: 'Relay URL must start with https://.' };
	}
	if (!parsed.hostname) {
		return { valid: false, normalized: '', error: 'Enter a valid https:// relay URL.' };
	}
	if (parsed.username || parsed.password) {
		return { valid: false, normalized: '', error: 'Relay URL must not include credentials.' };
	}
	if ((parsed.pathname && parsed.pathname !== '/') || parsed.search || parsed.hash) {
		return { valid: false, normalized: '', error: 'Relay URL must not include a path or query.' };
	}
	return { valid: true, normalized: trimmed, error: null };
}

export function formatRemoteRelayState(state: RemoteRelayState): string {
	switch (state) {
		case RemoteRelayState.DISABLED:
			return 'Disabled';
		case RemoteRelayState.UNPAIRED:
			return 'Not paired';
		case RemoteRelayState.CONNECTING:
			return 'Connecting';
		case RemoteRelayState.CONNECTED:
			return 'Connected';
		case RemoteRelayState.BACKING_OFF:
			return 'Retrying';
		case RemoteRelayState.STOPPED_SUBSCRIPTION_INACTIVE:
			return 'Account inactive';
		case RemoteRelayState.REVOKED:
			return 'Revoked';
		case RemoteRelayState.ERROR:
			return 'Error';
		default:
			return 'Unknown';
	}
}

export class RemoteRelayControlClient {
	constructor(private readonly send: Send) {}

	async getSettings(): Promise<RemoteRelaySettings> {
		const result = await this.request({ case: 'getRemoteRelaySettings', value: {} });
		if (result.case !== 'settings') throw new Error(invalidResponseMessage);
		return result.value;
	}

	async updateSettings(input: {
		expectedRevision: bigint;
		enabled: boolean;
		serviceOrigin?: string;
		keepaliveSecs?: number;
	}): Promise<RemoteRelaySettings> {
		const result = await this.request({
			case: 'updateRemoteRelaySettings',
			value: {
				expectedRevision: input.expectedRevision,
				enabled: input.enabled,
				serviceOrigin: input.serviceOrigin,
				keepaliveSecs: input.keepaliveSecs
			}
		});
		if (result.case !== 'settings') throw new Error(invalidResponseMessage);
		return result.value;
	}

	async getStatus(): Promise<RemoteRelayStatus> {
		const result = await this.request({ case: 'getRemoteRelayStatus', value: {} });
		if (result.case !== 'status') throw new Error(invalidResponseMessage);
		return result.value;
	}

	async redeemPairingCode(code: string, serviceOrigin?: string): Promise<RemoteRelayPairingResult> {
		const codeCheck = validatePairingCode(code);
		if (!codeCheck.valid) {
			throw new Error(codeCheck.error ?? 'Enter a valid pairing code.');
		}
		let normalizedOrigin: string | undefined;
		if (serviceOrigin !== undefined && serviceOrigin.trim() !== '') {
			const originCheck = validateRelayOrigin(serviceOrigin);
			if (!originCheck.valid) {
				throw new Error(originCheck.error ?? 'Enter a valid https:// relay URL.');
			}
			normalizedOrigin = originCheck.normalized;
		}
		const result = await this.request({
			case: 'redeemPairingCode',
			value: {
				code: formatPairingCode(codeCheck.normalized),
				serviceOrigin: normalizedOrigin
			}
		});
		if (result.case !== 'pairing') throw new Error(invalidResponseMessage);
		return result.value;
	}

	async unpair(): Promise<boolean> {
		const result = await this.request({ case: 'unpairRemoteRelay', value: {} });
		if (result.case !== 'unpair') throw new Error(invalidResponseMessage);
		return result.value.unpaired;
	}

	private async request(action: MessageInitShape<typeof RemoteRelayCommandSchema>['action']) {
		const response = await this.send({
			case: 'remoteRelayCommand',
			value: create(RemoteRelayCommandSchema, { action })
		});
		if (response.case !== 'remoteRelayResult' || !response.value.result.case) {
			throw new Error(invalidResponseMessage);
		}
		return response.value.result;
	}
}
