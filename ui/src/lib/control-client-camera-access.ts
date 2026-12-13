import { create } from '@bufbuild/protobuf';
import type { CameraAccessSettings } from './access';
import {
	CameraAccessCommandSchema,
	GetCameraAccessSchema,
	UpdateCameraAccessSchema,
	type CameraAccessResult,
	type Ok,
	type Request
} from './proto/webrtc_pb';

export const cameraAccessCapability = 'keeppeek.camera-access.v1';
const encoder = new TextEncoder();
type SendRequest = (command: Request['command']) => Promise<Ok['result']>;

export class CameraAccessControlClient {
	constructor(private readonly sendRequest: SendRequest) {}

	async get(credentialId: string): Promise<CameraAccessSettings> {
		validateIdentity(credentialId);
		return this.dispatch(
			credentialId,
			create(CameraAccessCommandSchema, {
				action: { case: 'get', value: create(GetCameraAccessSchema, { credentialId }) }
			})
		);
	}

	async save(settings: CameraAccessSettings): Promise<CameraAccessSettings> {
		validateIdentity(settings.credentialId);
		parsePolicy(settings.allCameras, settings.groupIds, settings.cameraIds);
		if (settings.revision <= 0n) throw new Error('Camera access revision is required.');
		return this.dispatch(
			settings.credentialId,
			create(CameraAccessCommandSchema, {
				action: {
					case: 'update',
					value: create(UpdateCameraAccessSchema, {
						credentialId: settings.credentialId,
						expectedRevision: settings.revision,
						allCameras: settings.allCameras,
						groupIds: [...settings.groupIds],
						cameraIds: [...settings.cameraIds]
					})
				}
			})
		);
	}

	private async dispatch(
		credentialId: string,
		command: ReturnType<typeof create<typeof CameraAccessCommandSchema>>
	): Promise<CameraAccessSettings> {
		const result = await this.sendRequest({ case: 'cameraAccessCommand', value: command });
		if (result.case !== 'cameraAccessResult') {
			throw new Error('Server returned an unexpected camera access response.');
		}
		return parseResult(credentialId, result.value);
	}
}

function parseResult(credentialId: string, value: CameraAccessResult): CameraAccessSettings {
	if (value.credentialId !== credentialId || value.revision <= 0n) {
		throw new Error('Server returned unexpected camera access metadata.');
	}
	const policy = parsePolicy(value.allCameras, value.groupIds, value.cameraIds);
	return {
		credentialId,
		...policy,
		availableGroupIds: parseIds(value.availableGroupIds),
		revision: value.revision
	};
}

function validateIdentity(value: string): void {
	if (!/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(value)) {
		throw new Error('Credential identity is invalid.');
	}
}

function parsePolicy(allCameras: unknown, groupValues: unknown, cameraValues: unknown) {
	const groupIds = parseIds(groupValues);
	const cameraIds = parseIds(cameraValues);
	if (
		typeof allCameras !== 'boolean' ||
		(allCameras && (groupIds.length !== 0 || cameraIds.length !== 0))
	) {
		throw new Error('Camera access policy is invalid.');
	}
	return { allCameras, groupIds, cameraIds };
}

function parseIds(values: unknown): string[] {
	if (!Array.isArray(values) || values.length > 128 || new Set(values).size !== values.length) {
		throw new Error('User access IDs are invalid.');
	}
	return values.map((id) => {
		if (
			typeof id !== 'string' ||
			!id.trim() ||
			encoder.encode(id).length > 256 ||
			Array.from(id).some((character) => {
				const code = character.charCodeAt(0);
				return code <= 31 || (code >= 127 && code <= 159);
			})
		)
			throw new Error('User access IDs are invalid.');
		return id;
	});
}
