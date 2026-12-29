import { create } from '@bufbuild/protobuf';
import { describe, expect, it, vi } from 'vitest';
import {
	recoverRemoveCameraError,
	removeKnownCamera,
	replaceKnownCamera
} from './camera-inventory';
import { ConfigurationRequestError } from './configuration-error';
import {
	CameraInfoSchema,
	CameraUpdatedSchema,
	ConfigurationErrorCode,
	ServerCapabilitiesSchema,
	SourceSessionSchema,
	StoredMediaSourceCapabilitySchema
} from './proto/webrtc_pb';
import type { CameraSettings } from './types';

function makeCapabilities() {
	return create(ServerCapabilitiesSchema, {
		cameras: [
			create(CameraInfoSchema, {
				sourceId: 'front-door',
				displayName: 'Front Door',
				ip: '192.0.2.10'
			}),
			create(CameraInfoSchema, {
				sourceId: 'driveway',
				displayName: 'Driveway',
				ip: '192.0.2.11'
			})
		],
		sourceSessions: [
			create(SourceSessionSchema, { sourceId: 'front-door' }),
			create(SourceSessionSchema, { sourceId: 'driveway' })
		],
		storedMediaSources: [
			create(StoredMediaSourceCapabilitySchema, { sourceId: 'front-door' }),
			create(StoredMediaSourceCapabilitySchema, { sourceId: 'driveway' })
		]
	});
}

describe('camera-inventory', () => {
	it('recovers from ConfigurationRequestError by refreshing settings and preserving revision fallback', async () => {
		const refreshed = [{ id: 'driveway', ip: '192.0.2.11' }] as unknown as CameraSettings[];
		const conflict = new ConfigurationRequestError('Revision mismatch.', {
			code: ConfigurationErrorCode.CONFLICT,
			currentRevision: 'rev-9',
			issues: []
		});

		const recovered = await recoverRemoveCameraError(
			conflict,
			vi.fn(async () => refreshed),
			'rev-fallback'
		);
		expect(recovered).toEqual({
			message:
				'Revision mismatch. (current revision rev-9) Latest configuration loaded — review and confirm removal again.',
			refreshedSettings: refreshed,
			conflictRevision: 'rev-9'
		});

		const noRevisionConflict = new ConfigurationRequestError('Validation failed.', {
			code: ConfigurationErrorCode.VALIDATION_FAILED,
			currentRevision: '',
			issues: []
		});
		const failedRefresh = await recoverRemoveCameraError(
			noRevisionConflict,
			vi.fn(async () => {
				throw new Error('offline');
			}),
			'rev-fallback'
		);
		expect(failedRefresh.refreshedSettings).toBeNull();
		expect(failedRefresh.conflictRevision).toBe('rev-fallback');

		const withoutCallback = await recoverRemoveCameraError(noRevisionConflict, undefined);
		expect(withoutCallback.refreshedSettings).toBeNull();
		expect(withoutCallback.conflictRevision).toBeUndefined();

		await expect(
			recoverRemoveCameraError(new Error('permission denied'), undefined)
		).resolves.toEqual({
			message: 'permission denied',
			refreshedSettings: null
		});
		await expect(recoverRemoveCameraError('unexpected', undefined)).resolves.toEqual({
			message: 'Camera could not be removed.',
			refreshedSettings: null
		});
	});

	it('replaces a known camera immutably and rejects null, empty, mismatched, or unknown updates', () => {
		const capabilities = makeCapabilities();
		const renamed = create(CameraInfoSchema, {
			sourceId: 'driveway',
			displayName: 'Driveway South',
			ip: '192.0.2.11'
		});
		const updated = replaceKnownCamera(
			capabilities,
			create(CameraUpdatedSchema, { sourceId: 'driveway', camera: renamed })
		);

		expect(updated).not.toBeNull();
		expect(updated?.cameras.map((cam) => [cam.sourceId, cam.displayName])).toEqual([
			['front-door', 'Front Door'],
			['driveway', 'Driveway South']
		]);
		expect(capabilities.cameras[1]!.displayName).toBe('Driveway');

		expect(
			replaceKnownCamera(
				null,
				create(CameraUpdatedSchema, { sourceId: 'driveway', camera: renamed })
			)
		).toBeNull();
		expect(
			replaceKnownCamera(
				capabilities,
				create(CameraUpdatedSchema, { sourceId: '', camera: renamed })
			)
		).toBeNull();
		expect(
			replaceKnownCamera(
				capabilities,
				create(CameraUpdatedSchema, { sourceId: 'front-door', camera: renamed })
			)
		).toBeNull();
		expect(
			replaceKnownCamera(
				capabilities,
				create(CameraUpdatedSchema, {
					sourceId: 'unknown',
					camera: create(CameraInfoSchema, { sourceId: 'unknown' })
				})
			)
		).toBeNull();
	});

	it('removes a camera by IP or sourceId, drops its sessions, and preserves storedMediaSources', () => {
		const capabilities = makeCapabilities();

		const byIp = removeKnownCamera(capabilities, '192.0.2.10');
		expect(byIp?.cameras.map((cam) => cam.sourceId)).toEqual(['driveway']);
		expect(byIp?.sourceSessions.map((session) => session.sourceId)).toEqual(['driveway']);
		expect(byIp?.storedMediaSources.map((source) => source.sourceId)).toEqual([
			'front-door',
			'driveway'
		]);

		const byId = removeKnownCamera(capabilities, 'driveway');
		expect(byId?.cameras.map((cam) => cam.sourceId)).toEqual(['front-door']);
		expect(byId?.sourceSessions.map((session) => session.sourceId)).toEqual(['front-door']);
		expect(byId?.storedMediaSources).toHaveLength(2);

		expect(removeKnownCamera(capabilities, '192.0.2.99')).toBe(capabilities);
		expect(removeKnownCamera(null, '192.0.2.10')).toBeNull();
		expect(removeKnownCamera(capabilities, '')).toBeNull();
	});
});
