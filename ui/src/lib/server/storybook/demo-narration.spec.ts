import { describe, expect, it } from 'vitest';
import type { StoryScenarioMetadata } from '$lib/storybook/demo';
import { AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE } from './azure-speech-tts';
import { createNarratedDemoPlan } from './demo-video';
import {
	assertDemoNarrationManifest,
	CAPTION_LINE_CHARS_MAX,
	CAPTION_LINES_MAX,
	createNarratedDemoWebVtt,
	createPhraseWrappedWebVtt,
	resolveEffectiveNarrationVoice,
	wrapCaptionPhrase,
	type DemoNarrationManifest,
	type DemoWordBoundary
} from './demo-narration';

const metadata: StoryScenarioMetadata = {
	storyId: 'demo-paced--first-then',
	paper: {
		fileId: 'paper',
		tokenHash: '00000000',
		boardId: 'board',
		frameId: 'frame',
		scenarioId: 'demo.paced'
	},
	demo: {
		title: 'Paced demo',
		purpose: 'Verify audio-led pacing.',
		durationMs: 5_000,
		viewport: { width: 320, height: 180 },
		narration: {
			voice: 'coral',
			instructions: 'Speak clearly.',
			cues: [
				{ atMs: 0, text: 'First, do this.', pauseAfterMs: 400 },
				{ atMs: 2_000, text: 'Then, do that.' }
			]
		},
		captions: [{ atMs: 0, text: 'Demo' }],
		actions: [{ kind: 'click', atMs: 1_000, selector: 'button' }],
		completionSignal: { selector: 'main', state: 'visible' }
	}
};

const manifest: DemoNarrationManifest = {
	schemaVersion: 1,
	storyId: metadata.storyId,
	scenarioId: metadata.paper.scenarioId,
	commitSha: 'abc123',
	generatedAt: '2026-08-21T00:00:00.000Z',
	deployment: 'keeppeek-demo-tts',
	voice: 'coral',
	instructions: 'Speak clearly.',
	cues: [
		{
			index: 0,
			sourceAtMs: 0,
			pauseAfterMs: 400,
			text: 'First, do this.',
			fileName: '001.wav',
			durationMs: 2_600,
			bytes: 100,
			sha256: 'a'.repeat(64)
		},
		{
			index: 1,
			sourceAtMs: 2_000,
			pauseAfterMs: 0,
			text: 'Then, do that.',
			fileName: '002.wav',
			durationMs: 1_500,
			bytes: 100,
			sha256: 'b'.repeat(64)
		}
	]
};

