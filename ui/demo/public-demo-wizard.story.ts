import type { PublicDemoCamera } from '../src/lib/public-demo-cameras';
import {
	DEFAULT_AZURE_SPEECH_VOICE,
	type DemoEditorialCut,
	type StoryScenarioMetadata
} from '../src/lib/storybook/demo';

export const MIN_REACHABLE_PUBLIC_DEMO_CAMERAS = 2;

export type PublicDemoReachabilitySample = {
	readonly camera: PublicDemoCamera;
	readonly ok: boolean;
	readonly elapsedMs: number;
	readonly attempts: number;
	readonly detail: string;
};

export type PublicDemoModeDecision =
	| {
			readonly mode: 'live-public-streams';
			readonly reachableCameras: readonly PublicDemoCamera[];
			readonly unreachableCameras: readonly PublicDemoCamera[];
			readonly reason: string;
	  }
	| {
			readonly mode: 'offline-fallback';
			readonly reachableCameras: readonly PublicDemoCamera[];
			readonly unreachableCameras: readonly PublicDemoCamera[];
			readonly reason: string;
	  };

export function parseOfflineFallbackFlag(
	argv: readonly string[],
	environment: Readonly<Record<string, string | undefined>>
): boolean {
	if (argv.includes('--offline-fallback')) return true;
	const raw = environment.KEEPPEEK_DEMO_OFFLINE_FALLBACK?.trim().toLowerCase();
	return raw === '1' || raw === 'true' || raw === 'yes';
}

export function evaluatePublicDemoReachability(
	results: readonly PublicDemoReachabilitySample[],
	options: {
		readonly offlineFallbackAllowed: boolean;
		readonly forceOfflineFallback?: boolean;
		readonly minimumReachable?: number;
	}
): PublicDemoModeDecision {
	const minimumReachable = options.minimumReachable ?? MIN_REACHABLE_PUBLIC_DEMO_CAMERAS;
	if (!Number.isInteger(minimumReachable) || minimumReachable < 1) {
		throw new Error('minimumReachable must be a positive integer');
	}
	const reachableCameras = results.filter((entry) => entry.ok).map((entry) => entry.camera);
	const unreachableCameras = results.filter((entry) => !entry.ok).map((entry) => entry.camera);

	if (options.forceOfflineFallback) {
		return {
			mode: 'offline-fallback',
			reachableCameras,
			unreachableCameras,
			reason: 'Offline fallback was requested explicitly.'
		};
	}

	if (reachableCameras.length >= minimumReachable) {
		return {
			mode: 'live-public-streams',
			reachableCameras,
			unreachableCameras,
			reason: `${reachableCameras.length} of ${results.length} public demo RTSP streams passed reachability checks.`
		};
	}

	if (options.offlineFallbackAllowed) {
		return {
			mode: 'offline-fallback',
			reachableCameras,
			unreachableCameras,
			reason: `Only ${reachableCameras.length} of ${results.length} public demo RTSP streams were reachable (minimum ${minimumReachable}); falling back to the local deterministic RTSP mirror.`
		};
	}

	throw new Error(
		`Public demo reachability check found ${reachableCameras.length} of ${results.length} live streams (need at least ${minimumReachable}). Pass --offline-fallback or set KEEPPEEK_DEMO_OFFLINE_FALLBACK=1 to record against the local RTSP mirror.`
	);
}

// External internet RTSP feeds can throttle or drop transiently while other demo feeds stay live.
export function isTransientPublicCameraConsoleError(
	message: string,
	mode: PublicDemoModeDecision['mode'],
	publicCameraIps: ReadonlySet<string>
): boolean {
	if (mode !== 'live-public-streams') return false;
	const match =
		/Unable to configure shared live view Error: Camera ([^\s]+) has no live source session\./.exec(
			message
		);
	return match !== null && publicCameraIps.has(match[1]);
}

const publicDemoWizardScript = [
	'[[beat:open-wizard]] Want to test KeepPeek right now before touching your own cameras? Open the Add Camera wizard — you get both full local setup and a one-click live demo pack.',
	'[[beat:tour-local-wizard]] For your own gear, KeepPeek can scan your subnet, match models against its built-in camera database, or take any RTSP URL directly — and it always verifies live video and keyframes before writing your config.',
	'[[beat:scroll-public-demos]] Or scroll straight to Free public demo cameras. Pick any of these verified H.264 streams around the world — Slovakia, San Diego, South Africa, France, and Wowza Cloud — and click Add. KeepPeek configures all five in seconds.',
	'[[beat:open-live-wall]] Switch to the Dashboard and watch the live wall come alive over direct WebRTC. Click any tile to inspect real-time stream stats, zoom in, or test layouts — all with zero hardware setup.',
	'[[beat:closing-wall]] When you are ready for your real cameras, remove the demo feeds in a click and point the same wizard at your local network.'
].join(' ');

const publicDemoWizardCuts: readonly DemoEditorialCut[] = [
	{ startMs: 0, endMs: 14_000, transition: 'cut' },
	{ startMs: 14_000, endMs: 36_000, transition: 'cut' },
	{ startMs: 36_000, endMs: 58_000, transition: 'cut' },
	{
		startMs: 58_000,
		endMs: 76_000,
		transition: 'xfade',
		transitionDurationMs: 180,
		audioLeadInMs: 220
	},
	{ startMs: 76_000, endMs: 85_000, transition: 'cut' }
] as const;

