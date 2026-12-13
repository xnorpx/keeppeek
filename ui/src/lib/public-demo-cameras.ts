import type { CameraSettingsUpdate } from './types';

export interface PublicDemoCamera {
	readonly name: string;
	readonly ip: string;
	readonly rtspUrl: string;
	readonly location: string;
}

export interface AddPublicDemoCamerasProgress {
	readonly completed: number;
	readonly total: number;
	readonly currentName: string;
}

export interface AddPublicDemoCamerasResult {
	readonly added: string[];
	readonly skipped: string[];
	readonly failed: Array<{ readonly name: string; readonly error: string }>;
}

/**
 * Verified public unauthenticated H.264 RTSP demo streams on distinct IPs.
 * External internet streams may occasionally go offline or throttle clients.
 */
export const PUBLIC_DEMO_CAMERAS: readonly PublicDemoCamera[] = [
	{
		name: 'Strbske Pleso',
		ip: '195.3.171.158',
		rtspUrl: 'rtsp://stream.strba.sk:1935/strba/VYHLAD_JAZERO.stream',
		location: 'Slovakia'
	},
	{
		name: 'UC San Diego',
		ip: '132.239.12.145',
		rtspUrl: 'rtsp://132.239.12.145/axis-media/media.amp',
		location: 'USA'
	},
	{
		name: 'Western Cape',
		ip: '196.21.92.82',
		rtspUrl: 'rtsp://196.21.92.82/axis-media/media.amp',
		location: 'South Africa'
	},
	{
		name: 'Vaison-La-Romaine',
		ip: '176.139.87.16',
		rtspUrl: 'rtsp://176.139.87.16/axis-media/media.amp',
		location: 'France'
	},
	{
		name: 'Wowza Demo',
		ip: '77.113.226.235',
		rtspUrl: 'rtsp://9627b0bf2a7b.entrypoint.cloud.wowza.com:1935/app-p5260J38/66abe4b9_stream1',
		location: 'Cloud'
	}
] as const;

export function publicDemoCameraUpdate(camera: PublicDemoCamera): CameraSettingsUpdate {
	return {
		display_name: camera.name,
		username: 'guest',
		password: 'guest',
		onvif_port: null,
		http_port: null,
		main_rtsp_url: camera.rtspUrl,
		// Populate sub_rtsp_url too so live wall grid tiles (which default to sub) admit every demo camera.
		sub_rtsp_url: camera.rtspUrl,
		uid: null,
		backend: 'retina',
		transport: 'tcp',
		record_generic_motion_events: false,
		recording_mode: 'event-only',
		event_recording_duration_secs: 30
	};
}

export async function addPublicDemoCameras(
	existingIps: ReadonlySet<string>,
	saveCamera: (ip: string, update: CameraSettingsUpdate) => Promise<unknown>,
	onProgress?: (progress: AddPublicDemoCamerasProgress) => void,
	cameras: readonly PublicDemoCamera[] = PUBLIC_DEMO_CAMERAS
): Promise<AddPublicDemoCamerasResult> {
	const added: string[] = [];
	const skipped: string[] = [];
	const failed: Array<{ readonly name: string; readonly error: string }> = [];
	const total = cameras.length;

	for (let index = 0; index < total; index += 1) {
		const camera = cameras[index];
		if (!camera) continue;
		onProgress?.({ completed: index, total, currentName: camera.name });
		if (existingIps.has(camera.ip)) {
			skipped.push(camera.name);
			continue;
		}
		try {
			await saveCamera(camera.ip, publicDemoCameraUpdate(camera));
			added.push(camera.name);
		} catch (cause) {
			failed.push({
				name: camera.name,
				error: cause instanceof Error ? cause.message : 'Unable to save camera'
			});
		}
	}

	onProgress?.({ completed: total, total, currentName: '' });
	return { added, skipped, failed };
}

export function formatPublicDemoSummary(result: AddPublicDemoCamerasResult): string {
	const parts: string[] = [];
	if (result.added.length > 0) {
		parts.push(
			`Added ${result.added.length} free demo camera${result.added.length === 1 ? '' : 's'}`
		);
	}
	if (result.skipped.length > 0) {
		parts.push(`${result.skipped.length} already configured`);
	}
	if (result.failed.length > 0) {
		parts.push(`${result.failed.length} failed`);
	}
	if (parts.length === 0) return 'No demo cameras were added.';
	return `${parts.join(' · ')}.`;
}
