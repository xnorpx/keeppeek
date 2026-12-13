import {
	DEFAULT_AZURE_SPEECH_VOICE,
	type DemoEditorialCut,
	type StoryScenarioMetadata
} from '../src/lib/storybook/demo';

export const PYTHON_AI_INFOGRAPHICS = [
	{
		id: 'recording-vs-ai-isolation',
		relativePath: 'book/src/images/external-analysis/01-recording-vs-ai-isolation.png',
		badge: 'ZERO RECORDING IMPACT',
		headline: '+0 ms added to recording or live WebRTC delivery',
		holdMs: 3_600
	},
	{
		id: 'ai-latency-waterfall',
		relativePath: 'book/src/images/external-analysis/02-ai-latency-waterfall.png',
		badge: 'BOUNDED LATENCY WATERFALL',
		headline: 'Sub-stream keyframes + bounded drop-oldest queues',
		holdMs: 3_600
	}
] as const;

export const PYTHON_AI_LICENSING_CALLOUTS = {
	exampleDirectory: 'examples/object_detection_service/',
	exampleLicense: 'AGPL-3.0-only',
	yoloUpstreamLicense: 'AGPL-3.0 / Enterprise',
	publicApiDirectory: 'api/',
	publicApiLicense: 'MIT',
	lowerThirdBadge:
		'EXAMPLE CODE (AGPL-3.0-ONLY) · YOLO (UPSTREAM AGPL / ENTERPRISE) · PUBLIC API (MIT)',
	closingBadge: 'examples/object_detection_service (AGPL-3.0-only) · api/ (MIT)'
} as const;

export const PYTHON_AI_DISPLAY_COMMAND =
	'python object_detection_service.py --stream sub --model yolo11n.pt --ptz-mode mimic';

export type PythonDetectorLaunchSpec = {
	readonly detector: 'fake' | 'ultralytics';
	readonly model: string;
	readonly ptzMode: 'mimic';
	readonly args: readonly string[];
	readonly displayCommand: string;
};

export function resolvePythonDetectorLaunchSpec(options: {
	readonly serverUrl: string;
	readonly sourceId: string;
	readonly environment: Readonly<Record<string, string | undefined>>;
	readonly supportsPtzModeFlag: boolean;
}): PythonDetectorLaunchSpec {
	if (!options.serverUrl.trim()) {
		throw new Error('serverUrl must not be empty');
	}
	if (!options.sourceId.trim()) {
		throw new Error('sourceId must not be empty');
	}
	const explicitModel = options.environment.KEEPPEEK_E2E_MODEL?.trim();
	const detector: 'fake' | 'ultralytics' = explicitModel ? 'ultralytics' : 'fake';
	const model = explicitModel || 'yolo11n.pt';

	const args = [
		'object_detection_service.py',
		'--url',
		options.serverUrl,
		'--source-id',
		options.sourceId,
		'--stream',
		'sub',
		'--detector',
		detector,
		'--model',
		model,
		'--cooldown-seconds',
		'2',
		'--inference-fps',
		'1'
	];
	if (options.supportsPtzModeFlag) {
		args.push('--ptz-mode', 'mimic');
	}

	return {
		detector,
		model,
		ptzMode: 'mimic',
		args,
		displayCommand: PYTHON_AI_DISPLAY_COMMAND
	};
}

const pythonAiDetectionScript = [
	'KeepPeek does not force one AI framework or GPU stack into your recorder.',
	'[[beat:highlight-api]] Instead, it forwards encoded H.264 and H.265 streams over an open, MIT-licensed WebRTC API — so you can plug in whatever detector you want.',
	'[[beat:run-detector]] Here is our simple Python reference example in examples/object_detection_service — just reference example code to show how the wire contract works, not a production detector. The example itself is licensed under AGPL-3.0-only, and Ultralytics YOLO carries its own upstream AGPL-3.0 or Enterprise license, so check those terms — or build your own service against KeepPeek’s MIT-licensed public API under whatever license fits you.',
	'[[beat:log-published]] Launching with stream sub, model yolo11n.pt, and ptz-mode mimic subscribes to the sub-stream, decodes keyframes locally, publishes person and vehicle events back, and can even mimic or drive PTZ movement over the exact same WebRTC control channel — always bounded and explicitly stopped.',
	'[[beat:open-events]] Switch to Events and those detections show up immediately with canonical thumbnails, confidence scores, and exact bounding boxes.',
	'[[beat:open-detail]] Click any detection to inspect the frame and evidence metadata,',
	'[[beat:open-in-keep]] or jump straight into Keep to watch the full recorded clip before and after that exact UTC moment.',
	'[[beat:stop-detector]] Best of all, your AI work never slows down recording — if you stop your detector with Control-C, swap models, or move inference to another box, KeepPeek never drops a single frame.',
	'[[beat:show-infographics]] Recording stays completely isolated at zero milliseconds of overhead, while bounded drop-oldest queues keep alert latency predictable. Use the Python reference example to see the protocol in action, then plug in any detector stack you choose.'
].join(' ');

const pythonAiDetectionCuts: readonly DemoEditorialCut[] = [
	{ startMs: 0, endMs: 16_000, transition: 'cut' },
	{ startMs: 16_000, endMs: 44_000, transition: 'cut' },
	{
		startMs: 44_000,
		endMs: 68_000,
		transition: 'xfade',
		transitionDurationMs: 180,
		audioLeadInMs: 220
	},
	{ startMs: 68_000, endMs: 82_000, transition: 'cut' },
	{ startMs: 82_000, endMs: 92_000, transition: 'xfade', transitionDurationMs: 200 }
] as const;

