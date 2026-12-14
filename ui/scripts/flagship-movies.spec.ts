import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
	overviewKeepPeekTourMovie,
	overviewKeepPeekTourStory
} from '../demo/movies/overview-keeppeek-tour.movie';
import {
	evaluatePublicDemoReachability,
	isTransientPublicCameraConsoleError,
	MIN_REACHABLE_PUBLIC_DEMO_CAMERAS,
	parseOfflineFallbackFlag,
	publicDemoWizardStory,
	type PublicDemoReachabilitySample
} from '../demo/public-demo-wizard.story';
import {
	PYTHON_AI_DISPLAY_COMMAND,
	PYTHON_AI_INFOGRAPHICS,
	PYTHON_AI_LICENSING_CALLOUTS,
	pythonAiDetectionStory,
	resolvePythonDetectorLaunchSpec
} from '../demo/python-ai-detection.story';
import { PUBLIC_DEMO_CAMERAS } from '../src/lib/public-demo-cameras';
import { compileNarrationScript } from '../src/lib/server/storybook/azure-speech-tts';
import type { DemoNarrationManifest } from '../src/lib/server/storybook/demo-narration';
import {
	BROADCAST_VOICE_AUDIO_FILTER,
	NARRATED_DEMO_AUDIO_BITRATE,
	NARRATED_DEMO_FRAME_RATE
} from '../src/lib/server/storybook/demo-video';
import {
	createDemoWebVtt,
	DEFAULT_AZURE_SPEECH_VOICE,
	demoAssetId,
	extractScriptBeatIds,
	validateStoryScenarioMetadata
} from '../src/lib/storybook/demo';
import { resolveActionSchedule } from './demo-director';
import {
	buildFlagshipCaptions,
	buildFlagshipEditBundle,
	clampSceneClipsToProbedDurations,
	createSilentAudioWavArgs,
	FLAGSHIP_MOVIE_SPECS,
	FLAGSHIP_OUTPUT_HEIGHT,
	FLAGSHIP_OUTPUT_WIDTH,
	FLAGSHIP_STORIES,
	parseFlagshipCliArgs,
	renderBrandedSlateHtml,
	resolveFlagshipMovie
} from './render-flagship-movies';

const repoRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)));

describe('flagship marketing movies metadata and beat contracts', () => {
	it('validates all 3 flagship stories with Andrew DragonHD continuous scripts and full beat coverage', () => {
		expect(FLAGSHIP_STORIES).toHaveLength(3);
		const seenAssetIds = new Set<string>();
		const seenStoryIds = new Set<string>();

		for (const story of FLAGSHIP_STORIES) {
			expect(validateStoryScenarioMetadata(story)).toEqual([]);
			const assetId = demoAssetId(story);
			expect(seenAssetIds.has(assetId)).toBe(false);
			expect(seenStoryIds.has(story.storyId)).toBe(false);
			seenAssetIds.add(assetId);
			seenStoryIds.add(story.storyId);

			const demo = story.demo!;
			expect(demo.viewport.width % 2).toBe(0);
			expect(demo.viewport.height % 2).toBe(0);
			expect(demo.posterAtMs).toBeDefined();
			expect(demo.posterAtMs!).toBeGreaterThanOrEqual(0);
			expect(demo.posterAtMs!).toBeLessThan(demo.durationMs);
			expect(demo.narration?.provider).toBe('azure-speech');
			expect(demo.narration?.voice).toBe(DEFAULT_AZURE_SPEECH_VOICE);
			expect(demo.narration?.script).toBeDefined();

			const script = demo.narration!.script!;
			const extraction = extractScriptBeatIds(script);
			expect(extraction.invalidMarkers).toEqual([]);
			expect(extraction.duplicateBeatIds).toEqual([]);
			expect(extraction.beatIds.length).toBeGreaterThanOrEqual(5);

			const compiled = compileNarrationScript({ script, voice: demo.narration!.voice });
			expect(compiled.beats.map((beat) => beat.id)).toEqual(extraction.beatIds);
			expect(compiled.plainText).not.toContain('[[beat:');

			// Every declared beat in the spoken script must drive at least one director action.
			const referencedBeats = new Set(
				demo.actions
					.map((action) => action.beat)
					.filter((beat): beat is string => beat !== undefined)
			);
			for (const beatId of extraction.beatIds) {
				expect(referencedBeats.has(beatId)).toBe(true);
			}

			// Verify both silent schedule and synthetic voice-led beat schedule resolve monotonically.
			expect(resolveActionSchedule(demo.actions).length).toBe(demo.actions.length);
			const syntheticBeats = Object.fromEntries(
				extraction.beatIds.map((beatId, index) => [beatId, (index + 1) * 15_000])
			);
			const minSpacingBeats = Object.fromEntries(
				extraction.beatIds.map((beatId, index) => [beatId, index * 20_000 + 2_000])
			);
			expect(Object.keys(syntheticBeats)).toEqual(extraction.beatIds);
			expect(resolveActionSchedule(demo.actions, minSpacingBeats)).toHaveLength(
				demo.actions.length
			);

			const vtt = createDemoWebVtt(demo);
			expect(vtt.startsWith('WEBVTT\n\n')).toBe(true);
		}

		expect([...seenAssetIds]).toEqual([
			'overview.desktop.keeppeek-tour',
			'cameras.desktop.public-demo-wizard',
			'events.desktop.python-ai-detection'
		]);
	});
});

