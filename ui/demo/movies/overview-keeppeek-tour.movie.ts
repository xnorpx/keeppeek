import {
	DEFAULT_AZURE_SPEECH_VOICE,
	type DemoEditorialCut,
	type StoryScenarioMetadata
} from '../../src/lib/storybook/demo';

export type FlagshipSceneSpec = {
	readonly id: string;
	readonly label: string;
	readonly sourceAssetId: string;
	readonly beat: string;
	readonly startMs: number;
	readonly endMs: number;
	readonly transition: 'cut' | 'xfade';
	readonly transitionDurationMs?: number;
	readonly audioLeadInMs?: number;
	readonly lowerThird?: {
		readonly badge: string;
		readonly headline?: string;
	};
};

export type FlagshipSlateSpec = {
	readonly badge: string;
	readonly title: string;
	readonly subtitle: string;
	readonly footer?: string;
	readonly badges?: readonly string[];
	readonly durationMs: number;
	readonly transition?: 'cut' | 'xfade';
	readonly transitionDurationMs?: number;
};

export type FlagshipMovieSpec = {
	readonly assetId: string;
	readonly kind: 'multi-scene' | 'real-server';
	readonly metadata: StoryScenarioMetadata;
	readonly targetRuntimeMs: number;
	readonly narrationDelayMs: number;
	readonly introSlate: FlagshipSlateSpec;
	readonly outroSlate: FlagshipSlateSpec;
	readonly scenes: readonly FlagshipSceneSpec[];
};

const overviewTourScript = [
	"Most camera software burns your CPU re-encoding video you already paid for — or locks your footage behind someone else's cloud.",
	'[[beat:title-resolve]] Meet KeepPeek. It is a compact, local-first network video recorder written in Rust.',
	'[[beat:cut-live-wall]] Nine live cameras, one shared WebRTC session, zero video transcoding — writing standard MP4 files straight to your own disk.',
	'[[beat:zoom-diagnostics]] Hover any tile to inspect real-time H.264 passthrough diagnostics with zero cloud lock-in.',
	'[[beat:cut-wizard]] Getting started takes seconds. KeepPeek discovers Reolink, Tapo, Hikvision, Dahua, and ONVIF cameras automatically — or lets you drop in free public RTSP streams in one click to try it right now, even without a camera on your desk.',
	'[[beat:cut-viewer-zoom]] Click any camera for full-screen WebRTC playback, smooth browser-side digital zoom up to eight-x, and two-way talk — without ever nudging your physical PTZ.',
	'[[beat:cut-keep-timeline]] Need to see what just happened? Jump straight into Keep. Scrub a full day on one honest UTC timeline, step frame by frame, and export a tamper-evident MP4 with a verified SHA-256 checksum in seconds.',
	'[[beat:cut-guest-share]] Need to send a clip to a neighbor or insurer? Issue a one-time, expiring guest link. They watch just that clip in an isolated browser page — no account, no access to your system.',
	'[[beat:cut-ecosystem]] And KeepPeek plays nicely with everything you already run. Embed live WebRTC straight into Home Assistant, export cameras natively to Apple HomeKit, plug in your own AI detector over the MIT-licensed API, or connect an AI assistant through MCP.',
	'[[beat:outro-slate]] One compact native binary on Linux, macOS, Windows, or Docker. Fast, private, and completely yours. Try KeepPeek today.'
].join(' ');

