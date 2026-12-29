import { createHash } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import * as sdk from 'microsoft-cognitiveservices-speech-sdk';
import { DEFAULT_AZURE_SPEECH_VOICE, extractScriptBeatIds } from '../../storybook/demo';

export const AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE = DEFAULT_AZURE_SPEECH_VOICE;
export const AZURE_SPEECH_SUPPORTED_REGIONS = [
	'eastus',
	'eastus2',
	'westeurope',
	'southeastasia'
] as const;
export const AZURE_SPEECH_TICKS_PER_MS = 10_000;
export const AZURE_SPEECH_SAMPLE_RATE_HZ = 48_000;

const MAX_SCRIPT_LENGTH_CHARS = 32_768;
const MAX_BEATS_COUNT = 256;
const DEFAULT_SYNTHESIS_TIMEOUT_MS = 60_000;
const beatMarkerPattern = /\[\[beat:([a-z0-9]+(?:-[a-z0-9]+)*)\]\]/g;
const armResourceIdPattern =
	/^\/subscriptions\/[^/\s]+\/resourceGroups\/[^/\s]+\/providers\/Microsoft\.CognitiveServices\/accounts\/[^/\s]+$/i;

export type AzureSpeechSupportedRegion = (typeof AZURE_SPEECH_SUPPORTED_REGIONS)[number];

export type AzureSpeechAuthentication =
	| { kind: 'entra-token'; resourceId: string; authToken: string }
	| { kind: 'subscription-key'; subscriptionKey: string };

export type AzureSpeechTtsConfig = {
	region: AzureSpeechSupportedRegion;
	authentication: AzureSpeechAuthentication;
	cacheDir?: string;
};

export type PronunciationLexiconEntry = {
	term: string;
	alias: string;
};

export const KEEPPEEK_PRONUNCIATION_LEXICON: readonly PronunciationLexiconEntry[] = [
	{ term: 'KeepPeek', alias: 'Keep Peek' },
	{ term: 'RTSP', alias: 'R-T-S-P' },
	{ term: 'WebRTC', alias: 'Web R-T-C' },
	{ term: 'ONVIF', alias: 'On-vif' },
	{ term: 'PTZ', alias: 'P-T-Z' },
	{ term: 'SHA-256', alias: 'shah two-fifty-six' },
	{ term: 'MQTT', alias: 'M-Q-T-T' },
	{ term: 'Tapo', alias: 'Tah-po' },
	{ term: 'Reolink', alias: 'Ree-oh-link' },
	{ term: 'HAP', alias: 'H-A-P' },
	{ term: 'SQLite', alias: 'S-Q-Lite' },
	{ term: 'TOML', alias: 'Tommel' }
] as const;

export type CompiledBeatAnchor = {
	id: string;
	plainTextOffset: number;
	ssmlOffset: number;
};

export type CompiledLexiconSpan = {
	plainStart: number;
	plainEnd: number;
	ssmlStart: number;
	ssmlEnd: number;
	displayText: string;
};

export type CompiledNarrationScript = {
	voice: string;
	speed?: number;
	plainText: string;
	ssml: string;
	ssmlBodyStartOffset: number;
	beats: CompiledBeatAnchor[];
	lexiconSpans: CompiledLexiconSpan[];
};

export type RawWordBoundaryEvent = {
	text: string;
	textOffset: number;
	audioOffsetTicks: number;
	durationTicks: number;
	boundaryType: 'word' | 'punctuation' | 'sentence';
};

export type ResolvedWordBoundary = {
	text: string;
	startMs: number;
	durationMs: number;
	textOffset: number;
	boundaryType: 'word' | 'punctuation' | 'sentence';
};

export type AzureSpeechTransportRequest = {
	ssml: string;
	voice: string;
	config: AzureSpeechTtsConfig;
	timeoutMs: number;
};

export type AzureSpeechTransportResponse = {
	audioData: Uint8Array;
	audioDurationTicks: number;
	wordBoundaries: RawWordBoundaryEvent[];
};

export type AzureSpeechSynthesisTransport = (
	request: AzureSpeechTransportRequest
) => Promise<AzureSpeechTransportResponse>;

export type SynthesizedAzureSpeechResult = {
	audio: Uint8Array;
	audioSha256: string;
	durationMs: number;
	sampleRateHz: number;
	cacheHit: boolean;
	cacheKey: string;
	compiled: CompiledNarrationScript;
	beats: Record<string, number>;
	wordBoundaries: ResolvedWordBoundary[];
};

