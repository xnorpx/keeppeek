import { DEFAULT_AZURE_SPEECH_VOICE, type StoryScenarioMetadata } from '../src/lib/storybook/demo';

export const nineCameraLiveStory = {
	storyId: 'demos-camera-fleet--add-nine-manual-streams',
	paper: {
		fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
		tokenHash: 'cf3b1cd7',
		boardId: 'MX-0',
		frameId: 'N7-0',
		scenarioId: 'peek.desktop.live-wall'
	},
	demo: {
		title: 'Nine-camera live wall',
		purpose:
			'Prove nine independently paced RTSP cameras render together through the production WebRTC wall.',
		narration: {
			provider: 'azure-speech',
			voice: DEFAULT_AZURE_SPEECH_VOICE,
			script:
				"Here are nine independent RTSP cameras already online and healthy in the fleet. [[beat:open-peek]] Switch to Peek, and all nine feeds join one shared WebRTC session at the same time—no plugins, no transcoding, and no sluggish snapshot polling. Every tile decodes live H.264 frames straight from its own camera stream. [[beat:open-diagnostics]] Click any camera badge to inspect real-time WebRTC diagnostics, confirming direct frame delivery and bitrate on the spot. [[beat:close-diagnostics]] Close the overlay, and you're right back on a clean nine-camera wall."
		},
		durationMs: 45_000,
		viewport: { width: 1280, height: 720 },
		posterAtMs: 22_000,
		captions: [
			{ atMs: 0, text: 'Nine independent RTSP cameras are online in the fleet.' },
			{ atMs: 5_000, text: 'All nine feeds join one shared WebRTC live wall.' },
			{ atMs: 20_000, text: 'Every tile decodes live H.264 frames with zero transcoding.' },
			{ atMs: 30_000, text: 'Inspect live WebRTC diagnostics right on the camera tile.' }
		],
		actions: [
			{ kind: 'click', atMs: 5_000, beat: 'open-peek', selector: 'a[aria-label="Peek"]' },
			{
				kind: 'click',
				atMs: 30_000,
				beat: 'open-diagnostics',
				selector: '[data-camera-id="192.0.2.101"] button[data-peek-camera-label]'
			},
			{
				kind: 'click',
				atMs: 38_000,
				beat: 'close-diagnostics',
				selector: '[data-camera-id="192.0.2.101"] button[data-peek-camera-label]'
			}
		],
		completionSignal: {
			selector: '[data-peek-camera="192.0.2.109"]',
			state: 'visible'
		}
	}
} as const satisfies StoryScenarioMetadata;
