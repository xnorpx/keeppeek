import { describe, expect, it } from 'vitest';
import {
	createDemoWebVtt,
	DEFAULT_AZURE_SPEECH_VOICE,
	demoAssetId,
	extractScriptBeatIds,
	type StoryScenarioMetadata,
	validateStoryScenarioMetadata
} from './demo';

const validScenario: StoryScenarioMetadata = {
	storyId: 'peek.history-keep',
	paper: {
		fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
		tokenHash: 'cf3b1cd7',
		boardId: '5GD-0',
		frameId: 'history-demo',
		scenarioId: 'peek.desktop.history-keep'
	},
	demo: {
		title: 'Review what just happened',
		purpose: 'Show focused History opening Keep without disturbing other cameras.',
		narration: {
			voice: 'coral',
			instructions: 'Speak clearly in a calm product-demo tone.',
			cues: [
				{ atMs: 0, text: 'First, choose one live camera.' },
				{ atMs: 2_500, text: 'Then open Keep history for that camera.' }
			]
		},
		durationMs: 9_000,
		viewport: { width: 1_440, height: 860 },
		actions: [
			{
				kind: 'click',
				atMs: 2_500,
				selector: '[data-peek-history]'
			},
			{
				kind: 'fill',
				atMs: 3_500,
				selector: '[data-demo-input]',
				value: 'front-door'
			},
			{
				kind: 'select',
				atMs: 4_500,
				selector: '[data-demo-select]',
				value: 'tcp'
			}
		],
		completionSignal: { selector: '[data-demo-landed-in-keep]', state: 'visible' },
		captions: [
			{ atMs: 0, text: 'Every camera remains live.' },
			{ atMs: 2_500, text: 'History opens Keep for one focused camera.' },
			{ atMs: 6_500, text: 'Navigate recorded time in Keep.' }
		]
	}
};