export const overviewKeepPeekTourScenes: readonly FlagshipSceneSpec[] = [
	{
		id: 'live-wall-burst',
		label: 'Nine-camera live WebRTC wall burst',
		sourceAssetId: 'peek.desktop.live-wall',
		beat: 'cut-live-wall',
		startMs: 6_000,
		endMs: 14_000,
		transition: 'cut',
		lowerThird: {
			badge: 'DIRECT WEBRTC',
			headline: '9 live feeds · 0% transcoding'
		}
	},
	{
		id: 'live-wall-diagnostics',
		label: 'Live WebRTC H.264 passthrough diagnostics',
		sourceAssetId: 'peek.desktop.live-wall',
		beat: 'zoom-diagnostics',
		startMs: 29_500,
		endMs: 37_500,
		transition: 'cut',
		lowerThird: {
			badge: 'ZERO RE-ENCODE',
			headline: 'Standard MP4 files straight to local disk'
		}
	},
	{
		id: 'setup-public-demo-wizard',
		label: 'Camera wizard and free public demo streams',
		sourceAssetId: 'cameras.desktop.public-demo-wizard',
		beat: 'cut-wizard',
		startMs: 36_000,
		endMs: 51_000,
		transition: 'xfade',
		transitionDurationMs: 200,
		audioLeadInMs: 250,
		lowerThird: {
			badge: '60-SECOND SETUP',
			headline: 'LAN discovery, CCTV Database & free public RTSP streams'
		}
	},
	{
		id: 'viewer-digital-zoom',
		label: 'Instant Viewer and 8x browser-side digital zoom',
		sourceAssetId: 'viewer.desktop.digital-zoom',
		beat: 'cut-viewer-zoom',
		startMs: 0,
		endMs: 15_000,
		transition: 'xfade',
		transitionDurationMs: 180,
		lowerThird: {
			badge: '8X DIGITAL ZOOM',
			headline: 'Instant WebRTC playback without nudging physical PTZ'
		}
	},
	{
		id: 'keep-timeline-export',
		label: 'Keep UTC timeline, frame step, and SHA-256 export',
		sourceAssetId: 'keep.desktop.timeline-export',
		beat: 'cut-keep-timeline',
		startMs: 0,
		endMs: 18_000,
		transition: 'cut',
		lowerThird: {
			badge: 'KEEP TIMELINE',
			headline: 'Exact frame stepping & SHA-256 verified MP4 exports'
		}
	},
	{
		id: 'guest-review-share',
		label: 'One-time expiring guest review link on /share',
		sourceAssetId: 'share.desktop.guest-review',
		beat: 'cut-guest-share',
		startMs: 5_500,
		endMs: 17_500,
		transition: 'xfade',
		transitionDurationMs: 180,
		audioLeadInMs: 200,
		lowerThird: {
			badge: 'ISOLATED /SHARE',
			headline: 'One-time guest links — no account or system access'
		}
	},
	{
		id: 'ecosystem-home-assistant',
		label: 'Home Assistant direct WebRTC Lovelace card',
		sourceAssetId: 'home-assistant.desktop.card',
		beat: 'cut-ecosystem',
		startMs: 12_000,
		endMs: 17_500,
		transition: 'xfade',
		transitionDurationMs: 180,
		lowerThird: {
			badge: 'HOME ASSISTANT',
			headline: 'Direct browser WebRTC Lovelace card'
		}
	},
	{
		id: 'ecosystem-homekit',
		label: 'Pure-Rust Apple HomeKit QR export',
		sourceAssetId: 'integrations.desktop.homekit',
		beat: 'cut-ecosystem',
		startMs: 2_000,
		endMs: 7_500,
		transition: 'xfade',
		transitionDurationMs: 180,
		lowerThird: {
			badge: 'APPLE HOMEKIT',
			headline: 'Pure Rust HAP & Opus · zero FFmpeg'
		}
	},
	{
		id: 'ecosystem-python-ai',
		label: 'External Python AI detections over the MIT API',
		sourceAssetId: 'events.desktop.python-ai-detection',
		beat: 'cut-ecosystem',
		startMs: 44_000,
		endMs: 48_000,
		transition: 'xfade',
		transitionDurationMs: 180,
		lowerThird: {
			badge: 'MIT PUBLIC API',
			headline: 'Plug in external AI with 0 ms recording impact'
		}
	},
	{
		id: 'ecosystem-mcp',
		label: 'AI assistant diagnostics over MCP',
		sourceAssetId: 'integrations.desktop.mcp',
		beat: 'cut-ecosystem',
		startMs: 2_000,
		endMs: 6_000,
		transition: 'xfade',
		transitionDurationMs: 180,
		lowerThird: {
			badge: 'MCP SERVER',
			headline: 'Audited AI assistant triage & configuration previews'
		}
	}
] as const;