export const publicDemoWizardStory = {
	storyId: 'demos-camera-wizard--public-demo-streams',
	paper: {
		fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
		tokenHash: 'cf3b1cd7',
		boardId: '1VG-0',
		frameId: '1VQ-0',
		scenarioId: 'cameras.desktop.add-wizard'
	},
	demo: {
		assetId: 'cameras.desktop.public-demo-wizard',
		title: 'Try KeepPeek in 60 seconds: public RTSP streams and camera wizard',
		purpose:
			'Walk through the production /cameras/new wizard for LAN discovery, CCTV Database model search, manual RTSP verification, and 1-click Free public demo cameras lighting up the live WebRTC Dashboard.',
		narration: {
			provider: 'azure-speech',
			voice: DEFAULT_AZURE_SPEECH_VOICE,
			speed: 1,
			script: publicDemoWizardScript
		},
		durationMs: 85_000,
		viewport: { width: 1_280, height: 720 },
		posterAtMs: 64_000,
		introCard: {
			title: 'Try KeepPeek in 60 Seconds',
			subtitle: 'CAMERA WIZARD · FREE PUBLIC RTSP STREAMS',
			durationMs: 1_400
		},
		outroCard: {
			title: 'Zero Hardware Required',
			subtitle: 'Add free public demos in one click, then switch to your local cameras anytime',
			durationMs: 1_800
		},
		cuts: publicDemoWizardCuts,
		captions: [
			{
				atMs: 0,
				endMs: 14_000,
				text: 'Open the Add Camera wizard for local setup or a one-click live demo pack.'
			},
			{
				atMs: 14_000,
				endMs: 36_000,
				text: 'Scan your subnet, search the embedded CCTV Database, or enter any RTSP URL.'
			},
			{
				atMs: 36_000,
				endMs: 58_000,
				text: 'Scroll to Free public demo cameras and add verified global H.264 RTSP feeds.'
			},
			{
				atMs: 58_000,
				endMs: 76_000,
				text: 'Watch the Dashboard live wall stream over direct WebRTC and inspect live stats.'
			},
			{
				atMs: 76_000,
				endMs: 85_000,
				text: 'Remove demo feeds in one click when you are ready to connect your own cameras.'
			}
		],
		actions: [
			{
				kind: 'lower-third',
				atMs: 500,
				beat: 'open-wizard',
				badge: 'ADD CAMERA WIZARD',
				headline: 'Local LAN setup + 1-click live public RTSP demos',
				durationMs: 4_500
			},
			{
				kind: 'click',
				atMs: 3_500,
				beat: 'open-wizard',
				offsetMs: 2_500,
				selector: 'a[href="/cameras/new"]'
			},
			{
				kind: 'focus-camera',
				atMs: 14_000,
				beat: 'tour-local-wizard',
				selector: '#discover-camera',
				scale: 1.35,
				durationMs: 520
			},
			{
				kind: 'focus-camera',
				atMs: 22_000,
				beat: 'tour-local-wizard',
				offsetMs: 7_500,
				selector: '#manual-camera',
				scale: 1.35,
				durationMs: 520
			},
			{
				kind: 'type',
				atMs: 25_000,
				beat: 'tour-local-wizard',
				offsetMs: 10_000,
				selector: 'input[placeholder="Search catalog"]',
				value: 'Reolink',
				charDelayMs: 55
			},
			{
				kind: 'focus-camera',
				atMs: 35_000,
				beat: 'scroll-public-demos',
				offsetMs: -600,
				scale: 1,
				durationMs: 420
			},
			{
				kind: 'scroll',
				atMs: 36_000,
				beat: 'scroll-public-demos',
				selector: '#free-demo-cameras',
				behavior: 'smooth'
			},
			{
				kind: 'focus-camera',
				atMs: 37_200,
				beat: 'scroll-public-demos',
				offsetMs: 900,
				selector: '#free-demo-cameras',
				scale: 1.45,
				durationMs: 520
			},
			{
				kind: 'lower-third',
				atMs: 38_000,
				beat: 'scroll-public-demos',
				offsetMs: 1_400,
				badge: 'FREE PUBLIC DEMO CAMERAS',
				headline: 'Strbske Pleso · UC San Diego · Western Cape · Vaison-La-Romaine · Wowza',
				durationMs: 6_500
			},
			{
				kind: 'click',
				atMs: 48_000,
				beat: 'scroll-public-demos',
				offsetMs: 11_000,
				selector: '#free-demo-cameras button.bg-primary'
			},
			{
				kind: 'focus-camera',
				atMs: 57_500,
				beat: 'open-live-wall',
				offsetMs: -400,
				scale: 1,
				durationMs: 420
			},
			{
				kind: 'lower-third',
				atMs: 58_500,
				beat: 'open-live-wall',
				offsetMs: 400,
				badge: 'DIRECT WEBRTC LIVE WALL',
				headline: 'Real-time H.264 streams & live telemetry with zero hardware setup',
				durationMs: 5_500
			},
			{
				kind: 'click',
				atMs: 66_000,
				beat: 'open-live-wall',
				offsetMs: 8_000,
				selector: '[data-camera-id] button[data-peek-camera-label] >> nth=0'
			},
			{
				kind: 'focus-camera',
				atMs: 76_000,
				beat: 'closing-wall',
				scale: 1,
				durationMs: 520
			}
		],
		completionSignal: {
			selector: '[data-peek-camera]',
			state: 'visible'
		}
	}
} as const satisfies StoryScenarioMetadata;