type CachedNarrationMetadata = {
	schemaVersion: 1;
	cacheKey: string;
	voice: string;
	audioSha256: string;
	audioBytes: number;
	durationMs: number;
	sampleRateHz: number;
	plainText: string;
	beats: Record<string, number>;
	wordBoundaries: ResolvedWordBoundary[];
};

type AzureSpeechEnvironment = Readonly<Record<string, string | undefined>>;

function escapeXmlText(value: string): string {
	return value.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');
}

function escapeXmlAttr(value: string): string {
	return escapeXmlText(value).replaceAll('"', '&quot;').replaceAll("'", '&apos;');
}

function escapeRegExp(value: string): string {
	return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function isSupportedRegion(region: string): region is AzureSpeechSupportedRegion {
	return (AZURE_SPEECH_SUPPORTED_REGIONS as readonly string[]).includes(region);
}

export function formatEntraSpeechAuthorizationToken(resourceId: string, authToken: string): string {
	const trimmedResourceId = resourceId.trim();
	const trimmedToken = authToken.trim();
	if (!armResourceIdPattern.test(trimmedResourceId)) {
		throw new Error('AZURE_SPEECH_RESOURCE_ID must be a Cognitive Services ARM resource ID');
	}
	if (trimmedToken.length === 0) {
		throw new Error('AZURE_SPEECH_AUTH_TOKEN must not be empty');
	}
	return `aad#${trimmedResourceId}#${trimmedToken}`;
}

export function loadAzureSpeechTtsConfig(
	environment: AzureSpeechEnvironment
): AzureSpeechTtsConfig {
	const region = environment.AZURE_SPEECH_REGION?.trim().toLowerCase() ?? '';
	if (!isSupportedRegion(region)) {
		throw new Error(
			`AZURE_SPEECH_REGION must be one of ${AZURE_SPEECH_SUPPORTED_REGIONS.join(', ')}`
		);
	}

	const resourceId = environment.AZURE_SPEECH_RESOURCE_ID?.trim() ?? '';
	const authToken = environment.AZURE_SPEECH_AUTH_TOKEN?.trim() ?? '';
	const subscriptionKey = environment.AZURE_SPEECH_KEY?.trim() ?? '';
	const hasEntraPartial = resourceId.length > 0 || authToken.length > 0;
	const hasEntraComplete = resourceId.length > 0 && authToken.length > 0;
	const hasKey = subscriptionKey.length > 0;

	if (hasEntraPartial && !hasEntraComplete) {
		throw new Error('Set both AZURE_SPEECH_RESOURCE_ID and AZURE_SPEECH_AUTH_TOKEN for Entra auth');
	}
	if (hasEntraComplete === hasKey) {
		throw new Error(
			'Set either Entra auth (AZURE_SPEECH_RESOURCE_ID + AZURE_SPEECH_AUTH_TOKEN) or AZURE_SPEECH_KEY'
		);
	}

	const cacheDir = environment.DEMO_NARRATION_CACHE_DIR?.trim();
	if (hasEntraComplete) {
		formatEntraSpeechAuthorizationToken(resourceId, authToken);
		return {
			region,
			authentication: { kind: 'entra-token', resourceId, authToken },
			...(cacheDir ? { cacheDir } : {})
		};
	}

	return {
		region,
		authentication: { kind: 'subscription-key', subscriptionKey },
		...(cacheDir ? { cacheDir } : {})
	};
}

function stripScriptBeatMarkers(script: string): {
	plainText: string;
	rawBeats: Array<{ id: string; plainTextOffset: number }>;
} {
	if (script.length > MAX_SCRIPT_LENGTH_CHARS) {
		throw new Error(`Narration script exceeds ${MAX_SCRIPT_LENGTH_CHARS} characters`);
	}
	const extraction = extractScriptBeatIds(script);
	if (extraction.invalidMarkers.length > 0) {
		throw new Error(`Invalid beat marker(s): ${extraction.invalidMarkers.join(', ')}`);
	}
	if (extraction.duplicateBeatIds.length > 0) {
		throw new Error(`Duplicate beat ID(s): ${extraction.duplicateBeatIds.join(', ')}`);
	}
	if (extraction.beatIds.length > MAX_BEATS_COUNT) {
		throw new Error(`Narration script exceeds ${MAX_BEATS_COUNT} beats`);
	}

	let plainText = '';
	const pendingBeatIds: string[] = [];
	const rawBeats: Array<{ id: string; plainTextOffset: number }> = [];
	let cursor = 0;

	const appendSegment = (segment: string) => {
		const collapsed = segment.replace(/\s+/g, ' ');
		if (collapsed.length === 0) return;
		const trimmedStart =
			plainText.length === 0 || plainText.endsWith(' ') ? collapsed.replace(/^ /, '') : collapsed;
		if (trimmedStart.length === 0) return;
		if (pendingBeatIds.length > 0) {
			const wordStartOffset = plainText.length + (trimmedStart.startsWith(' ') ? 1 : 0);
			for (const id of pendingBeatIds.splice(0)) {
				rawBeats.push({ id, plainTextOffset: wordStartOffset });
			}
		}
		plainText += trimmedStart;
	};

	for (const match of script.matchAll(beatMarkerPattern)) {
		const matchIndex = match.index ?? 0;
		appendSegment(script.slice(cursor, matchIndex));
		pendingBeatIds.push(match[1]!);
		cursor = matchIndex + match[0].length;
	}
	appendSegment(script.slice(cursor));

	const finalPlainText = plainText.trimEnd();
	for (const id of pendingBeatIds) {
		rawBeats.push({ id, plainTextOffset: finalPlainText.length });
	}
	if (finalPlainText.length === 0) {
		throw new Error('Narration script must contain spoken text');
	}
	return { plainText: finalPlainText, rawBeats };
}

function buildSsmlBody(
	plainText: string,
	lexicon: readonly PronunciationLexiconEntry[],
	bodyStartOffset: number
): {
	ssmlBody: string;
	plainToSsmlOffset: number[];
	lexiconSpans: CompiledLexiconSpan[];
} {
	const lexiconMap = new Map(lexicon.map((entry) => [entry.term, entry.alias]));
	const sortedTerms = [...lexiconMap.keys()].toSorted((a, b) => b.length - a.length);
	const lexiconPattern =
		sortedTerms.length === 0
			? null
			: new RegExp(
					`(?<![A-Za-z0-9-])(${sortedTerms.map(escapeRegExp).join('|')})(?![A-Za-z0-9-])`,
					'g'
				);

	let ssmlBody = '';
	const plainToSsmlOffset = Array.from<number>({ length: plainText.length + 1 });
	const lexiconSpans: CompiledLexiconSpan[] = [];
	let cursor = 0;

	const appendEscapedSlice = (start: number, end: number) => {
		for (let index = start; index < end; index += 1) {
			plainToSsmlOffset[index] = bodyStartOffset + ssmlBody.length;
			ssmlBody += escapeXmlText(plainText[index]!);
		}
	};

	if (lexiconPattern !== null) {
		for (const match of plainText.matchAll(lexiconPattern)) {
			const matchStart = match.index ?? 0;
			const term = match[0];
			const alias = lexiconMap.get(term);
			if (alias === undefined) continue;
			appendEscapedSlice(cursor, matchStart);
			const ssmlStart = bodyStartOffset + ssmlBody.length;
			// DragonHD voices reject SSML <sub> tags with textOffset -1. Emit plain spoken text and map spans back for captions.
			const spokenText = escapeXmlText(alias);
			for (let offset = matchStart; offset < matchStart + term.length; offset += 1) {
				plainToSsmlOffset[offset] = ssmlStart;
			}
			ssmlBody += spokenText;
			const ssmlEnd = bodyStartOffset + ssmlBody.length;
			lexiconSpans.push({
				plainStart: matchStart,
				plainEnd: matchStart + term.length,
				ssmlStart,
				ssmlEnd,
				displayText: term
			});
			cursor = matchStart + term.length;
		}
	}

	appendEscapedSlice(cursor, plainText.length);
	plainToSsmlOffset[plainText.length] = bodyStartOffset + ssmlBody.length;
	return { ssmlBody, plainToSsmlOffset, lexiconSpans };
}

function formatProsodyRate(speed: number): string {
	const deltaPercent = Math.round((speed - 1) * 100);
	return `${deltaPercent >= 0 ? '+' : ''}${deltaPercent}%`;
}

export function compileNarrationScript(options: {
	script: string;
	voice?: string;
	speed?: number;
	lexicon?: readonly PronunciationLexiconEntry[];
}): CompiledNarrationScript {
	const voice = options.voice?.trim() || AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE;
	if (options.speed !== undefined && (options.speed < 0.25 || options.speed > 4)) {
		throw new Error('Narration speed must be between 0.25 and 4');
	}

	const { plainText, rawBeats } = stripScriptBeatMarkers(options.script);
	const useProsody = options.speed !== undefined && options.speed !== 1;
	const voicePrefix = `<speak version="1.0" xmlns="http://www.w3.org/2001/10/synthesis" xml:lang="en-US"><voice name="${escapeXmlAttr(voice)}">`;
	const prosodyPrefix = useProsody ? `<prosody rate="${formatProsodyRate(options.speed!)}">` : '';
	const prefix = `${voicePrefix}${prosodyPrefix}`;
	const suffix = `${useProsody ? '</prosody>' : ''}</voice></speak>`;

	const { ssmlBody, plainToSsmlOffset, lexiconSpans } = buildSsmlBody(
		plainText,
		options.lexicon ?? KEEPPEEK_PRONUNCIATION_LEXICON,
		prefix.length
	);
	const ssml = `${prefix}${ssmlBody}${suffix}`;
	const beats = rawBeats.map((beat) => ({
		id: beat.id,
		plainTextOffset: beat.plainTextOffset,
		ssmlOffset: plainToSsmlOffset[beat.plainTextOffset] ?? prefix.length + ssmlBody.length
	}));

	return {
		voice,
		...(options.speed === undefined ? {} : { speed: options.speed }),
		plainText,
		ssml,
		ssmlBodyStartOffset: prefix.length,
		beats,
		lexiconSpans
	};
}

export function ticksToMilliseconds(ticks: number): number {
	if (!Number.isFinite(ticks) || ticks < 0) return 0;
	return Math.round(ticks / AZURE_SPEECH_TICKS_PER_MS);
}

function normalizeBoundariesForCaptions(
	compiled: CompiledNarrationScript,
	rawBoundaries: readonly RawWordBoundaryEvent[],
	usesSsmlOffsets: boolean
): ResolvedWordBoundary[] {
	const normalized: ResolvedWordBoundary[] = [];
	let activeSpanIndex = -1;

	for (const boundary of rawBoundaries) {
		if (boundary.boundaryType === 'sentence') continue;
		const startMs = ticksToMilliseconds(boundary.audioOffsetTicks);
		const durationMs = ticksToMilliseconds(boundary.durationTicks);
		const spanIndex = usesSsmlOffsets
			? compiled.lexiconSpans.findIndex(
					(span) => boundary.textOffset >= span.ssmlStart && boundary.textOffset < span.ssmlEnd
				)
			: compiled.lexiconSpans.findIndex(
					(span) => boundary.textOffset >= span.plainStart && boundary.textOffset < span.plainEnd
				);

		if (spanIndex !== -1) {
			const span = compiled.lexiconSpans[spanIndex]!;
			const possessiveMatch = boundary.text.match(/(['’]s)$/u);
			if (spanIndex === activeSpanIndex && normalized.length > 0) {
				const previous = normalized[normalized.length - 1]!;
				const mergedEndMs = Math.max(previous.startMs + previous.durationMs, startMs + durationMs);
				previous.durationMs = Math.max(1, mergedEndMs - previous.startMs);
				if (possessiveMatch && !previous.text.endsWith(possessiveMatch[1]!)) {
					previous.text += possessiveMatch[1]!;
				}
				continue;
			}
			activeSpanIndex = spanIndex;
			normalized.push({
				text:
					possessiveMatch && !span.displayText.endsWith(possessiveMatch[1]!)
						? `${span.displayText}${possessiveMatch[1]!}`
						: span.displayText,
				startMs,
				durationMs: Math.max(1, durationMs),
				textOffset: span.plainStart,
				boundaryType: 'word'
			});
			continue;
		}

		activeSpanIndex = -1;
		normalized.push({
			text: boundary.text,
			startMs,
			durationMs,
			textOffset: boundary.textOffset,
			boundaryType: boundary.boundaryType
		});
	}

	return normalized;
}

export function resolveBeatTimestamps(
	compiled: CompiledNarrationScript,
	rawBoundaries: readonly RawWordBoundaryEvent[],
	totalAudioDurationMs: number
): { beats: Record<string, number>; wordBoundaries: ResolvedWordBoundary[] } {
	const spokenBoundaries = rawBoundaries
		.filter((boundary) => boundary.boundaryType === 'word' && boundary.textOffset >= 0)
		.toSorted((left, right) => left.audioOffsetTicks - right.audioOffsetTicks);
	const usesSsmlOffsets =
		spokenBoundaries.length > 0 &&
		spokenBoundaries.every((boundary) => boundary.textOffset >= compiled.ssmlBodyStartOffset);

	const beats: Record<string, number> = {};
	for (const beat of compiled.beats) {
		const targetOffset = usesSsmlOffsets ? beat.ssmlOffset : beat.plainTextOffset;
		const matchedWord = spokenBoundaries.find((boundary) => boundary.textOffset >= targetOffset);
		beats[beat.id] =
			matchedWord === undefined
				? Math.max(0, Math.round(totalAudioDurationMs))
				: ticksToMilliseconds(matchedWord.audioOffsetTicks);
	}

	return {
		beats,
		wordBoundaries: normalizeBoundariesForCaptions(compiled, rawBoundaries, usesSsmlOffsets)
	};
}

export function createNarrationCacheKey(compiled: CompiledNarrationScript): string {
	return createHash('sha256')
		.update(
			JSON.stringify({
				schemaVersion: 1,
				provider: 'azure-speech',
				voice: compiled.voice,
				speed: compiled.speed ?? 1,
				ssml: compiled.ssml
			})
		)
		.digest('hex');
}

function mapSdkBoundaryType(
	boundaryType: sdk.SpeechSynthesisBoundaryType
): 'word' | 'punctuation' | 'sentence' {
	if (boundaryType === sdk.SpeechSynthesisBoundaryType.Punctuation) return 'punctuation';
	if (boundaryType === sdk.SpeechSynthesisBoundaryType.Sentence) return 'sentence';
	return 'word';
}

export function createAzureSpeechSdkTransport(): AzureSpeechSynthesisTransport {
	return async (request) => {
		const speechConfig =
			request.config.authentication.kind === 'entra-token'
				? sdk.SpeechConfig.fromAuthorizationToken(
						formatEntraSpeechAuthorizationToken(
							request.config.authentication.resourceId,
							request.config.authentication.authToken
						),
						request.config.region
					)
				: sdk.SpeechConfig.fromSubscription(
						request.config.authentication.subscriptionKey,
						request.config.region
					);

		speechConfig.speechSynthesisVoiceName = request.voice;
		speechConfig.speechSynthesisOutputFormat =
			sdk.SpeechSynthesisOutputFormat.Riff48Khz16BitMonoPcm;
		speechConfig.setProperty(sdk.PropertyId.SpeechServiceResponse_RequestWordBoundary, 'true');

		const synthesizer = new sdk.SpeechSynthesizer(speechConfig, null);
		const wordBoundaries: RawWordBoundaryEvent[] = [];
		synthesizer.wordBoundary = (_sender, event) => {
			wordBoundaries.push({
				text: event.text,
				textOffset: event.textOffset,
				audioOffsetTicks: event.audioOffset,
				durationTicks: event.duration,
				boundaryType: mapSdkBoundaryType(event.boundaryType)
			});
		};

		let timeoutHandle: ReturnType<typeof setTimeout> | undefined;
		try {
			const result = await new Promise<sdk.SpeechSynthesisResult>((resolveResult, rejectResult) => {
				timeoutHandle = setTimeout(() => {
					rejectResult(new Error(`Azure Speech synthesis timed out after ${request.timeoutMs}ms`));
				}, request.timeoutMs);
				synthesizer.speakSsmlAsync(
					request.ssml,
					(synthesisResult) => resolveResult(synthesisResult),
					(errorMessage) =>
						rejectResult(new Error(`Azure Speech synthesis failed: ${errorMessage}`))
				);
			});

			if (result.reason !== sdk.ResultReason.SynthesizingAudioCompleted) {
				throw new Error(
					`Azure Speech synthesis did not complete (reason ${result.reason}): ${result.errorDetails || 'unknown error'}`
				);
			}
			const audioData = new Uint8Array(result.audioData);
			if (audioData.byteLength === 0) {
				throw new Error('Azure Speech synthesis returned empty audio');
			}
			return { audioData, audioDurationTicks: result.audioDuration, wordBoundaries };
		} finally {
			if (timeoutHandle !== undefined) clearTimeout(timeoutHandle);
			await new Promise<void>((resolveClose) => {
				synthesizer.close(
					() => resolveClose(),
					() => resolveClose()
				);
			});
			speechConfig.close();
		}
	};
}

async function readCachedNarration(
	cacheDir: string,
	cacheKey: string,
	compiled: CompiledNarrationScript
): Promise<SynthesizedAzureSpeechResult | null> {
	const metadataPath = join(cacheDir, `${cacheKey}.json`);
	const wavPath = join(cacheDir, `${cacheKey}.wav`);
	try {
		const rawMetadata = JSON.parse(await readFile(metadataPath, 'utf8')) as CachedNarrationMetadata;
		if (rawMetadata.schemaVersion !== 1 || rawMetadata.cacheKey !== cacheKey) return null;
		const audio = new Uint8Array(await readFile(wavPath));
		if (audio.byteLength !== rawMetadata.audioBytes) return null;
		const actualSha = createHash('sha256').update(audio).digest('hex');
		if (actualSha !== rawMetadata.audioSha256) return null;
		return {
			audio,
			audioSha256: actualSha,
			durationMs: rawMetadata.durationMs,
			sampleRateHz: rawMetadata.sampleRateHz,
			cacheHit: true,
			cacheKey,
			compiled,
			beats: rawMetadata.beats,
			wordBoundaries: rawMetadata.wordBoundaries
		};
	} catch {
		return null;
	}
}

async function writeCachedNarration(
	cacheDir: string,
	result: SynthesizedAzureSpeechResult
): Promise<void> {
	await mkdir(cacheDir, { recursive: true });
	const metadata: CachedNarrationMetadata = {
		schemaVersion: 1,
		cacheKey: result.cacheKey,
		voice: result.compiled.voice,
		audioSha256: result.audioSha256,
		audioBytes: result.audio.byteLength,
		durationMs: result.durationMs,
		sampleRateHz: result.sampleRateHz,
		plainText: result.compiled.plainText,
		beats: result.beats,
		wordBoundaries: result.wordBoundaries
	};
	await writeFile(join(cacheDir, `${result.cacheKey}.wav`), result.audio);
	await writeFile(
		join(cacheDir, `${result.cacheKey}.json`),
		`${JSON.stringify(metadata, null, 2)}\n`
	);
}

export async function synthesizeAzureSpeechNarration(options: {
	script: string;
	voice?: string;
	speed?: number;
	config: AzureSpeechTtsConfig;
	cacheDir?: string;
	timeoutMs?: number;
	transport?: AzureSpeechSynthesisTransport;
}): Promise<SynthesizedAzureSpeechResult> {
	const compiled = compileNarrationScript({
		script: options.script,
		voice: options.voice,
		speed: options.speed
	});
	const cacheKey = createNarrationCacheKey(compiled);
	const effectiveCacheDir = options.cacheDir ?? options.config.cacheDir;

	if (effectiveCacheDir !== undefined) {
		const cached = await readCachedNarration(effectiveCacheDir, cacheKey, compiled);
		if (cached !== null) return cached;
	}

	const transport = options.transport ?? createAzureSpeechSdkTransport();
	const response = await transport({
		ssml: compiled.ssml,
		voice: compiled.voice,
		config: options.config,
		timeoutMs: options.timeoutMs ?? DEFAULT_SYNTHESIS_TIMEOUT_MS
	});
	if (response.audioData.byteLength === 0) {
		throw new Error('Azure Speech synthesis returned empty audio');
	}

	const durationMs = Math.max(1, ticksToMilliseconds(response.audioDurationTicks));
	const { beats, wordBoundaries } = resolveBeatTimestamps(
		compiled,
		response.wordBoundaries,
		durationMs
	);
	const audioSha256 = createHash('sha256').update(response.audioData).digest('hex');
	const result: SynthesizedAzureSpeechResult = {
		audio: response.audioData,
		audioSha256,
		durationMs,
		sampleRateHz: AZURE_SPEECH_SAMPLE_RATE_HZ,
		cacheHit: false,
		cacheKey,
		compiled,
		beats,
		wordBoundaries
	};

	if (effectiveCacheDir !== undefined) {
		await writeCachedNarration(effectiveCacheDir, result);
	}
	return result;
}
