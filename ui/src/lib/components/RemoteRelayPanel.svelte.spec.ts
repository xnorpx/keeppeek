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
	it('prefills the default relay URL, formats pairing codes, and submits when valid', async () => {
		const { controller, redeemPairingCode } = makeController(false);
		render(RemoteRelayPanel, { controller });

		const originInput = page.getByLabelText('Relay service URL');
		await expect.element(originInput).toHaveValue('https://keeppeek.app');
		await originInput.fill('https://signal.example.com');

		const submit = page.getByRole('button', { name: 'Pair recorder' });
		await expect.element(submit).toBeDisabled();

		const codeInput = page.getByLabelText('Pairing code');
		await codeInput.fill('abcd 1234');
		await expect.element(codeInput).toHaveValue('ABCD-1234');
		await expect.element(submit).toBeEnabled();

		await submit.click();

		await expect.element(page.getByRole('status')).toHaveTextContent('Paired recorder nvr-abc.');
		expect(redeemPairingCode).toHaveBeenCalledWith('ABCD1234', 'https://signal.example.com');
	});

	it('shows status errors, toggles pause, saves advanced settings, and confirms unpair', async () => {
		const { controller, unpair } = makeController(true);
		vi.mocked(controller.getStatus).mockResolvedValue(
			create(RemoteRelayStatusSchema, {
				state: RemoteRelayState.ERROR,
				paired: true,
				nvrId: 'nvr-abc',
				activeSessions: 1,
				maxSessions: 32,
				lastError: 'relay timeout',
				reconnectAttempts: 2,
				publicKeyEd25519: 'pubkey-abcdefghijklmnopqrstuvwxyz'
			})
		);
		vi.mocked(controller.updateSettings).mockResolvedValue(
			create(RemoteRelaySettingsSchema, {
				revision: 2n,
				enabled: false,
				serviceOrigin: 'https://signal.example.com',
				keepaliveSecs: 40,
				nvrId: 'nvr-abc',
				paired: true,
				staticIceServerCount: 0
			})
		);
		render(RemoteRelayPanel, { controller });

		await expect.element(page.getByRole('alert')).toHaveTextContent('Last error: relay timeout');

		await page.getByRole('button', { name: 'Pause relay' }).click();
		expect(controller.updateSettings).toHaveBeenCalledWith({
			expectedRevision: 1n,
			enabled: false
		});

		await page.getByText('Advanced settings').click();
		await page.getByLabelText('Keepalive interval (seconds)').fill('40');
		await page.getByRole('button', { name: 'Save advanced settings' }).click();
		expect(controller.updateSettings).toHaveBeenLastCalledWith({
			expectedRevision: 1n,
			enabled: true,
			serviceOrigin: 'https://signal.example.com',
			keepaliveSecs: 40
		});

		await page.getByRole('button', { name: 'Unpair relay' }).click();
		expect(unpair).not.toHaveBeenCalled();

		await page.getByRole('button', { name: 'Confirm unpair' }).click();
		await expect
			.element(page.getByRole('status'))
			.toHaveTextContent('Remote relay disconnected and unpaired.');
		expect(unpair).toHaveBeenCalledTimes(1);
	});

	it('shows a retry button when the initial load fails', async () => {
		const { controller } = makeController(false);
		vi.mocked(controller.getSettings).mockRejectedValueOnce(new Error('network down'));
		render(RemoteRelayPanel, { controller });

		await expect.element(page.getByRole('alert')).toHaveTextContent('network down');
		await page.getByRole('button', { name: 'Retry' }).click();

		await expect.element(page.getByLabelText('Pairing code')).toBeVisible();
	});
});