describe('Movie 1 hero multi-scene edit-list math and FFmpeg assembly', () => {
	it('calculates exact 110s 30fps timeline with J-cuts, xfade dissolves, ducked bed, and -16 LUFS mastering', () => {
		const probed = new Map<string, number>([
			['peek.desktop.live-wall', 45_000],
			['cameras.desktop.public-demo-wizard', 85_000],
			['viewer.desktop.digital-zoom', 15_500],
			['events.desktop.search-review', 23_500],
			['share.desktop.guest-review', 21_500],
			['home-assistant.desktop.card', 33_000],
			['integrations.desktop.homekit', 20_000],
			['events.desktop.python-ai-detection', 92_000],
			['integrations.desktop.mcp', 20_000]
		]);

		const tourText = [
			overviewKeepPeekTourStory.demo.purpose,
			overviewKeepPeekTourStory.demo.narration.script,
			...overviewKeepPeekTourStory.demo.captions.map((caption) => caption.text)
		]
			.join(' ')
			.toLowerCase();
		expect(tourText).not.toContain('scrub');
		expect(tourText).not.toContain('export');
		expect(tourText).not.toContain('paid for');
		expect(tourText).not.toMatch(/\b(reolink|tapo|hikvision|dahua)\b/i);
		expect(overviewKeepPeekTourStory.demo.narration.script).toContain('RTSP, ONVIF, and Baichuan');

		const clips = clampSceneClipsToProbedDurations(
			overviewKeepPeekTourMovie.scenes,
			probed,
			(sourceAssetId) => `/assets/${sourceAssetId}.mp4`
		);
		expect(clips).toHaveLength(overviewKeepPeekTourMovie.scenes.length);

		const bundle = buildFlagshipEditBundle({
			movie: overviewKeepPeekTourMovie,
			clips,
			narrationAudioPath: '/narration/overview.wav',
			outputPath: '/assets/overview.desktop.keeppeek-tour.mp4',
			posterPath: '/assets/overview.desktop.keeppeek-tour.jpg',
			introSlateImagePath: '/tmp/intro.png',
			outroSlateImagePath: '/tmp/outro.png',
			backgroundBed: { audioPath: '/audio/ambient-bed.wav' }
		});

		expect(bundle.plan.frameRate).toBe(NARRATED_DEMO_FRAME_RATE);
		expect(bundle.plan.outputFrameCount).toBe(3_300);
		expect(bundle.plan.outputDurationMs).toBe(110_000);
		expect(bundle.plan.narrationDelayMs).toBe(400);
		expect(bundle.posterAtMs).toBe(10_500);

		const filterIndex = bundle.muxArgs.indexOf('-filter_complex');
		expect(filterIndex).toBeGreaterThan(-1);
		const filterGraph = bundle.muxArgs[filterIndex + 1]!;
		expect(filterGraph).toContain(`scale=${FLAGSHIP_OUTPUT_WIDTH}:${FLAGSHIP_OUTPUT_HEIGHT}`);
		expect(filterGraph).toContain('xfade=transition=fade');
		expect(filterGraph).toContain('adelay=400|400');
		expect(filterGraph).toContain(BROADCAST_VOICE_AUDIO_FILTER);
		expect(filterGraph).toContain('sidechaincompress=');
		expect(bundle.muxArgs).toContain(NARRATED_DEMO_AUDIO_BITRATE);
		expect(bundle.muxArgs).toContain('libx264');
		expect(bundle.muxArgs).toContain('aac');
		expect(bundle.muxArgs).toContain('+faststart');

		expect(bundle.posterArgs).toEqual(
			expect.arrayContaining([
				'-ss',
				'10.500',
				'/assets/overview.desktop.keeppeek-tour.mp4',
				'/assets/overview.desktop.keeppeek-tour.jpg'
			])
		);
	});

	it('clamps short source clips cleanly and rejects missing or unusable clips', () => {
		const singleScene = [overviewKeepPeekTourMovie.scenes[2]!];
		const clamped = clampSceneClipsToProbedDurations(
			singleScene,
			new Map([['cameras.desktop.public-demo-wizard', 12_000]]),
			(id) => `/assets/${id}.mp4`
		);
		expect(clamped[0]!.startMs).toBe(0);
		expect(clamped[0]!.endMs).toBe(12_000);

		const extended = clampSceneClipsToProbedDurations(
			[
				{
					id: 'seg-1',
					label: 'Segment 1',
					sourceAssetId: 'events.desktop.python-ai-detection',
					beat: 'highlight-api',
					startMs: 0,
					endMs: 16_000,
					transition: 'cut'
				},
				{
					id: 'seg-2',
					label: 'Segment 2',
					sourceAssetId: 'events.desktop.python-ai-detection',
					beat: 'show-infographics',
					startMs: 16_000,
					endMs: 92_000,
					transition: 'xfade',
					transitionDurationMs: 200
				}
			],
			new Map([['events.desktop.python-ai-detection', 98_500]]),
			(id) => `/assets/${id}.mp4`,
			{ extendLastSceneToProbedDuration: true }
		);
		expect(extended[0]!.endMs).toBe(16_000);
		expect(extended[1]!.endMs).toBe(98_500);

		expect(() =>
			clampSceneClipsToProbedDurations(singleScene, new Map(), (id) => `/assets/${id}.mp4`)
		).toThrow('Missing probed source clip duration');

		expect(() =>
			clampSceneClipsToProbedDurations(
				singleScene,
				new Map([['cameras.desktop.public-demo-wizard', 300]]),
				(id) => `/assets/${id}.mp4`
			)
		).toThrow('is too short');
	});

	it('parses CLI flags, escapes slate HTML safely, and builds shifted phrase-wrapped captions', () => {
		const defaultCli = parseFlagshipCliArgs([]);
		expect(defaultCli.assetIds).toEqual(['overview.desktop.keeppeek-tour']);
		expect(defaultCli.dryRun).toBe(false);

		const allCli = parseFlagshipCliArgs([
			'--all',
			'--dry-run',
			'--no-slates',
			'--assets-dir',
			'out',
			'--silent-dir',
			'silent-out'
		]);
		expect(allCli.assetIds).toEqual(FLAGSHIP_MOVIE_SPECS.map((movie) => movie.assetId));
		expect(allCli.dryRun).toBe(true);
		expect(allCli.renderSlates).toBe(false);
		expect(allCli.silentDir?.endsWith('silent-out')).toBe(true);
		expect(() => parseFlagshipCliArgs(['--all', '--narration-manifest', 'm.json'])).toThrow(
			'single movie'
		);
		expect(() => resolveFlagshipMovie('unknown.movie')).toThrow('Unknown flagship movie');

		const html = renderBrandedSlateHtml(
			{
				badge: 'A & B',
				title: '<KeepPeek>',
				subtitle: 'Fast "Rust" NVR',
				durationMs: 2_000
			},
			'intro',
			'overview.desktop.keeppeek-tour'
		);
		expect(html).toContain('A &amp; B');
		expect(html).toContain('&lt;KeepPeek&gt;');
		expect(html).toContain('Fast &quot;Rust&quot; NVR');

		expect(createSilentAudioWavArgs(5_000, '/tmp/silent.wav')).toContain('5.000');
		expect(() => createSilentAudioWavArgs(0, '/tmp/silent.wav')).toThrow('positive integer');

		const manifest: DemoNarrationManifest = {
			schemaVersion: 1,
			mode: 'continuous',
			provider: 'azure-speech',
			storyId: overviewKeepPeekTourStory.storyId,
			scenarioId: overviewKeepPeekTourStory.paper.scenarioId,
			commitSha: 'abc123',
			generatedAt: '2026-12-13T00:00:00.000Z',
			deployment: 'azure-speech:eastus',
			voice: DEFAULT_AZURE_SPEECH_VOICE,
			wordBoundaries: [
				{ text: 'Meet', startMs: 100, durationMs: 200, textOffset: 0, boundaryType: 'word' },
				{ text: 'KeepPeek.', startMs: 320, durationMs: 400, textOffset: 5, boundaryType: 'word' }
			],
			cues: []
		};
		const phraseVtt = buildFlagshipCaptions({
			story: overviewKeepPeekTourStory,
			plan: {
				frameRate: 30,
				outputDurationMs: 110_000,
				outputFrameCount: 3_300,
				narrationDelayMs: 400
			},
			narrationManifest: manifest
		});
		expect(phraseVtt).toContain('00:00:00.500 --> 00:00:01.120');
		expect(phraseVtt).toContain('Meet KeepPeek.');
	});
});