const overviewTourCuts: readonly DemoEditorialCut[] = [
	{ startMs: 0, endMs: 8_000, transition: 'cut' },
	{ startMs: 8_000, endMs: 24_000, transition: 'cut' },
	{
		startMs: 24_000,
		endMs: 39_000,
		transition: 'xfade',
		transitionDurationMs: 200,
		audioLeadInMs: 250
	},
	{ startMs: 39_000, endMs: 54_000, transition: 'xfade', transitionDurationMs: 180 },
	{ startMs: 54_000, endMs: 72_000, transition: 'cut' },
	{
		startMs: 72_000,
		endMs: 84_000,
		transition: 'xfade',
		transitionDurationMs: 180,
		audioLeadInMs: 200
	},
	{ startMs: 84_000, endMs: 101_400, transition: 'xfade', transitionDurationMs: 180 },
	{ startMs: 101_400, endMs: 110_000, transition: 'xfade', transitionDurationMs: 200 }
] as const;

export const overviewKeepPeekTourStory = {
	storyId: 'demos-flagship--keeppeek-tour',
	paper: {
		fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
		tokenHash: 'cf3b1cd7',
		boardId: 'MX-0',
		frameId: 'N7-0',
		scenarioId: 'peek.desktop.live-wall'
	},
	demo: {
		assetId: 'overview.desktop.keeppeek-tour',
		title: 'KeepPeek — Own Your Cameras',
		purpose:
			'Deliver KeepPeek’s flagship 110-second product pitch and real-speed tour covering zero-transcode MP4 recording, a 9-camera WebRTC live wall, 1-click free public demo cameras, 8x digital zoom, Keep UTC timeline and SHA-256 exports, isolated /share guest links, Home Assistant, Apple HomeKit, external AI over the MIT API, and MCP.',
		narration: {
			provider: 'azure-speech',
			voice: DEFAULT_AZURE_SPEECH_VOICE,
			speed: 1,
			script: overviewTourScript
		},
		durationMs: 110_000,
		viewport: { width: 1_920, height: 1_080 },
		posterAtMs: 10_500,
		introCard: {
			title: 'KeepPeek — Own Your Cameras',
			subtitle: 'LOCAL-FIRST · ZERO RE-ENCODE · RUST',
			durationMs: 8_000
		},
		outroCard: {
			title: 'Run KeepPeek locally in 60 seconds',
			subtitle: 'github.com/xnorpx/keeppeek · Linux · Docker · macOS · Windows',
			durationMs: 8_600
		},
		cuts: overviewTourCuts,
		captions: [
			{
				atMs: 0,
				endMs: 8_000,
				text: 'KeepPeek is a compact, local-first network video recorder written in Rust.'
			},
			{
				atMs: 8_000,
				endMs: 16_000,
				text: 'Nine live cameras, one shared WebRTC session, zero video transcoding.'
			},
			{
				atMs: 16_000,
				endMs: 24_000,
				text: 'Standard MP4 files straight to your own disk with live H.264 passthrough stats.'
			},
			{
				atMs: 24_000,
				endMs: 39_000,
				text: 'Discover local cameras automatically or drop in free public RTSP streams in one click.'
			},
			{
				atMs: 39_000,
				endMs: 54_000,
				text: 'Full-screen WebRTC playback, 8x browser-side digital zoom, and two-way talk.'
			},
			{
				atMs: 54_000,
				endMs: 72_000,
				text: 'Scrub one UTC timeline in Keep, step exact frames, and export SHA-256 verified MP4 clips.'
			},
			{
				atMs: 72_000,
				endMs: 84_000,
				text: 'Issue one-time, expiring guest links for isolated clip review on /share.'
			},
			{
				atMs: 84_000,
				endMs: 101_400,
				text: 'Home Assistant WebRTC, pure-Rust Apple HomeKit, external AI over the MIT API, and MCP.'
			},
			{
				atMs: 101_400,
				endMs: 110_000,
				text: 'One compact native binary on Linux, macOS, Windows, or Docker. github.com/xnorpx/keeppeek'
			}
		],
		actions: [
			{
				kind: 'lower-third',
				atMs: 3_200,
				beat: 'title-resolve',
				badge: 'LOCAL-FIRST · RUST',
				headline: 'Zero video re-encoding · Standard MP4 recording',
				durationMs: 4_200
			},
			{
				kind: 'lower-third',
				atMs: 8_000,
				beat: 'cut-live-wall',
				badge: 'DIRECT WEBRTC',
				headline: '9 live feeds on one shared session',
				durationMs: 5_000
			},
			{
				kind: 'focus-camera',
				atMs: 16_000,
				beat: 'zoom-diagnostics',
				selector: '[data-web-rtc-diagnostics]',
				scale: 1.45,
				durationMs: 480
			},
			{
				kind: 'lower-third',
				atMs: 24_000,
				beat: 'cut-wizard',
				badge: '60-SECOND SETUP',
				headline: 'Auto-discovery, CCTV Database & free public RTSP demos',
				durationMs: 4_800
			},
			{
				kind: 'lower-third',
				atMs: 39_000,
				beat: 'cut-viewer-zoom',
				badge: '8X DIGITAL ZOOM',
				headline: 'Instant Viewer playback without moving physical PTZ',
				durationMs: 4_800
			},
			{
				kind: 'lower-third',
				atMs: 54_000,
				beat: 'cut-keep-timeline',
				badge: 'KEEP TIMELINE',
				headline: 'Exact UTC scrubbing, frame step & SHA-256 exports',
				durationMs: 5_000
			},
			{
				kind: 'lower-third',
				atMs: 72_000,
				beat: 'cut-guest-share',
				badge: 'ISOLATED /SHARE',
				headline: 'Expiring one-time guest clip review',
				durationMs: 4_800
			},
			{
				kind: 'lower-third',
				atMs: 84_000,
				beat: 'cut-ecosystem',
				badge: 'OPEN ECOSYSTEM',
				headline: 'Home Assistant · Apple HomeKit · MIT AI API · MCP',
				durationMs: 6_000
			},
			{
				kind: 'wait-beat',
				atMs: 101_400,
				beat: 'outro-slate'
			}
		],
		completionSignal: {
			selector: '[data-flagship-outro="overview.desktop.keeppeek-tour"]',
			state: 'visible'
		}
	}
} as const satisfies StoryScenarioMetadata;

