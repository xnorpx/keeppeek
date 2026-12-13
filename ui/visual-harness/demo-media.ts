import backyardCyclistUrl from './assets/sample-frames/backyard-cyclist.jpg';
import drivewayCarUrl from './assets/sample-frames/driveway-car.jpg';
import frontDoorPersonUrl from './assets/sample-frames/front-door-person.jpg';
import hallwayEntryUrl from './assets/sample-frames/hallway-entry.jpg';
import sideGateEveningUrl from './assets/sample-frames/side-gate-evening.jpg';
import storefrontActivityUrl from './assets/sample-frames/storefront-activity.jpg';

export const DEMO_MEDIA_ATTRIBUTION =
	'Intel IoT DevKit sample-videos (CC-BY-4.0, commit 57978890822836f2b4743852f04f62fc511757e4)';

export const DEMO_MEDIA_FRAMES = {
	frontDoorPerson: frontDoorPersonUrl,
	drivewayCar: drivewayCarUrl,
	backyardCyclist: backyardCyclistUrl,
	storefrontActivity: storefrontActivityUrl,
	sideGateEvening: sideGateEveningUrl,
	hallwayEntry: hallwayEntryUrl
} as const;

export type DemoMediaKey = keyof typeof DEMO_MEDIA_FRAMES;

const CAMERA_FRAME_MAP: Record<string, string> = {
	'front-door': DEMO_MEDIA_FRAMES.frontDoorPerson,
	driveway: DEMO_MEDIA_FRAMES.drivewayCar,
	'back-yard': DEMO_MEDIA_FRAMES.backyardCyclist,
	'side-gate': DEMO_MEDIA_FRAMES.sideGateEvening,
	porch: DEMO_MEDIA_FRAMES.storefrontActivity,
	alley: DEMO_MEDIA_FRAMES.hallwayEntry,
	garage: DEMO_MEDIA_FRAMES.hallwayEntry,
	workshop: DEMO_MEDIA_FRAMES.storefrontActivity,
	'yard-ptz': DEMO_MEDIA_FRAMES.backyardCyclist,
	'192.0.2.20': DEMO_MEDIA_FRAMES.frontDoorPerson,
	'192.0.2.21': DEMO_MEDIA_FRAMES.drivewayCar,
	'192.0.2.22': DEMO_MEDIA_FRAMES.backyardCyclist
};

export function demoFrameForCamera(cameraId: string): string {
	return CAMERA_FRAME_MAP[cameraId] ?? DEMO_MEDIA_FRAMES.frontDoorPerson;
}

export function loadDemoFrameImage(url: string): Promise<HTMLImageElement | null> {
	if (typeof Image === 'undefined') return Promise.resolve(null);
	return new Promise((resolveImage) => {
		const image = new Image();
		image.decoding = 'async';
		image.onload = () => resolveImage(image);
		image.onerror = () => resolveImage(null);
		image.src = url;
	});
}

export function drawDemoFrameCover(
	context: CanvasRenderingContext2D,
	image: HTMLImageElement | null,
	width: number,
	height: number,
	fallbackColor = '#121a26'
): void {
	if (!image || image.naturalWidth <= 0 || image.naturalHeight <= 0) {
		context.fillStyle = fallbackColor;
		context.fillRect(0, 0, width, height);
		return;
	}
	const sourceAspect = image.naturalWidth / image.naturalHeight;
	const targetAspect = width / height;
	let drawWidth = width;
	let drawHeight = height;
	let offsetX = 0;
	let offsetY = 0;
	if (sourceAspect > targetAspect) {
		drawWidth = height * sourceAspect;
		offsetX = (width - drawWidth) / 2;
	} else {
		drawHeight = width / sourceAspect;
		offsetY = (height - drawHeight) / 2;
	}
	context.drawImage(image, offsetX, offsetY, drawWidth, drawHeight);
}
