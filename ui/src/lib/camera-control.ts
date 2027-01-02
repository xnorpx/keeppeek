import type { CameraListItem, PrivacySchedulePatch } from './types';

export type CameraControlPresentation = {
	showPtz: boolean;
	commandAvailable: boolean;
	reason: string | null;
};

type HardwareSleepCandidate = Pick<CameraListItem, 'manufacturer' | 'model' | 'capabilities'>;

export function supportsHardwareSleep(camera: HardwareSleepCandidate | null | undefined): boolean {
	if (camera?.capabilities?.imaging !== true) return false;
	const manufacturer = (camera.manufacturer ?? '').toLowerCase();
	const model = (camera.model ?? '').toLowerCase();
	return (
		manufacturer.includes('tp-link') || manufacturer.includes('tapo') || model.includes('tapo')
	);
}

export function canToggleHardwareSleep(
	camera: HardwareSleepCandidate | null | undefined,
	privacyActive: boolean
): boolean {
	return supportsHardwareSleep(camera) || privacyActive;
}

export function hardwareSleepPrivacyPatch(sleep: boolean): PrivacySchedulePatch {
	if (!sleep) {
		return { operation: 'clear' };
	}
	return {
		operation: 'set',
		value: {
			enabled: true,
			timezone: 'UTC',
			windows: [
				{ weekdays: [1, 2, 3, 4, 5, 6, 7], start: '00:00', end: '12:00' },
				{ weekdays: [1, 2, 3, 4, 5, 6, 7], start: '12:00', end: '00:00' }
			],
			temporary_override: null,
			keep_camera_connected: false
		}
	};
}

export function presentCameraControl(
	camera: CameraListItem,
	commandTransportAvailable: boolean
): CameraControlPresentation {
	if (camera.capabilities?.ptz !== true) {
		return { showPtz: false, commandAvailable: false, reason: null };
	}
	if (!commandTransportAvailable) {
		return {
			showPtz: true,
			commandAvailable: false,
			reason: 'PTZ reported · browser control transport unavailable'
		};
	}
	return { showPtz: true, commandAvailable: true, reason: null };
}