export const overviewKeepPeekTourMovie: FlagshipMovieSpec = {
	assetId: 'overview.desktop.keeppeek-tour',
	kind: 'multi-scene',
	metadata: overviewKeepPeekTourStory,
	targetRuntimeMs: 110_000,
	// Voice begins over the opening logo reveal so the cut to the 9-camera wall hits right on the beat.
	narrationDelayMs: 400,
	introSlate: {
		badge: 'LOCAL-FIRST · ZERO RE-ENCODE · RUST',
		title: 'KeepPeek — Own Your Cameras',
		subtitle: 'Direct WebRTC live walls and standard MP4 recording on your own hardware.',
		badges: ['0% TRANSCODING', 'SHARED WEBRTC', 'STANDARD MP4'],
		durationMs: 8_000,
		transition: 'cut'
	},
	outroSlate: {
		badge: 'OPEN SOURCE · AGPL-3.0 SERVER · MIT PUBLIC API',
		title: 'Run KeepPeek locally in 60 seconds.',
		subtitle: 'github.com/xnorpx/keeppeek',
		footer: 'Try five built-in free public demo cameras with zero hardware setup.',
		badges: ['LINUX', 'DOCKER', 'MACOS', 'WINDOWS'],
		durationMs: 8_600,
		transition: 'xfade',
		transitionDurationMs: 200
	},
	scenes: overviewKeepPeekTourScenes
};
