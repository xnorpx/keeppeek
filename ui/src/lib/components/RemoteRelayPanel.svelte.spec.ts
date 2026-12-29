import { create } from '@bufbuild/protobuf';
import { describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import RemoteRelayPanel from './RemoteRelayPanel.svelte';
import {
	RemoteRelayPairingResultSchema,
	RemoteRelaySettingsSchema,
	RemoteRelayState,
	RemoteRelayStatusSchema
} from '$lib/proto/webrtc_pb';
import type { RemoteRelayControlClient } from '$lib/control-client-remote-relay';

function makeController(paired: boolean) {
	const settings = create(RemoteRelaySettingsSchema, {
		revision: 1n,
		enabled: paired,
		serviceOrigin: paired ? 'https://signal.example.com' : '',
		keepaliveSecs: 35,
		nvrId: paired ? 'nvr-abc' : '',
		paired,
		staticIceServerCount: 0
	});
	const status = create(RemoteRelayStatusSchema, {
		state: paired ? RemoteRelayState.CONNECTED : RemoteRelayState.UNPAIRED,
		paired,
		nvrId: paired ? 'nvr-abc' : '',
		activeSessions: paired ? 1 : 0,
		maxSessions: 32,
		lastError: '',
		reconnectAttempts: 0,
		publicKeyEd25519: 'pub'
	});
	const redeemPairingCode = vi.fn().mockResolvedValue(
		create(RemoteRelayPairingResultSchema, {
			nvrId: 'nvr-abc',
			signalingUrl: 'wss://signal.example.com/api/v1/signal/nvr',
			publicKeyEd25519: 'pub'
		})
	);
	const unpair = vi.fn().mockResolvedValue(true);
	const controller = {
		getSettings: vi.fn().mockResolvedValue(settings),
		getStatus: vi.fn().mockResolvedValue(status),
		updateSettings: vi.fn(),
		redeemPairingCode,
		unpair
	} as unknown as RemoteRelayControlClient;
	return { controller, redeemPairingCode, unpair };
}

describe('RemoteRelayPanel', () => {
	it('submits a pairing code when unpaired', async () => {
		const { controller, redeemPairingCode } = makeController(false);
		render(RemoteRelayPanel, { controller });

		await page.getByLabelText('Relay service URL').fill('https://signal.example.com');
		await page.getByLabelText('Pairing code').fill('ABCD-1234');
		await page.getByRole('button', { name: 'Pair recorder' }).click();

		await expect.element(page.getByRole('status')).toHaveTextContent('Paired recorder nvr-abc.');
		expect(redeemPairingCode).toHaveBeenCalledWith('ABCD-1234', 'https://signal.example.com');
	});

	it('requires confirmation before unpairing', async () => {
		const { controller, unpair } = makeController(true);
		render(RemoteRelayPanel, { controller });

		await page.getByRole('button', { name: 'Unpair relay' }).click();
		expect(unpair).not.toHaveBeenCalled();

		await page.getByRole('button', { name: 'Confirm unpair' }).click();
		await expect
			.element(page.getByRole('status'))
			.toHaveTextContent('Remote relay disconnected and unpaired.');
		expect(unpair).toHaveBeenCalledTimes(1);
	});
});
