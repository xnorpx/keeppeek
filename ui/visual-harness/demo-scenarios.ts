import { DEFAULT_AZURE_SPEECH_VOICE, type DemoScenarioDefinition } from '../src/lib/storybook/demo';
import { integrationsDemoScenarios } from './demo-scenarios-integrations';
import { onboardingDemoScenarios } from './demo-scenarios-onboarding';
import { opsDemoScenarios } from './demo-scenarios-ops';
import { watchDemoScenarios } from './demo-scenarios-watch';

export const board31HistoryDemo = {
	metadata: {
		storyId: 'demos-peek-history--open-keep-history',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: 'cf3b1cd7',
			boardId: '5GD-0',
			frameId: '5I0-0',
			scenarioId: 'peek.desktop.history-keep'
		},
		demo: {
			title: 'Review what just happened',
			purpose: 'Show a focused camera opening Keep for deliberate timeline review.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					'[[beat:intro]] Watching live is great—right up until you need to replay what just happened. [[beat:open-history]] Click History on any focused camera, and KeepPeek jumps straight into Keep at the live edge, ready to scrub without losing your place.'
			},
			durationMs: 9_500,
			viewport: { width: 928, height: 524 },
			posterAtMs: 6_200,
			captions: [
				{ atMs: 0, text: 'Focus keeps your live view clean.' },
				{ atMs: 2_600, text: 'Click History to jump straight into Keep for that camera.' },
				{ atMs: 6_200, text: 'Keep opens at the live edge, ready for timeline review.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 300,
					beat: 'intro',
					offsetMs: 0,
					badge: 'LIVE TO KEEP',
					headline: 'One click to the live edge',
					durationMs: 2_800
				},
				{
					kind: 'click',
					atMs: 2_600,
					beat: 'open-history',
					selector: '[data-peek-history]'
				}
			],
			completionSignal: { selector: '[data-demo-landed-in-keep]', state: 'visible' }
		}
	},
	previewScenarioId: 'peek.desktop.history-keep',
	storySource: 'visual-harness/stories/DemoHistory.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoHistoryStory.svelte',
		'visual-harness/stories/Board31HistoryStory.svelte',
		'src/routes/+page.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const cameraCatalogWizardDemo = {
	metadata: {
		storyId: 'demos-camera-catalog-wizard--guided-setup',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: 'cf3b1cd7',
			boardId: '1VG-0',
			frameId: '1VQ-0',
			scenarioId: 'cameras.desktop.add-wizard'
		},
		demo: {
			assetId: 'cameras.desktop.catalog-guided-setup',
			title: 'Set up a camera with catalog context',
			purpose:
				'Show discovery enrichment, optional manual catalog research, editable stream suggestions, and review before the first configuration write.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Adding a camera shouldn't mean guessing RTSP URLs in a blank form. [[beat:discovery-match]] When discovery spots a camera on your network, KeepPeek matches it against its built-in catalog and fills in the known details for you. [[beat:catalog-research]] Want deeper hardware specs? Open CCTV Database in another tab while your draft stays right here. [[beat:manual-search]] And if a camera doesn't announce itself, switch to manual search, [[beat:run-search]] look up the model directly, [[beat:pick-model]] and let KeepPeek prefill editable main and sub stream paths automatically. [[beat:review-draft]] You review every field first—nothing touches config.toml until you hit Save. [[beat:finish-wizard]] Fast setup, zero guesswork."
			},
			durationMs: 23_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 20_800,
			captions: [
				{ atMs: 0, text: 'Start camera setup with discovery and built-in catalog facts.' },
				{ atMs: 2_200, text: 'Match a discovered device to fill known stream details.' },
				{ atMs: 5_400, text: 'Open CCTV Database for extra specs without losing your draft.' },
				{ atMs: 8_400, text: 'Search quiet cameras manually by address and model.' },
				{ atMs: 13_400, text: 'Catalog stream paths prefill as editable suggestions.' },
				{ atMs: 17_400, text: 'Review every field before writing config.toml.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'CAMERA CATALOG',
					headline: 'Auto-discovery, stream hints & safe draft review',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 2_200,
					beat: 'discovery-match',
					selector: '[data-demo-action="use-discovery-match"]'
				},
				{
					kind: 'focus-camera',
					atMs: 4_800,
					beat: 'catalog-research',
					offsetMs: 0,
					selector: '[data-demo-action="open-catalog-source"]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 5_500,
					beat: 'catalog-research',
					offsetMs: 600,
					selector: '[data-demo-action="open-catalog-source"]'
				},
				{
					kind: 'focus-camera',
					atMs: 7_800,
					beat: 'manual-search',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 8_400,
					beat: 'manual-search',
					offsetMs: 550,
					selector: '[data-demo-action="manual-search"]'
				},
				{
					kind: 'click',
					atMs: 10_600,
					beat: 'run-search',
					selector: '[data-demo-action="run-model-search"]'
				},
				{
					kind: 'click',
					atMs: 13_200,
					beat: 'pick-model',
					selector: '[data-demo-action="select-catalog-model"]'
				},
				{
					kind: 'focus-camera',
					atMs: 16_800,
					beat: 'review-draft',
					offsetMs: 0,
					selector: '[data-demo-action="review-setup"]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 17_500,
					beat: 'review-draft',
					offsetMs: 600,
					selector: '[data-demo-action="review-setup"]'
				},
				{
					kind: 'focus-camera',
					atMs: 20_200,
					beat: 'finish-wizard',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				}
			],
			completionSignal: { selector: '[data-demo-catalog-reviewed="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'cameras.desktop.add-wizard',
	storySource: 'visual-harness/stories/DemoCameraCatalogWizard.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoCameraCatalogWizardStory.svelte',
		'visual-harness/stories/DemoCameraCatalogWizard.stories.ts',
		'src/lib/components/CameraCatalogEvidence.svelte',
		'src/lib/components/DesktopCameraWizardStreamsStep.svelte',
		'src/lib/camera-wizard.ts'
	]
} as const satisfies DemoScenarioDefinition;

export const demoScenarios: readonly DemoScenarioDefinition[] = [
	board31HistoryDemo,
	cameraCatalogWizardDemo,
	...onboardingDemoScenarios,
	...watchDemoScenarios,
	...opsDemoScenarios,
	...integrationsDemoScenarios
];