describe('Movie 2 public RTSP demo wizard CI resilience guard', () => {
	function makeSamples(okCount: number): PublicDemoReachabilitySample[] {
		return PUBLIC_DEMO_CAMERAS.map((camera, index) => ({
			camera,
			ok: index < okCount,
			elapsedMs: index < okCount ? 420 : 5_000,
			attempts: index < okCount ? 1 : 2,
			detail: index < okCount ? 'H264 PT=96, 3 RTP packets' : 'TCP connect timed out'
		}));
	}

	it('uses live public streams at or above the 2-stream reachability boundary', () => {
		expect(MIN_REACHABLE_PUBLIC_DEMO_CAMERAS).toBe(2);
		expect(PUBLIC_DEMO_CAMERAS).toHaveLength(5);

		const atBoundary = evaluatePublicDemoReachability(makeSamples(2), {
			offlineFallbackAllowed: false
		});
		expect(atBoundary.mode).toBe('live-public-streams');
		expect(atBoundary.reachableCameras).toHaveLength(2);
		expect(atBoundary.unreachableCameras).toHaveLength(3);

		const allLive = evaluatePublicDemoReachability(makeSamples(5), {
			offlineFallbackAllowed: false
		});
		expect(allLive.mode).toBe('live-public-streams');
		expect(allLive.reachableCameras).toHaveLength(5);
	});

	it('switches cleanly to offline fallback when allowed or forced, and fails clearly when disallowed', () => {
		const fallback = evaluatePublicDemoReachability(makeSamples(1), {
			offlineFallbackAllowed: true
		});
		expect(fallback.mode).toBe('offline-fallback');
		expect(fallback.reachableCameras).toHaveLength(1);

		const forced = evaluatePublicDemoReachability(makeSamples(5), {
			offlineFallbackAllowed: true,
			forceOfflineFallback: true
		});
		expect(forced.mode).toBe('offline-fallback');

		expect(() =>
			evaluatePublicDemoReachability(makeSamples(1), { offlineFallbackAllowed: false })
		).toThrow('--offline-fallback');

		expect(() =>
			evaluatePublicDemoReachability(makeSamples(5), {
				offlineFallbackAllowed: true,
				minimumReachable: 0
			})
		).toThrow('positive integer');

		expect(parseOfflineFallbackFlag(['--offline-fallback'], {})).toBe(true);
		expect(parseOfflineFallbackFlag([], { KEEPPEEK_DEMO_OFFLINE_FALLBACK: '1' })).toBe(true);
		expect(parseOfflineFallbackFlag([], {})).toBe(false);
		expect(publicDemoWizardStory.demo.narration.script).toContain('Slovakia');
		expect(publicDemoWizardStory.demo.narration.script).toContain('San Diego');

		const publicIps = new Set(PUBLIC_DEMO_CAMERAS.map((camera) => camera.ip));
		expect(
			isTransientPublicCameraConsoleError(
				'Unable to configure shared live view Error: Camera 132.239.12.145 has no live source session.\n    at LivePeer.subscribeTrack',
				'live-public-streams',
				publicIps
			)
		).toBe(true);
		expect(
			isTransientPublicCameraConsoleError(
				'Unable to configure shared live view Error: Camera 132.239.12.145 has no live source session.',
				'offline-fallback',
				publicIps
			)
		).toBe(false);
		expect(
			isTransientPublicCameraConsoleError(
				'Unable to configure shared live view Error: Camera 192.0.2.10 has no live source session.',
				'live-public-streams',
				publicIps
			)
		).toBe(false);
		expect(
			isTransientPublicCameraConsoleError(
				'TypeError: Cannot read properties of undefined',
				'live-public-streams',
				publicIps
			)
		).toBe(false);
	});
});

