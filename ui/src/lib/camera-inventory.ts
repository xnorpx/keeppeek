import { ConfigurationRequestError } from './configuration-error';
import type { CameraUpdated, ServerCapabilities } from './proto/webrtc_pb';
import type { CameraSettings } from './types';

export type RemoveCameraErrorOutcome = {
	message: string;
	refreshedSettings: CameraSettings[] | null;
	conflictRevision?: string;
};

export async function recoverRemoveCameraError(
	cause: unknown,
	getCameraSettings: (() => Promise<CameraSettings[]>) | undefined,
	fallbackRevision?: string
): Promise<RemoveCameraErrorOutcome> {
	if (cause instanceof ConfigurationRequestError) {
		const refreshedSettings =
			typeof getCameraSettings === 'function' ? await getCameraSettings().catch(() => null) : null;
		return {
			message: `${cause.message} Latest configuration loaded — review and confirm removal again.`,
			refreshedSettings,
			conflictRevision: cause.currentRevision || fallbackRevision
		};
	}
	return {
		message: cause instanceof Error ? cause.message : 'Camera could not be removed.',
		refreshedSettings: null
	};
}

export function replaceKnownCamera(
	capabilities: ServerCapabilities | null,
	update: CameraUpdated
): ServerCapabilities | null {
	if (!capabilities || !update.sourceId || update.camera?.sourceId !== update.sourceId) return null;
	const index = capabilities.cameras.findIndex((camera) => camera.sourceId === update.sourceId);
	if (index === -1) return null;
	return { ...capabilities, cameras: capabilities.cameras.with(index, update.camera) };
}

export function removeKnownCamera(
	capabilities: ServerCapabilities | null,
	ip: string
): ServerCapabilities | null {
	if (!capabilities || !ip) return null;
	const removedIds = new Set(
		capabilities.cameras
			.filter((camera) => camera.ip === ip || camera.sourceId === ip)
			.map((camera) => camera.sourceId)
	);
	if (removedIds.size === 0) return capabilities;
	// Preserve storedMediaSources because removing a camera keeps recorded media on disk.
	return {
		...capabilities,
		cameras: capabilities.cameras.filter((camera) => camera.ip !== ip && camera.sourceId !== ip),
		sourceSessions: capabilities.sourceSessions.filter(
			(session) => !removedIds.has(session.sourceId)
		)
	};
}