export const pythonAiDetectionStory = {
	storyId: 'demos-external-analysis--python-ai-detection',
	paper: {
		fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
		tokenHash: 'cf3b1cd7',
		boardId: '1GP-0',
		frameId: '1GZ-0',
		scenarioId: 'events.desktop.browse'
	},
	demo: {
		assetId: 'events.desktop.python-ai-detection',
		title: 'Plug in your own AI: simple Python detection service and WebRTC PTZ',
		purpose:
			'Demonstrate KeepPeek’s external AI protocol boundary with the AGPL-3.0-only Python reference example, upstream Ultralytics YOLO AGPL-3.0 / Enterprise notice, MIT-licensed public API, bounded ptz_mimic control pulses, /events bounding-box review into /keep, and zero recording impact when the detector stops.',
		narration: {
			provider: 'azure-speech',
			voice: DEFAULT_AZURE_SPEECH_VOICE,
			speed: 1,
			script: pythonAiDetectionScript
		},
		durationMs: 92_000,
		viewport: { width: 1_280, height: 720 },
		posterAtMs: 52_000,
		introCard: {
			title: 'Plug In Your Own AI',
			subtitle: 'MIT PUBLIC API · REFERENCE PYTHON EXAMPLE · ZERO RECORDING IMPACT',
			durationMs: 1_500
		},
		outroCard: {
			title: 'Modular AI, Isolated Recording',
			subtitle: 'examples/object_detection_service (AGPL-3.0-only) · api/ (MIT)',
			durationMs: 2_000
		},
		cuts: pythonAiDetectionCuts,
		captions: [
			{
				atMs: 0,
				endMs: 16_000,
				text: 'KeepPeek forwards encoded H.264/H.265 streams over its MIT-licensed WebRTC API.'
			},
			{
				atMs: 16_000,
				endMs: 32_000,
				text: 'Reference example code is AGPL-3.0-only; Ultralytics YOLO carries upstream AGPL-3.0 / Enterprise terms; api/ is MIT.'
			},
			{
				atMs: 32_000,
				endMs: 44_000,
				text: 'Subscribes to sub-stream, publishes person/vehicle events, and emits bounded ptz_mimic pulses.'
			},
			{
				atMs: 44_000,
				endMs: 58_000,
				text: 'Open /events to inspect canonical thumbnails, confidence scores, and bounding boxes.'
			},
			{
				atMs: 58_000,
				endMs: 68_000,
				text: 'Click Open at this moment to jump straight into Keep at that exact UTC timestamp.'
			},
			{
				atMs: 68_000,
				endMs: 82_000,
				text: 'Stop the Python service with Ctrl+C — KeepPeek recording and live video never drop a frame.'
			},
			{
				atMs: 82_000,
				endMs: 92_000,
				text: '+0 ms recording impact and bounded drop-oldest queues. Build with any detector stack over MIT api/.'
			}
		],
		actions: [
			{
				kind: 'lower-third',
				atMs: 4_000,
				beat: 'highlight-api',
				badge: 'MIT PUBLIC WEBRTC API',
				headline: 'Encoded H.264/H.265 media forwarding · zero in-core AI lock-in',
				durationMs: 6_000
			},
			{
				kind: 'focus-camera',
				atMs: 16_000,
				beat: 'run-detector',
				selector: '[data-python-ai-terminal]',
				scale: 1.4,
				durationMs: 520
			},
			{
				kind: 'lower-third',
				atMs: 16_400,
				beat: 'run-detector',
				offsetMs: 400,
				badge: PYTHON_AI_LICENSING_CALLOUTS.lowerThirdBadge,
				durationMs: 11_000
			},
			{
				kind: 'lower-third',
				atMs: 31_000,
				beat: 'log-published',
				badge: 'LIVE WEBRTC DETECTIONS + PTZ MIMIC',
				headline: 'Sub-stream keyframes · person/vehicle events · bounded ptz_mimic stop',
				durationMs: 7_500
			},
			{
				kind: 'focus-camera',
				atMs: 43_400,
				beat: 'open-events',
				offsetMs: -600,
				scale: 1,
				durationMs: 420
			},
			{
				kind: 'click',
				atMs: 50_000,
				beat: 'open-detail',
				selector: '[data-event-card] >> nth=0'
			},
			{
				kind: 'focus-camera',
				atMs: 51_200,
				beat: 'open-detail',
				offsetMs: 1_200,
				selector: '[data-event-detail]',
				scale: 1.32,
				durationMs: 480
			},
			{
				kind: 'click',
				atMs: 59_000,
				beat: 'open-in-keep',
				selector: '[data-event-detail] a:has-text("Open at this moment")'
			},
			{
				kind: 'lower-third',
				atMs: 68_500,
				beat: 'stop-detector',
				badge: 'FAULT ISOLATION PROOF',
				headline: 'Ctrl+C stops Python AI · KeepPeek recording drops 0 frames',
				durationMs: 7_000
			},
			{
				kind: 'lower-third',
				atMs: 82_000,
				beat: 'show-infographics',
				badge: PYTHON_AI_LICENSING_CALLOUTS.closingBadge,
				headline: '+0 ms recording impact · bounded latency waterfall',
				durationMs: 8_500
			}
		],
		completionSignal: {
			selector: '[data-isolation-proof="ready"]',
			state: 'visible'
		}
	}
} as const satisfies StoryScenarioMetadata;
