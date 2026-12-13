import { DEFAULT_AZURE_SPEECH_VOICE, type StoryScenarioMetadata } from '../src/lib/storybook/demo';

export const cameraLifecycleStory = {
	storyId: 'demos-camera-lifecycle--add-verified-camera',
	paper: {
		fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
		tokenHash: 'cf3b1cd7',
		boardId: '1VG-0',
		frameId: '1VQ-0',
		scenarioId: 'cameras.desktop.add-wizard'
	},
	demo: {
		title: 'Add a verified camera',
		purpose:
			'Prove the add-camera wizard against a real KeepPeek server and a deterministic H.264 camera.',
		narration: {
			provider: 'azure-speech',
			voice: DEFAULT_AZURE_SPEECH_VOICE,
			script:
				'Start with an empty fleet and a local H.264 camera ready to connect. [[beat:open-wizard]] Open the wizard and enter its address and credentials. [[beat:connection-options]] Confirm the protocol, transport, and ports, [[beat:stream-urls]] then check both RTSP stream paths. [[beat:verify-streams]] Click Verify streams—KeepPeek proves real video and keyframes arrive before continuing. [[beat:name-camera]] Name your camera, [[beat:review-draft]] review the full draft, [[beat:save-camera]] and hit Save. KeepPeek writes the config and starts streaming right away.'
		},
		durationMs: 36_000,
		viewport: { width: 1280, height: 720 },
		posterAtMs: 32_500,
		captions: [
			{ atMs: 0, text: 'Start with an empty fleet and a local camera ready to connect.' },
			{ atMs: 2_000, text: 'Open the wizard and enter the camera address and credentials.' },
			{ atMs: 7_000, text: 'Confirm protocol, transport, and service ports.' },
			{ atMs: 15_000, text: 'Verify live decoded video and keyframes on both RTSP streams.' },
			{ atMs: 23_000, text: 'Name the camera and review the complete draft.' },
			{ atMs: 31_000, text: 'Save and start streaming immediately.' }
		],
		actions: [
			{
				kind: 'click',
				atMs: 2_000,
				beat: 'open-wizard',
				selector: 'role=link[name="Add camera"]'
			},
			{
				kind: 'click',
				atMs: 7_000,
				beat: 'connection-options',
				selector: 'role=button[name="Continue"]'
			},
			{
				kind: 'click',
				atMs: 11_000,
				beat: 'stream-urls',
				selector: 'role=button[name="Continue"]'
			},
			{
				kind: 'click',
				atMs: 15_000,
				beat: 'verify-streams',
				selector: 'role=button[name="Verify streams"]'
			},
			{
				kind: 'click',
				atMs: 23_000,
				beat: 'name-camera',
				selector: 'role=button[name="Continue"]'
			},
			{
				kind: 'click',
				atMs: 27_000,
				beat: 'review-draft',
				selector: 'role=button[name="Continue"]'
			},
			{
				kind: 'click',
				atMs: 31_000,
				beat: 'save-camera',
				selector: 'role=button[name="Save camera"]'
			}
		],
		completionSignal: {
			selector: 'section[aria-label="Camera saved"]',
			state: 'visible'
		}
	}
} as const satisfies StoryScenarioMetadata;