describe('paced demo narration artifacts', () => {
	it('validates measured WAVs against immutable story cues', () => {
		expect(() => assertDemoNarrationManifest(metadata, manifest)).not.toThrow();
		expect(() =>
			assertDemoNarrationManifest(metadata, {
				...manifest,
				cues: [{ ...manifest.cues[0]!, text: 'Changed' }, manifest.cues[1]!]
			})
		).toThrow('does not match story metadata');
	});

	it('writes spoken captions on the expanded output timeline', () => {
		const plan = createNarratedDemoPlan(5_000, [
			{ sourceAtMs: 0, audioPath: '001.wav', audioDurationMs: 2_600, pauseAfterMs: 400 },
			{ sourceAtMs: 2_000, audioPath: '002.wav', audioDurationMs: 1_500 }
		]);
		expect(createNarratedDemoWebVtt(metadata.demo!.narration!, plan)).toBe(`WEBVTT

1
00:00:00.000 --> 00:00:02.600
First, do this.

2
00:00:03.000 --> 00:00:04.500
Then, do that.
`);
	});

	it('validates continuous Azure Speech DragonHD manifests and beat timestamps', () => {
		const continuousMetadata: StoryScenarioMetadata = {
			...metadata,
			demo: {
				...metadata.demo!,
				narration: {
					provider: 'azure-speech',
					voice: AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE,
					script: 'Meet KeepPeek. [[beat:open-wall]] Direct WebRTC playback.'
				}
			}
		};
		const continuousManifest: DemoNarrationManifest = {
			schemaVersion: 1,
			mode: 'continuous',
			provider: 'azure-speech',
			region: 'eastus',
			storyId: continuousMetadata.storyId,
			scenarioId: continuousMetadata.paper.scenarioId,
			commitSha: 'abc123',
			generatedAt: '2026-12-13T00:00:00.000Z',
			deployment: 'azure-speech:eastus',
			voice: AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE,
			plainText: 'Meet KeepPeek. Direct WebRTC playback.',
			audio: {
				fileName: 'narration.wav',
				durationMs: 3_200,
				bytes: 307_244,
				sha256: 'c'.repeat(64),
				sampleRateHz: 48_000
			},
			beats: { 'open-wall': 1_250 },
			cues: [
				{
					index: 0,
					sourceAtMs: 0,
					pauseAfterMs: 0,
					text: 'Meet KeepPeek. Direct WebRTC playback.',
					fileName: 'narration.wav',
					durationMs: 3_200,
					bytes: 307_244,
					sha256: 'c'.repeat(64)
				}
			]
		};

		expect(() => assertDemoNarrationManifest(continuousMetadata, continuousManifest)).not.toThrow();
		expect(resolveEffectiveNarrationVoice(metadata.demo!.narration!, 'azure-speech')).toBe(
			AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE
		);
		expect(() =>
			assertDemoNarrationManifest(continuousMetadata, {
				...continuousManifest,
				beats: {}
			})
		).toThrow('missing valid timestamp for beat "open-wall"');
		expect(() =>
			assertDemoNarrationManifest(continuousMetadata, {
				...continuousManifest,
				audio: { ...continuousManifest.audio!, sampleRateHz: 24_000 }
			})
		).toThrow('48000Hz');
	});

	it('wraps WebVTT phrases to at most two lines of 42 characters from word boundaries', () => {
		const words: DemoWordBoundary[] = [
			'KeepPeek',
			'records',
			'directly',
			'to',
			'standard',
			'MP4',
			'files',
			'on',
			'your',
			'own',
			'hardware',
			'with',
			'zero',
			'video',
			'transcoding',
			'&',
			'zero',
			'cloud',
			'lock-in.'
		].map((word, index) => ({
			text: word,
			startMs: index * 250,
			durationMs: 220,
			textOffset: index * 10,
			boundaryType: 'word'
		}));

		const vtt = createPhraseWrappedWebVtt(words, 5_000);
		expect(vtt).toMatch(/^WEBVTT\n\n/);
		expect(vtt).toContain('&amp;');

		const blocks = vtt.trim().split('\n\n').slice(1);
		expect(blocks.length).toBeGreaterThanOrEqual(2);
		for (const block of blocks) {
			const textLines = block.split('\n').slice(2);
			expect(textLines.length).toBeLessThanOrEqual(CAPTION_LINES_MAX);
			for (const line of textLines) {
				expect(line.replaceAll('&amp;', '&').length).toBeLessThanOrEqual(CAPTION_LINE_CHARS_MAX);
			}
		}

		expect(
			wrapCaptionPhrase('One two three four five six seven eight nine ten eleven', 25, 2)
		).toEqual(['One two three four five', 'six seven eight nine ten', 'eleven']);

		const possessiveVtt = createPhraseWrappedWebVtt(
			[
				{ text: 'KeepPeek', startMs: 0, durationMs: 250, textOffset: 0, boundaryType: 'word' },
				{ text: '’s', startMs: 250, durationMs: 120, textOffset: 8, boundaryType: 'word' },
				{ text: 'API.', startMs: 400, durationMs: 250, textOffset: 11, boundaryType: 'word' }
			],
			1_000
		);
		expect(possessiveVtt).toContain('KeepPeek’s API.');
	});
});