describe('Storybook demo metadata', () => {
	it('accepts a complete Paper-linked demo scenario', () => {
		expect(validateStoryScenarioMetadata(validScenario)).toEqual([]);
		expect(
			validateStoryScenarioMetadata({
				...validScenario,
				storyId: 'demos-peek-history--open-keep-history'
			})
		).toEqual([]);
		expect(
			demoAssetId({
				...validScenario,
				demo: { ...validScenario.demo!, assetId: 'cameras.desktop.catalog-guided-setup' }
			})
		).toBe('cameras.desktop.catalog-guided-setup');
		expect(demoAssetId(validScenario)).toBe('peek.desktop.history-keep');
	});

	it('rejects invalid timing and missing story text', () => {
		const issues = validateStoryScenarioMetadata({
			...validScenario,
			storyId: 'Invalid Story',
			demo: {
				...validScenario.demo!,
				assetId: 'Not a valid asset ID',
				title: ' ',
				actions: [
					{ kind: 'fill', atMs: 1_000, selector: '', value: 'test' },
					{ kind: 'select', atMs: 2_000, selector: 'select', value: '' }
				],
				captions: [
					{ atMs: 4_000, text: 'Later' },
					{ atMs: 3_000, endMs: 10_000, text: '' }
				]
			}
		});

		expect(issues).toEqual(
			expect.arrayContaining([
				{ path: 'storyId', message: 'must be a stable lowercase identifier' },
				{ path: 'demo.assetId', message: 'must be a stable lowercase identifier' },
				{ path: 'demo.title', message: 'must not be empty' },
				{ path: 'demo.actions[0].selector', message: 'must not be empty' },
				{ path: 'demo.actions[1].value', message: 'must not be empty' },
				{ path: 'demo.captions[1].atMs', message: 'must be later than the previous caption' },
				{ path: 'demo.captions[1].endMs', message: 'must end after the caption starts' },
				{ path: 'demo.captions[1].text', message: 'must not be empty' }
			])
		);
	});

	it('rejects narration settings that cannot fit the demo contract', () => {
		const issues = validateStoryScenarioMetadata({
			...validScenario,
			demo: {
				...validScenario.demo!,
				narration: {
					voice: '',
					instructions: '',
					speed: 4.1,
					cues: [
						{ atMs: 500, text: '' },
						{ atMs: 500, text: 'Duplicate', pauseAfterMs: -1 }
					]
				}
			}
		});

		expect(issues).toEqual(
			expect.arrayContaining([
				{ path: 'demo.narration.voice', message: 'must not be empty' },
				{ path: 'demo.narration.instructions', message: 'must not be empty' },
				{ path: 'demo.narration.speed', message: 'must be between 0.25 and 4' },
				{ path: 'demo.narration.cues[0].atMs', message: 'must start at source time zero' },
				{ path: 'demo.narration.cues[0].text', message: 'must not be empty' },
				{
					path: 'demo.narration.cues[1].atMs',
					message: 'must be later than the previous cue'
				},
				{
					path: 'demo.narration.cues[1].pauseAfterMs',
					message: 'must be a non-negative integer'
				}
			])
		);
	});

	it('generates WebVTT captions using the next caption as the default end', () => {
		expect(createDemoWebVtt(validScenario.demo!)).toBe(`WEBVTT

1
00:00:00.000 --> 00:00:02.500
Every camera remains live.

2
00:00:02.500 --> 00:00:06.500
History opens Keep for one focused camera.

3
00:00:06.500 --> 00:00:09.000
Navigate recorded time in Keep.
`);
		expect(
			createDemoWebVtt({
				...validScenario.demo!,
				captions: [{ atMs: 0, text: 'Stories & <calendar> check' }]
			})
		).toContain('Stories &amp; &lt;calendar> check');
	});

	it('accepts voice-led beat scripts, marketing director actions, and editorial cuts', () => {
		const voiceLedScenario: StoryScenarioMetadata = {
			...validScenario,
			demo: {
				...validScenario.demo!,
				posterAtMs: 4_200,
				introCard: { title: 'KeepPeek', subtitle: 'Local-first NVR', durationMs: 1_200 },
				outroCard: { title: 'Try KeepPeek today', durationMs: 1_500 },
				cuts: [
					{ startMs: 0, endMs: 4_000 },
					{
						startMs: 4_500,
						endMs: 9_000,
						transition: 'xfade',
						transitionDurationMs: 200,
						audioLeadInMs: 250
					}
				],
				narration: {
					provider: 'azure-speech',
					voice: DEFAULT_AZURE_SPEECH_VOICE,
					script:
						'Meet KeepPeek. [[beat:focus-wall]] Search any camera. [[beat:open-history]] Export verified video.'
				},
				actions: [
					{
						kind: 'lower-third',
						atMs: 200,
						beat: 'focus-wall',
						offsetMs: -150,
						badge: 'DIRECT WEBRTC',
						headline: '9 Live Feeds',
						durationMs: 2_400
					},
					{
						kind: 'focus-camera',
						atMs: 500,
						beat: 'focus-wall',
						selector: '[data-peek-history]',
						scale: 1.45,
						durationMs: 600
					},
					{
						kind: 'type',
						atMs: 1_500,
						beat: 'focus-wall',
						offsetMs: 400,
						selector: '[data-demo-input]',
						value: 'front-door',
						charDelayMs: 45
					},
					{
						kind: 'scroll',
						atMs: 2_500,
						beat: 'open-history',
						selector: '[data-peek-history]',
						behavior: 'smooth'
					},
					{
						kind: 'wait-beat',
						atMs: 3_500,
						beat: 'open-history',
						offsetMs: 500
					},
					{
						kind: 'focus-camera',
						atMs: 4_000,
						scale: 1,
						durationMs: 500
					}
				]
			}
		};

		expect(validateStoryScenarioMetadata(voiceLedScenario)).toEqual([]);
		expect(extractScriptBeatIds(voiceLedScenario.demo!.narration!.script!)).toEqual({
			beatIds: ['focus-wall', 'open-history'],
			invalidMarkers: [],
			duplicateBeatIds: []
		});
	});

	it('rejects malformed script beats, unknown action beats, and invalid marketing actions', () => {
		const issues = validateStoryScenarioMetadata({
			...validScenario,
			demo: {
				...validScenario.demo!,
				posterAtMs: 9_000,
				introCard: { title: ' ', durationMs: 20_000 },
				cuts: [
					{ startMs: 0, endMs: 5_000 },
					{
						startMs: 4_000,
						endMs: 9_500,
						transition: 'xfade',
						transitionDurationMs: 10,
						audioLeadInMs: 5_000
					}
				],
				narration: {
					provider: 'azure-speech',
					voice: DEFAULT_AZURE_SPEECH_VOICE,
					script: '[[beat:Bad_ID]] Repeat [[beat:ok-beat]] and [[beat:ok-beat]]'
				},
				actions: [
					{
						kind: 'type',
						atMs: 100,
						beat: 'missing-beat',
						selector: '',
						value: 'x',
						charDelayMs: 0
					},
					{ kind: 'focus-camera', atMs: 200, scale: 5, durationMs: 9_000 },
					{ kind: 'lower-third', atMs: 300, badge: '', durationMs: 0 },
					{ kind: 'scroll', atMs: 400, selector: ' ' },
					{ kind: 'wait-beat', atMs: 500, beat: 'BAD' }
				]
			}
		});

		expect(issues).toEqual(
			expect.arrayContaining([
				{ path: 'demo.posterAtMs', message: 'must occur within the demo duration' },
				{ path: 'demo.introCard.title', message: 'must not be empty' },
				{ path: 'demo.introCard.durationMs', message: 'must be at most 10000' },
				{ path: 'demo.cuts[1].startMs', message: 'must not overlap the previous cut' },
				{ path: 'demo.cuts[1].endMs', message: 'must end after the cut starts' },
				{ path: 'demo.cuts[1].transitionDurationMs', message: 'must be between 50 and 2000' },
				{ path: 'demo.cuts[1].audioLeadInMs', message: 'must be between 0 and 2000' },
				{
					path: 'demo.narration.script',
					message: 'contains invalid beat marker(s): [[beat:Bad_ID]]'
				},
				{ path: 'demo.narration.script', message: 'contains duplicate beat ID(s): ok-beat' },
				{
					path: 'demo.actions[0].beat',
					message: 'references unknown script beat "missing-beat"'
				},
				{ path: 'demo.actions[0].selector', message: 'must not be empty' },
				{ path: 'demo.actions[0].charDelayMs', message: 'must be a positive integer' },
				{ path: 'demo.actions[1].scale', message: 'must be between 1 and 4' },
				{ path: 'demo.actions[1].durationMs', message: 'must be at most 5000' },
				{ path: 'demo.actions[2].badge', message: 'must not be empty' },
				{ path: 'demo.actions[2].durationMs', message: 'must be a positive integer' },
				{ path: 'demo.actions[3].selector', message: 'must not be empty' },
				{ path: 'demo.actions[4].beat', message: 'must be a lowercase kebab-case beat ID' }
			])
		);
	});
});
