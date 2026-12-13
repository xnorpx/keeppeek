import { create, type JsonObject } from '@bufbuild/protobuf';
import { describe, expect, it } from 'vitest';
import {
	HomeKitControlClient,
	homeKitQrDataUri,
	homekitCapability,
	homekitNamespace,
	isHomeKitRevisionConflict,
	type HomeKitConfigurationUpdate,
	type HomeKitIntegration,
	type HomeKitSetupReveal
} from './control-client-homekit';
import {
	StateEntrySchema,
	StateStoreErrorCode,
	StateStoreResultSchema,
	type Ok,
	type Request
} from './proto/webrtc_pb';
import { StateStoreRequestError } from './state-store-error';

const integration: HomeKitIntegration = {
	configuration: {
		enabled: true,
		bind: '0.0.0.0',
		port_start: 32_000,
		port_end: 32_063,
		profile: 'legacy',
		cameras: {
			'cam-front-uuid': {
				enabled: true,
				name: 'Front Door',
				port: 32_001,
				stream_preference: 'auto',
				audio_enabled: true,
				motion_enabled: true
			},
			'cam-yard-uuid': {
				enabled: false,
				name: null,
				port: null,
				stream_preference: 'sub',
				audio_enabled: false,
				motion_enabled: true
			}
		}
	},
	status: {
		enabled: true,
		mdns_healthy: true,
		mdns_error: null,
		cameras: [
			{
				profile_identity: 'cam-front-uuid',
				camera_id: 'cameras.front_door',
				camera_name: 'Front Door Camera',
				display_name: 'Front Door',
				enabled: true,
				state: 'running',
				bind_address: '192.168.1.50',
				port: 32_001,
				paired: true,
				pairing_count: 2,
				active_connections: 1,
				active_streams: 1,
				negotiated_profile: 'legacy',
				negotiated_codec: 'H.264',
				negotiated_resolution: '1920x1080@30',
				audio_active: true,
				transcoding: false,
				last_error: null
			},
			{
				profile_identity: 'cam-yard-uuid',
				camera_id: 'cameras.yard',
				camera_name: 'Back Yard',
				display_name: 'Back Yard',
				enabled: false,
				state: 'disabled',
				bind_address: '0.0.0.0',
				port: null,
				paired: false,
				pairing_count: 0,
				active_connections: 0,
				active_streams: 0,
				negotiated_profile: 'legacy',
				negotiated_codec: null,
				negotiated_resolution: null,
				audio_active: false,
				transcoding: false,
				last_error: null
			}
		]
	},
	configuration_revision: '4'
};

function stateResult(
	key: string,
	schema: string,
	value: JsonObject,
	revision = 4n,
	namespace: string = homekitNamespace
): NonNullable<Ok['result']> {
	return {
		case: 'stateStoreResult',
		value: create(StateStoreResultSchema, {
			result: {
				case: 'entry',
				value: create(StateEntrySchema, {
					namespace,
					key,
					schema,
					value,
					revision,
					ownerId: 'server'
				})
			}
		})
	};
}