describe('Movie 3 Python AI detection licensing, PTZ launch spec, and verified infographics', () => {
	it('enforces explicit AGPL-3.0-only example, upstream YOLO, and MIT public API licensing callouts', () => {
		const script = pythonAiDetectionStory.demo.narration.script;
		expect(script).toContain('examples/object_detection_service');
		expect(script).toContain('reference example code');
		expect(script).toContain('not a production detector');
		expect(script).toContain('AGPL-3.0-only');
		expect(script).toContain('Ultralytics YOLO');
		expect(script).toContain('Enterprise');
		expect(script).toContain('MIT-licensed public API');
		expect(script).toContain('ptz-mode mimic');
		expect(PYTHON_AI_LICENSING_CALLOUTS.exampleLicense).toBe('AGPL-3.0-only');
		expect(PYTHON_AI_LICENSING_CALLOUTS.publicApiLicense).toBe('MIT');
		expect(PYTHON_AI_DISPLAY_COMMAND).toContain('--stream sub --model yolo11n.pt --ptz-mode mimic');
	});

	it('resolves deterministic CI fake detector by default and opt-in Ultralytics when KEEPPEEK_E2E_MODEL is set', () => {
		const ciSpec = resolvePythonDetectorLaunchSpec({
			serverUrl: 'http://127.0.0.1:4322',
			sourceId: '192.0.2.10',
			environment: {},
			supportsPtzModeFlag: true
		});
		expect(ciSpec.detector).toBe('fake');
		expect(ciSpec.args).toContain('--stream');
		expect(ciSpec.args[ciSpec.args.indexOf('--stream') + 1]).toBe('main');
		expect(ciSpec.args).toContain('--detector');
		expect(ciSpec.args).toContain('fake');
		expect(ciSpec.args).toContain('--ptz-mode');
		expect(ciSpec.args).toContain('mimic');

		const withoutPtz = resolvePythonDetectorLaunchSpec({
			serverUrl: 'http://127.0.0.1:4322',
			sourceId: '192.0.2.10',
			environment: { KEEPPEEK_E2E_MODEL: '/tmp/yolo11n.pt' },
			supportsPtzModeFlag: false
		});
		expect(withoutPtz.detector).toBe('ultralytics');
		expect(withoutPtz.model).toBe('/tmp/yolo11n.pt');
		expect(withoutPtz.args).not.toContain('--ptz-mode');

		expect(() =>
			resolvePythonDetectorLaunchSpec({
				serverUrl: '',
				sourceId: '192.0.2.10',
				environment: {},
				supportsPtzModeFlag: false
			})
		).toThrow('serverUrl');
	});

	it('verifies both external-analysis infographic PNGs exist with valid PNG headers', async () => {
		expect(PYTHON_AI_INFOGRAPHICS).toHaveLength(2);
		for (const graphic of PYTHON_AI_INFOGRAPHICS) {
			const bytes = await readFile(resolve(repoRoot, graphic.relativePath));
			expect(bytes.byteLength).toBeGreaterThan(10_000);
			expect(bytes[0]).toBe(0x89);
			expect(bytes[1]).toBe(0x50);
			expect(bytes[2]).toBe(0x4e);
			expect(bytes[3]).toBe(0x47);
		}
	});
});

