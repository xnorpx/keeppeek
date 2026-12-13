import {
	escapeWebVttText,
	extractScriptBeatIds,
	formatWebVttTime,
	type DemoNarration,
	type DemoNarrationProvider,
	type StoryScenarioMetadata
} from '../../storybook/demo';
import {
	AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE,
	AZURE_SPEECH_SAMPLE_RATE_HZ,
	type ResolvedWordBoundary
} from './azure-speech-tts';
import type { NarratedDemoPlan } from './demo-video';

export const CAPTION_LINE_CHARS_MAX = 42;
export const CAPTION_LINES_MAX = 2;
const DEFAULT_CAPTION_PAUSE_BREAK_MS = 350;
const azureSpeechVoicePattern = /^[a-z]{2,3}-[A-Z]{2}-[A-Za-z0-9:_-]+Neural$/;
const sha256HexPattern = /^[a-f0-9]{64}$/;
const attachedPunctuationPattern = /^(?:['’]s|[,.;:!?%)\]}])+$/u;
const sentenceEndPattern = /[.!?]["')\]]*$/;

export type DemoWordBoundary = ResolvedWordBoundary;

export type DemoNarrationManifestCue = {
	index: number;
	sourceAtMs: number;
	pauseAfterMs: number;
	text: string;
	fileName: string;
	durationMs: number;
	bytes: number;
	sha256: string;
	wordBoundaries?: DemoWordBoundary[];
};

export type DemoNarrationContinuousAudio = {
	fileName: string;
	durationMs: number;
	bytes: number;
	sha256: string;
	sampleRateHz: number;
};

export type DemoNarrationManifest = {
	schemaVersion: 1;
	mode?: 'cues' | 'continuous';
	provider?: DemoNarrationProvider;
	region?: string;
	storyId: string;
	scenarioId: string;
	commitSha: string;
	generatedAt: string;
	deployment: string;
	voice: string;
	instructions?: string;
	speed?: number;
	scriptSha256?: string;
	plainText?: string;
	audio?: DemoNarrationContinuousAudio;
	beats?: Record<string, number>;
	wordBoundaries?: DemoWordBoundary[];
	cues: DemoNarrationManifestCue[];
};

export function resolveEffectiveNarrationVoice(
	narration: DemoNarration,
	provider: DemoNarrationProvider
): string {
	if (provider === 'azure-speech') {
		return azureSpeechVoicePattern.test(narration.voice)
			? narration.voice
			: AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE;
	}
	return narration.voice;
}

function assertSafeWavFileName(fileName: string, label: string): void {
	if (fileName.includes('/') || fileName.includes('\\') || !fileName.endsWith('.wav')) {
		throw new Error(`${label} has an invalid WAV filename`);
	}
}

function assertContinuousNarrationManifest(
	narration: DemoNarration,
	manifest: DemoNarrationManifest
): void {
	if (narration.script === undefined) {
		throw new Error('Continuous narration manifest requires story narration.script');
	}
	const audio = manifest.audio;
	if (audio === undefined) {
		throw new Error('Continuous narration manifest is missing audio metadata');
	}
	assertSafeWavFileName(audio.fileName, 'Continuous narration audio');
	if (!Number.isInteger(audio.durationMs) || audio.durationMs <= 0 || audio.bytes <= 0) {
		throw new Error('Continuous narration audio has invalid media measurements');
	}
	if (audio.sampleRateHz !== AZURE_SPEECH_SAMPLE_RATE_HZ) {
		throw new Error(
			`Continuous narration audio must use ${AZURE_SPEECH_SAMPLE_RATE_HZ}Hz sample rate`
		);
	}
	if (!sha256HexPattern.test(audio.sha256)) {
		throw new Error('Continuous narration audio has an invalid SHA-256 hash');
	}
	const expectedBeats = extractScriptBeatIds(narration.script).beatIds;
	const beats = manifest.beats ?? {};
	for (const beatId of expectedBeats) {
		const timestampMs = beats[beatId];
		if (timestampMs === undefined || !Number.isInteger(timestampMs) || timestampMs < 0) {
			throw new Error(
				`Continuous narration manifest is missing valid timestamp for beat "${beatId}"`
			);
		}
	}
	if (manifest.cues.length !== 1) {
		throw new Error('Continuous narration manifest must contain one summary audio cue');
	}
	const summaryCue = manifest.cues[0]!;
	if (
		summaryCue.index !== 0 ||
		summaryCue.fileName !== audio.fileName ||
		summaryCue.durationMs !== audio.durationMs ||
		summaryCue.bytes !== audio.bytes ||
		summaryCue.sha256 !== audio.sha256
	) {
		throw new Error('Continuous narration summary cue does not match audio metadata');
	}
}

function assertCueNarrationManifest(
	narration: DemoNarration,
	manifest: DemoNarrationManifest
): void {
	const sourceCues = narration.cues;
	if (sourceCues === undefined || manifest.cues.length !== sourceCues.length) {
		throw new Error('Narration cue count does not match story metadata');
	}

	for (const [index, cue] of manifest.cues.entries()) {
		const source = sourceCues[index]!;
		if (
			cue.index !== index ||
			cue.sourceAtMs !== source.atMs ||
			cue.pauseAfterMs !== (source.pauseAfterMs ?? 0) ||
			cue.text !== source.text
		) {
			throw new Error(`Narration cue ${index} does not match story metadata`);
		}
		assertSafeWavFileName(cue.fileName, `Narration cue ${index}`);
		if (!Number.isInteger(cue.durationMs) || cue.durationMs <= 0 || cue.bytes <= 0) {
			throw new Error(`Narration cue ${index} has invalid media measurements`);
		}
		if (!sha256HexPattern.test(cue.sha256)) {
			throw new Error(`Narration cue ${index} has an invalid SHA-256 hash`);
		}
	}
}

export function assertDemoNarrationManifest(
	metadata: StoryScenarioMetadata,
	manifest: DemoNarrationManifest
): void {
	const narration = metadata.demo?.narration;
	if (!narration) throw new Error(`Scenario ${metadata.storyId} has no narration`);
	if (manifest.schemaVersion !== 1) throw new Error('Unsupported narration manifest schema');
	if (manifest.storyId !== metadata.storyId) throw new Error('Narration story ID does not match');
	if (manifest.scenarioId !== metadata.paper.scenarioId) {
		throw new Error('Narration scenario ID does not match');
	}
	if (manifest.deployment.trim().length === 0) throw new Error('Narration deployment is empty');

	const effectiveProvider = manifest.provider ?? narration.provider ?? 'azure-openai';
	const expectedVoice = resolveEffectiveNarrationVoice(narration, effectiveProvider);
	if (
		manifest.voice !== expectedVoice ||
		(effectiveProvider === 'azure-openai' && manifest.instructions !== narration.instructions) ||
		manifest.speed !== narration.speed
	) {
		throw new Error('Narration voice settings do not match story metadata');
	}

	if (manifest.mode === 'continuous') {
		assertContinuousNarrationManifest(narration, manifest);
		return;
	}
	assertCueNarrationManifest(narration, manifest);
}

export function wrapCaptionPhrase(
	text: string,
	maxLineChars = CAPTION_LINE_CHARS_MAX,
	maxLines = CAPTION_LINES_MAX
): string[] {
	const words = text.trim().split(/\s+/).filter(Boolean);
	if (words.length === 0) return [];
	const singleLine = words.join(' ');
	if (singleLine.length <= maxLineChars || maxLines <= 1) return [singleLine];

	// Balance two-line subtitles cleanly when the phrase fits inside two lines.
	if (maxLines === 2) {
		let bestSplit = -1;
		let bestDiff = Number.POSITIVE_INFINITY;
		for (let split = 1; split < words.length; split += 1) {
			const firstLine = words.slice(0, split).join(' ');
			const secondLine = words.slice(split).join(' ');
			if (firstLine.length <= maxLineChars && secondLine.length <= maxLineChars) {
				const diff = Math.abs(firstLine.length - secondLine.length);
				if (diff < bestDiff) {
					bestDiff = diff;
					bestSplit = split;
				}
			}
		}
		if (bestSplit !== -1) {
			return [words.slice(0, bestSplit).join(' '), words.slice(bestSplit).join(' ')];
		}
	}

	const lines: string[] = [];
	let current = '';
	for (const word of words) {
		const candidate = current.length === 0 ? word : `${current} ${word}`;
		if (candidate.length <= maxLineChars || current.length === 0) {
			current = candidate;
		} else {
			lines.push(current);
			current = word;
		}
	}
	if (current.length > 0) lines.push(current);
	return lines;
}

type CaptionToken = {
	text: string;
	startMs: number;
	endMs: number;
};

function mergeCaptionTokens(wordBoundaries: readonly DemoWordBoundary[]): CaptionToken[] {
	const tokens: CaptionToken[] = [];
	for (const boundary of wordBoundaries) {
		if (boundary.boundaryType === 'sentence') continue;
		const text = boundary.text.trim();
		if (text.length === 0) continue;
		const startMs = Math.max(0, Math.round(boundary.startMs));
		const endMs = Math.max(startMs + 1, Math.round(boundary.startMs + boundary.durationMs));
		if (
			(boundary.boundaryType === 'punctuation' || attachedPunctuationPattern.test(text)) &&
			tokens.length > 0
		) {
			const previous = tokens[tokens.length - 1]!;
			previous.text += text;
			previous.endMs = Math.max(previous.endMs, endMs);
			continue;
		}
		tokens.push({ text, startMs, endMs });
	}
	return tokens;
}

function fitsCaptionBlock(
	tokens: readonly CaptionToken[],
	maxLineChars: number,
	maxLines: number
): boolean {
	const lines = wrapCaptionPhrase(
		tokens.map((token) => token.text).join(' '),
		maxLineChars,
		maxLines
	);
	return lines.length <= maxLines && lines.every((line) => line.length <= maxLineChars);
}

export function createPhraseWrappedWebVtt(
	wordBoundaries: readonly DemoWordBoundary[],
	totalDurationMs?: number,
	options?: { maxLineChars?: number; maxLines?: number; pauseBreakMs?: number }
): string {
	const maxLineChars = options?.maxLineChars ?? CAPTION_LINE_CHARS_MAX;
	const maxLines = options?.maxLines ?? CAPTION_LINES_MAX;
	const pauseBreakMs = options?.pauseBreakMs ?? DEFAULT_CAPTION_PAUSE_BREAK_MS;
	const tokens = mergeCaptionTokens(wordBoundaries);
	if (tokens.length === 0) {
		throw new Error('Phrase-wrapped WebVTT requires at least one spoken word boundary');
	}

	const groups: CaptionToken[][] = [];
	let currentGroup: CaptionToken[] = [];

	for (const token of tokens) {
		if (currentGroup.length === 0) {
			currentGroup.push(token);
			continue;
		}
		const previous = currentGroup[currentGroup.length - 1]!;
		const pauseMs = token.startMs - previous.endMs;
		const candidate = [...currentGroup, token];
		const shouldBreakForPause = pauseMs >= pauseBreakMs && currentGroup.length >= 3;
		const shouldBreakForSentence =
			sentenceEndPattern.test(previous.text) && currentGroup.length >= 3;

		if (
			shouldBreakForPause ||
			shouldBreakForSentence ||
			!fitsCaptionBlock(candidate, maxLineChars, maxLines)
		) {
			groups.push(currentGroup);
			currentGroup = [token];
		} else {
			currentGroup.push(token);
		}
	}
	if (currentGroup.length > 0) groups.push(currentGroup);

	const cues = groups.map((group, index) => {
		const startMs = group[0]!.startMs;
		const rawEndMs = group[group.length - 1]!.endMs;
		const nextStartMs = groups[index + 1]?.[0]?.startMs;
		let endMs = Math.max(startMs + 1, rawEndMs);
		if (nextStartMs !== undefined) endMs = Math.min(endMs, Math.max(startMs + 1, nextStartMs));
		if (totalDurationMs !== undefined)
			endMs = Math.min(endMs, Math.max(startMs + 1, totalDurationMs));
		const wrappedLines = wrapCaptionPhrase(
			group.map((token) => token.text).join(' '),
			maxLineChars,
			maxLines
		);
		return `${index + 1}\n${formatWebVttTime(startMs)} --> ${formatWebVttTime(endMs)}\n${wrappedLines.map(escapeWebVttText).join('\n')}`;
	});

	return `WEBVTT\n\n${cues.join('\n\n')}\n`;
}

export function createNarratedDemoWebVtt(
	narration: DemoNarration,
	plan: NarratedDemoPlan,
	options?: { wordBoundaries?: readonly DemoWordBoundary[] }
): string {
	if (options?.wordBoundaries !== undefined && options.wordBoundaries.length > 0) {
		return createPhraseWrappedWebVtt(options.wordBoundaries, plan.outputDurationMs);
	}
	const sourceCues = narration.cues ?? [];
	if (sourceCues.length !== plan.segments.length) {
		throw new Error('Narration cues and paced video segments must have the same length');
	}
	const cues = sourceCues.map((cue, index) => {
		const segment = plan.segments[index]!;
		const endMs = segment.outputStartMs + segment.audioDurationMs;
		return `${index + 1}\n${formatWebVttTime(segment.outputStartMs)} --> ${formatWebVttTime(endMs)}\n${escapeWebVttText(cue.text)}`;
	});
	return `WEBVTT\n\n${cues.join('\n\n')}\n`;
}
