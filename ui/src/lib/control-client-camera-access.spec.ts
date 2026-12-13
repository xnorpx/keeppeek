import { create, type MessageInitShape } from '@bufbuild/protobuf';
import { describe, expect, it, vi } from 'vitest';
import { CameraAccessControlClient } from './control-client-camera-access';
import { CameraAccessResultSchema, type Ok, type Request } from './proto/webrtc_pb';

const credentialId = '11111111-1111-4111-8111-111111111111';

function response(
	overrides: Partial<MessageInitShape<typeof CameraAccessResultSchema>>,
	revision = 4n
): Ok['result'] {
	return {
		case: 'cameraAccessResult',
		value: create(CameraAccessResultSchema, {
			credentialId,
			revision,
			allCameras: true,
			groupIds: [],
			cameraIds: [],
			availableGroupIds: [],
			...overrides
		})
	};
}

describe('Camera access control client', () => {
	it('reads default-everything access and saves a per-user combination of groups and cameras', async () => {
		const sent: Request['command'][] = [];
		const values = [
			response({
				allCameras: true,
				groupIds: [],
				cameraIds: [],
				availableGroupIds: ['outdoor', 'indoor']
			}),
			response(
				{
					allCameras: false,
					groupIds: ['outdoor'],
					cameraIds: ['192.0.2.10'],
					availableGroupIds: ['outdoor', 'indoor']
				},
				5n
			)
		];
		const client = new CameraAccessControlClient(async (command) => {
			sent.push(command);
			return values.shift()!;
		});
		const settings = await client.get(credentialId);
		expect(settings.allCameras).toBe(true);
		expect(settings.availableGroupIds).toEqual(['outdoor', 'indoor']);
		const saved = await client.save({
			...settings,
			allCameras: false,
			groupIds: ['outdoor'],
			cameraIds: ['192.0.2.10']
		});
		expect(saved.groupIds).toEqual(['outdoor']);
		const command = sent[1];
		if (command.case !== 'cameraAccessCommand' || command.value.action.case !== 'update')
			throw new Error('Expected a user-access update');
		expect(command.value.action.value).toMatchObject({
			credentialId,
			expectedRevision: 4n,
			allCameras: false,
			groupIds: ['outdoor'],
			cameraIds: ['192.0.2.10']
		});
	});

	it('reads an empty grant set and saves explicit cameras with the credential revision', async () => {
		const sent: Request['command'][] = [];
		const responses = [
			response({ allCameras: false, cameraIds: [] }),
			response({ allCameras: false, cameraIds: ['192.0.2.10'] }, 5n)
		];
		const client = new CameraAccessControlClient(async (command) => {
			sent.push(command);
			return responses.shift()!;
		});
		const settings = await client.get(credentialId);
		expect(settings).toEqual({
			credentialId,
			allCameras: false,
			groupIds: [],
			availableGroupIds: [],
			cameraIds: [],
			revision: 4n
		});
		const saved = await client.save({ ...settings, cameraIds: ['192.0.2.10'] });
		expect(saved.revision).toBe(5n);
		expect(saved.cameraIds).toEqual(['192.0.2.10']);
		const command = sent[1];
		if (command.case !== 'cameraAccessCommand' || command.value.action.case !== 'update') {
			throw new Error('Expected a CameraAccess update');
		}
		expect(command.value.action.value).toMatchObject({
			credentialId,
			expectedRevision: 4n,
			allCameras: false,
			cameraIds: ['192.0.2.10']
		});
	});

	it.each<Partial<MessageInitShape<typeof CameraAccessResultSchema>>>([
		{ allCameras: true, cameraIds: ['192.0.2.10'] },
		{ allCameras: false, cameraIds: ['192.0.2.10', '192.0.2.10'] },
		{ allCameras: false, cameraIds: [''] },
		{ allCameras: false, cameraIds: ['bad\nidentity'] },
		{ allCameras: true, groupIds: ['outdoor'], cameraIds: [] },
		{ allCameras: false, groupIds: ['outdoor', 'outdoor'], cameraIds: [] },
		{ allCameras: false, groupIds: ['bad\nname'], cameraIds: [] },
		{ allCameras: false, cameraIds: Array.from({ length: 129 }, (_, index) => `camera-${index}`) }
	])('rejects invalid permission data without treating it as a grant', async (value) => {
		const client = new CameraAccessControlClient(async () => response(value));
		await expect(client.get(credentialId)).rejects.toThrow();
	});

	it('rejects a response for another credential', async () => {
		const client = new CameraAccessControlClient(async () =>
			response({ allCameras: true, cameraIds: [] })
		);
		await expect(client.get('22222222-2222-4222-8222-222222222222')).rejects.toThrow();
	});

	it('does not send invalid saves or discard a draft after a conflict', async () => {
		const send = vi.fn(async () => {
			throw new Error('camera access changed');
		});
		const client = new CameraAccessControlClient(send);
		const draft = {
			credentialId,
			allCameras: false,
			groupIds: [],
			availableGroupIds: [],
			cameraIds: ['192.0.2.10'],
			revision: 4n
		};
		await expect(client.save({ ...draft, allCameras: true })).rejects.toThrow();
		expect(send).not.toHaveBeenCalled();
		await expect(client.save(draft)).rejects.toThrow('camera access changed');
		expect(draft.cameraIds).toEqual(['192.0.2.10']);
		expect(draft.revision).toBe(4n);
	});
});