describe('book/src/demo-videos.md showcase gallery integrity', () => {
	const expectedAssetIds = [
		'overview.desktop.keeppeek-tour',
		'cameras.desktop.public-demo-wizard',
		'events.desktop.python-ai-detection',
		'setup.desktop.first-run',
		'cameras.desktop.add-wizard',
		'cameras.desktop.catalog-guided-setup',
		'settings.desktop.access',
		'camera.desktop.details-ptz',
		'peek.desktop.live-wall',
		'peek.desktop.layout-editor',
		'peek.desktop.history-keep',
		'viewer.desktop.digital-zoom',
		'keep.desktop.timeline-export',
		'events.desktop.search-review',
		'share.desktop.guest-review',
		'health.desktop.triage-diagnosis',
		'cameras.desktop.fleet-config',
		'settings.desktop.config-zip',
		'recordings.desktop.maintenance',
		'settings.desktop.notifications-mqtt',
		'home-assistant.desktop.card',
		'integrations.desktop.homekit',
		'integrations.desktop.mcp',
		'integrations.desktop.agent-mcp-setup',
		'settings.desktop.logs-diagnostics'
	] as const;

	it('publishes all 25 showcase videos with poster, MP4, VTT, 8.0x digital zoom text, and CC attributions', async () => {
		const gallery = await readFile(resolve(repoRoot, 'book/src/demo-videos.md'), 'utf8');
		const baseUrl = 'https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets';

		expect(gallery).toContain('## Featured videos');
		expect(gallery).not.toContain('Audio-paced 1080p');
		expect(gallery).not.toContain('Storybook interactive');
		expect(gallery).not.toContain('intentionally omit embedded UI walkthroughs');
		expect(gallery).toContain('1.0x` to `8.0x');
		expect(gallery).not.toContain('1.0x` to `4.0x');
		expect(gallery).toContain('intel-iot-devkit/sample-videos');
		expect(gallery).toContain('CC-BY-4.0');
		expect(gallery).toContain('Big Buck Bunny');
		expect(gallery).toContain('AGPL-3.0-only');
		expect(gallery).toContain('MIT');

		for (const assetId of expectedAssetIds) {
			expect(gallery).toContain(`poster="${baseUrl}/${assetId}.jpg"`);
			expect(gallery).toContain(`src="${baseUrl}/${assetId}.mp4"`);
			expect(gallery).toContain(`src="${baseUrl}/${assetId}.vtt"`);
		}

		const videoTags = [...gallery.matchAll(/<video\b[^>]*>/g)];
		expect(videoTags).toHaveLength(expectedAssetIds.length);
		for (const match of videoTags) {
			expect(match[0]).toContain(
				'poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/'
			);
		}
	});
});
