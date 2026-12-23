import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import {
	AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE,
	AZURE_SPEECH_TICKS_PER_MS,
	compileNarrationScript,
	createNarrationCacheKey,
	formatEntraSpeechAuthorizationToken,
	KEEPPEEK_PRONUNCIATION_LEXICON,
	loadAzureSpeechTtsConfig,
	resolveBeatTimestamps,
	synthesizeAzureSpeechNarration,
	type AzureSpeechSynthesisTransport,
	type RawWordBoundaryEvent
} from './azure-speech-tts';

const validResourceId =
	'/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/keeppeek-rg/providers/Microsoft.CognitiveServices/accounts/keeppeek-speech';

describe('Azure Speech DragonHD TTS', () => {
	it('loads Entra ID OIDC and local subscription key configurations', () => {
		const entraConfig = loadAzureSpeechTtsConfig({
			AZURE_SPEECH_REGION: 'eastus',
			AZURE_SPEECH_RESOURCE_ID: validResourceId,
			AZURE_SPEECH_AUTH_TOKEN: 'entra-jwt-token',
			DEMO_NARRATION_CACHE_DIR: '.cache/narration'
		});
		expect(entraConfig).toEqual({
			region: 'eastus',
			authentication: {
				kind: 'entra-token',
				resourceId: validResourceId,
				authToken: 'entra-jwt-token'
			},
			cacheDir: '.cache/narration'
		});
		expect(formatEntraSpeechAuthorizationToken(validResourceId, 'entra-jwt-token')).toBe(
			`aad#${validResourceId}#entra-jwt-token`
		);

		const eastUs2Config = loadAzureSpeechTtsConfig({
			AZURE_SPEECH_REGION: 'eastus2',
			AZURE_SPEECH_RESOURCE_ID: validResourceId,
			AZURE_SPEECH_AUTH_TOKEN: 'entra-jwt-token'
		});
		expect(eastUs2Config).toEqual({
			region: 'eastus2',
			authentication: {
				kind: 'entra-token',
				resourceId: validResourceId,
				authToken: 'entra-jwt-token'
			}
		});

		const keyConfig = loadAzureSpeechTtsConfig({
			AZURE_SPEECH_REGION: 'WESTEUROPE',
			AZURE_SPEECH_KEY: 'local-dev-key'
		});
		expect(keyConfig).toEqual({
			region: 'westeurope',
			authentication: { kind: 'subscription-key', subscriptionKey: 'local-dev-key' }
		});
	});

	it('rejects unsupported regions, partial Entra settings, and ambiguous credentials', () => {
		expect(() =>
			loadAzureSpeechTtsConfig({
				AZURE_SPEECH_REGION: 'centralus',
				AZURE_SPEECH_KEY: 'key'
			})
		).toThrow('AZURE_SPEECH_REGION must be one of');

		expect(() =>
			loadAzureSpeechTtsConfig({
				AZURE_SPEECH_REGION: 'eastus',
				AZURE_SPEECH_RESOURCE_ID: validResourceId
			})
		).toThrow('Set both AZURE_SPEECH_RESOURCE_ID and AZURE_SPEECH_AUTH_TOKEN');

		expect(() =>
			loadAzureSpeechTtsConfig({
				AZURE_SPEECH_REGION: 'southeastasia',
				AZURE_SPEECH_RESOURCE_ID: validResourceId,
				AZURE_SPEECH_AUTH_TOKEN: 'token',
				AZURE_SPEECH_KEY: 'key'
			})
		).toThrow('Set either Entra auth');

		expect(() =>
			loadAzureSpeechTtsConfig({
				AZURE_SPEECH_REGION: 'eastus',
				AZURE_SPEECH_RESOURCE_ID: 'not-an-arm-id',
				AZURE_SPEECH_AUTH_TOKEN: 'token'
			})
		).toThrow('Cognitive Services ARM resource ID');
	});

	it('compiles beat markers, escapes XML, and applies the pronunciation lexicon safely', () => {
		const script =
			'Meet KeepPeek & cameras. [[beat:open-wall]] Stream RTSP, WebRTC, ONVIF, PTZ, SHA-256, MQTT, Tapo, Reolink, HAP, SQLite, and TOML — what happens next? [[beat:end-card]]';
		const compiled = compileNarrationScript({ script, speed: 1.05 });

		expect(compiled.voice).toBe(AZURE_SPEECH_DRAGON_HD_ANDREW_VOICE);
		expect(compiled.plainText).toBe(
			'Meet KeepPeek & cameras. Stream RTSP, WebRTC, ONVIF, PTZ, SHA-256, MQTT, Tapo, Reolink, HAP, SQLite, and TOML — what happens next?'
		);
		expect(compiled.ssml).not.toContain('[[beat:');
		expect(compiled.ssml).not.toContain('<bookmark');
		expect(compiled.ssml).not.toContain('<sub ');
		expect(compiled.ssml).toContain('<prosody rate="+5%">');
		expect(compiled.ssml).toContain('&amp;');
		for (const entry of KEEPPEEK_PRONUNCIATION_LEXICON) {
			expect(compiled.ssml).toContain(entry.alias);
		}
		// Whole-word matching prevents HAP from rewriting "happens".
		expect(compiled.ssml).toContain('what happens next?');
		expect(compiled.beats).toHaveLength(2);
		expect(compiled.beats[0]?.id).toBe('open-wall');
		expect(compiled.plainText.slice(compiled.beats[0]!.plainTextOffset)).toMatch(/^Stream RTSP/);
		expect(compiled.ssml.slice(compiled.beats[0]!.ssmlOffset)).toMatch(/^Stream /);
		expect(compiled.beats[1]?.plainTextOffset).toBe(compiled.plainText.length);
	});

	it('maps WordBoundary ticks to exact beat timestamps and restores lexicon caption spelling', () => {
		const compiled = compileNarrationScript({
			script: "Meet KeepPeek's wall. [[beat:stream-live]] Direct RTSP video. [[beat:done]]"
		});
		const keepPeekSpan = compiled.lexiconSpans.find((span) => span.displayText === 'KeepPeek')!;
		const rtspSpan = compiled.lexiconSpans.find((span) => span.displayText === 'RTSP')!;
		const meetOffset = compiled.ssml.indexOf('Meet', compiled.ssmlBodyStartOffset);
		const wallOffset = compiled.ssml.indexOf('wall', compiled.ssmlBodyStartOffset);
		const directOffset = compiled.ssml.indexOf('Direct', compiled.ssmlBodyStartOffset);
		const videoOffset = compiled.ssml.indexOf('video', compiled.ssmlBodyStartOffset);

		const rawBoundaries: RawWordBoundaryEvent[] = [
			{
				text: 'Meet',
				textOffset: meetOffset,
				audioOffsetTicks: 100 * AZURE_SPEECH_TICKS_PER_MS,
				durationTicks: 200 * AZURE_SPEECH_TICKS_PER_MS,
				boundaryType: 'word'
			},
			{
				text: 'Keep',
				textOffset: keepPeekSpan.ssmlStart,
				audioOffsetTicks: 320 * AZURE_SPEECH_TICKS_PER_MS,
				durationTicks: 180 * AZURE_SPEECH_TICKS_PER_MS,
				boundaryType: 'word'
			},
			{
				text: "Peek's",
				textOffset: keepPeekSpan.ssmlStart + 5,
				audioOffsetTicks: 500 * AZURE_SPEECH_TICKS_PER_MS,
				durationTicks: 220 * AZURE_SPEECH_TICKS_PER_MS,
				boundaryType: 'word'
			},
			{
				text: 'wall',
				textOffset: wallOffset,
				audioOffsetTicks: 760 * AZURE_SPEECH_TICKS_PER_MS,
				durationTicks: 200 * AZURE_SPEECH_TICKS_PER_MS,
				boundaryType: 'word'
			},
			{
				text: 'Direct',
				textOffset: directOffset,
				audioOffsetTicks: 1_150 * AZURE_SPEECH_TICKS_PER_MS,
				durationTicks: 300 * AZURE_SPEECH_TICKS_PER_MS,
				boundaryType: 'word'
			},
			{
				text: 'R',
				textOffset: rtspSpan.ssmlStart,
				audioOffsetTicks: 1_500 * AZURE_SPEECH_TICKS_PER_MS,
				durationTicks: 100 * AZURE_SPEECH_TICKS_PER_MS,
				boundaryType: 'word'
			},
			{
				text: 'TSP',
				textOffset: rtspSpan.ssmlStart + 2,
				audioOffsetTicks: 1_600 * AZURE_SPEECH_TICKS_PER_MS,
				durationTicks: 250 * AZURE_SPEECH_TICKS_PER_MS,
				boundaryType: 'word'
			},
			{
				text: 'video',
				textOffset: videoOffset,
				audioOffsetTicks: 1_900 * AZURE_SPEECH_TICKS_PER_MS,
				durationTicks: 350 * AZURE_SPEECH_TICKS_PER_MS,
				boundaryType: 'word'
			}
		];

		const resolved = resolveBeatTimestamps(compiled, rawBoundaries, 2_400);
		expect(resolved.beats).toEqual({
			'stream-live': 1_150,
			done: 2_400
		});
		expect(
			resolved.wordBoundaries.map((word) => [word.text, word.startMs, word.durationMs])
		).toEqual([
			['Meet', 100, 200],
			["KeepPeek's", 320, 400],
			['wall', 760, 200],
			['Direct', 1_150, 300],
			['RTSP', 1_500, 350],
			['video', 1_900, 350]
		]);
	});

	it('caches synthesized WAV and beat timestamps by SHA-256 and recovers from cache corruption', async () => {
		const cacheDir = await mkdtemp(join(tmpdir(), 'keeppeek-speech-cache-'));
		try {
			const config = loadAzureSpeechTtsConfig({
				AZURE_SPEECH_REGION: 'eastus',
				AZURE_SPEECH_KEY: 'local-key',
				DEMO_NARRATION_CACHE_DIR: cacheDir
			});
			const audioBytes = new Uint8Array([82, 73, 70, 70, 1, 2, 3, 4]);
			const transport = vi.fn<AzureSpeechSynthesisTransport>(async (request) => ({
				audioData: audioBytes,
				audioDurationTicks: 1_800 * AZURE_SPEECH_TICKS_PER_MS,
				wordBoundaries: [
					{
						text: 'Open',
						textOffset: request.ssml.indexOf('Open'),
						audioOffsetTicks: 50 * AZURE_SPEECH_TICKS_PER_MS,
						durationTicks: 250 * AZURE_SPEECH_TICKS_PER_MS,
						boundaryType: 'word'
					},
					{
						text: 'Keep',
						textOffset: request.ssml.indexOf('Keep'),
						audioOffsetTicks: 600 * AZURE_SPEECH_TICKS_PER_MS,
						durationTicks: 300 * AZURE_SPEECH_TICKS_PER_MS,
						boundaryType: 'word'
					}
				]
			}));

			const first = await synthesizeAzureSpeechNarration({
				script: 'Open [[beat:show-keep]] Keep now.',
				config,
				transport
			});
			expect(first.cacheHit).toBe(false);
			expect(first.beats).toEqual({ 'show-keep': 600 });
			expect(first.sampleRateHz).toBe(48_000);
			expect(transport).toHaveBeenCalledTimes(1);

			const second = await synthesizeAzureSpeechNarration({
				script: 'Open [[beat:show-keep]] Keep now.',
				config,
				transport
			});
			expect(second.cacheHit).toBe(true);
			expect(second.beats).toEqual({ 'show-keep': 600 });
			expect(second.audioSha256).toBe(first.audioSha256);
			expect(transport).toHaveBeenCalledTimes(1);

			// Corrupt the cached WAV to confirm the integrity check triggers re-synthesis.
			const cacheKey = createNarrationCacheKey(first.compiled);
			await writeFile(join(cacheDir, `${cacheKey}.wav`), new Uint8Array([0, 0, 0]));
			const recovered = await synthesizeAzureSpeechNarration({
				script: 'Open [[beat:show-keep]] Keep now.',
				config,
				transport
			});
			expect(recovered.cacheHit).toBe(false);
			expect(transport).toHaveBeenCalledTimes(2);
		} finally {
			await rm(cacheDir, { recursive: true, force: true });
		}
	});
});
