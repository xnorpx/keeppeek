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

type Send = (command: Request['command'], timeoutMs?: number) => Promise<Ok['result']>;
const invalidResponseMessage = 'Server returned an invalid remote relay response.';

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
		const trimmed = code.trim();
		if (!trimmed) {
			throw new Error('Enter a pairing code.');
		}
		const result = await this.request({
			case: 'redeemPairingCode',
			value: {
				code: trimmed,
				serviceOrigin: serviceOrigin?.trim() || undefined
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