describe('HomeKit control client', () => {
	it('gets, updates, reveals setup, and resets pairings over StateStore', async () => {
		const { configuration_revision: _revision, ...statePayload } = integration;
		const revealPayload: HomeKitSetupReveal = {
			profile_identity: 'cam-front-uuid',
			display_name: 'Front Door',
			setup_code: '482-19-307',
			setup_uri: 'X-HM://0023ISYWYABCD',
			qr_svg:
				'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10"/></svg>',
			paired: true
		};
		const resetStatePayload = {
			...statePayload,
			status: {
				...statePayload.status,
				cameras: statePayload.status.cameras.map((camera) =>
					camera.profile_identity === 'cam-front-uuid'
						? {
								...camera,
								paired: false,
								pairing_count: 0,
								active_connections: 0,
								active_streams: 0
							}
						: camera
				)
			}
		};
		const responses: NonNullable<Ok['result']>[] = [
			stateResult('configuration', 'keeppeek.homekit-configuration.v1', statePayload, 4n),
			stateResult('configuration', 'keeppeek.homekit-configuration.v1', statePayload, 5n),
			stateResult('reveal-setup', 'keeppeek.homekit-reveal-setup.v1', revealPayload, 5n),
			stateResult('reset-pairings', 'keeppeek.homekit-configuration.v1', resetStatePayload, 6n)
		];
		const sent: Request['command'][] = [];
		const client = new HomeKitControlClient(async (command) => {
			sent.push(command);
			return responses.shift()!;
		});

		expect(homekitCapability).toBe('keeppeek.homekit.v1');
		await expect(client.get()).resolves.toEqual(integration);

		const update: HomeKitConfigurationUpdate = {
			...integration.configuration,
			expected_configuration_revision: '4'
		};
		const saved = await client.update(update);
		expect(saved.configuration_revision).toBe('5');

		const revealed = await client.revealSetup(' cam-front-uuid ');
		expect(revealed).toEqual(revealPayload);

		const afterReset = await client.resetPairings('cam-front-uuid');
		expect(afterReset.configuration_revision).toBe('6');
		expect(afterReset.status.cameras[0]?.paired).toBe(false);
		expect(afterReset.status.cameras[0]?.pairing_count).toBe(0);

		expect(sent.map((command) => command.case)).toEqual([
			'stateStoreCommand',
			'stateStoreCommand',
			'stateStoreCommand',
			'stateStoreCommand'
		]);

		const updateCmd = sent[1];
		if (updateCmd.case !== 'stateStoreCommand' || updateCmd.value.action.case !== 'put') {
			throw new Error('expected HomeKit configuration put command');
		}
		expect(updateCmd.value.action.value).toMatchObject({
			namespace: 'keeppeek.integrations.homekit',
			key: 'configuration',
			schema: 'keeppeek.homekit-configuration.v1',
			expectedRevision: 4n
		});
		expect(updateCmd.value.action.value.value).not.toHaveProperty(
			'expected_configuration_revision'
		);

		const revealCmd = sent[2];
		if (revealCmd.case !== 'stateStoreCommand' || revealCmd.value.action.case !== 'put') {
			throw new Error('expected HomeKit reveal-setup put command');
		}
		expect(revealCmd.value.action.value).toMatchObject({
			namespace: 'keeppeek.integrations.homekit',
			key: 'reveal-setup',
			schema: 'keeppeek.homekit-reveal-setup.v1',
			value: { profile_identity: 'cam-front-uuid' }
		});

		const resetCmd = sent[3];
		if (resetCmd.case !== 'stateStoreCommand' || resetCmd.value.action.case !== 'put') {
			throw new Error('expected HomeKit reset-pairings put command');
		}
		expect(resetCmd.value.action.value).toMatchObject({
			namespace: 'keeppeek.integrations.homekit',
			key: 'reset-pairings',
			schema: 'keeppeek.homekit-reset-pairings.v1',
			value: { profile_identity: 'cam-front-uuid' }
		});
	});

	it('normalizes omitted optional fields from sparse server payloads', async () => {
		const sparsePayload: JsonObject = {
			configuration: {
				enabled: false,
				bind: '0.0.0.0',
				port_start: 32_000,
				port_end: 32_063,
				profile: 'legacy',
				cameras: {
					'cam-1': {
						enabled: false,
						stream_preference: 'auto',
						audio_enabled: true,
						motion_enabled: true
					}
				}
			},
			status: {
				enabled: false,
				mdns_healthy: true,
				cameras: []
			}
		};
		const client = new HomeKitControlClient(async () =>
			stateResult('configuration', 'keeppeek.homekit-configuration.v1', sparsePayload, 1n)
		);
		const loaded = await client.get();
		expect(loaded.configuration.cameras['cam-1']).toEqual({
			enabled: false,
			name: null,
			port: null,
			stream_preference: 'auto',
			audio_enabled: true,
			motion_enabled: true
		});
		expect(loaded.status.mdns_error).toBeNull();
	});

	it('rejects wrong namespace, invalid payloads, and blank profile identities', async () => {
		const wrongNamespaceClient = new HomeKitControlClient(async () =>
			stateResult('configuration', 'keeppeek.homekit-configuration.v1', {}, 1n, 'other.namespace')
		);
		await expect(wrongNamespaceClient.get()).rejects.toThrow('unexpected HomeKit state namespace');

		const badPayloadClient = new HomeKitControlClient(async () =>
			stateResult('configuration', 'keeppeek.homekit-configuration.v1', { broken: true }, 1n)
		);
		await expect(badPayloadClient.get()).rejects.toThrow('invalid HomeKit settings');
		await expect(badPayloadClient.revealSetup('   ')).rejects.toThrow(
			'Camera profile identity is required.'
		);
		await expect(badPayloadClient.resetPairings('')).rejects.toThrow(
			'Camera profile identity is required.'
		);
	});

	it('identifies revision conflicts and encodes safe QR SVG data URIs only', () => {
		const conflict = new StateStoreRequestError('stale write', {
			namespace: homekitNamespace,
			key: 'configuration',
			code: StateStoreErrorCode.CONFLICT,
			currentRevision: 9n
		});
		expect(isHomeKitRevisionConflict(conflict)).toBe(true);
		expect(isHomeKitRevisionConflict(new Error('HTTP 409 conflict'))).toBe(true);
		expect(isHomeKitRevisionConflict(new Error('network timeout'))).toBe(false);

		const validSvg =
			'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 21 21"><path d="M0 0h1v1H0z"/></svg>';
		expect(homeKitQrDataUri(validSvg)).toMatch(/^data:image\/svg\+xml;charset=utf-8,/);
		expect(homeKitQrDataUri('<svg><script>alert(1)</script></svg>')).toBeNull();
		expect(homeKitQrDataUri('<svg onload="alert(1)"></svg>')).toBeNull();
		expect(homeKitQrDataUri('<img src=x onerror=alert(1)>')).toBeNull();
	});
});
