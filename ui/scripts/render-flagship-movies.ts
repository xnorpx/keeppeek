import { createHash } from 'node:crypto';
import { execFileSync, spawn } from 'node:child_process';
import { access, copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { chromium, type Browser } from 'playwright';
import {
	overviewKeepPeekTourMovie,
	type FlagshipMovieSpec,
	type FlagshipSceneSpec,
	type FlagshipSlateSpec
} from '../demo/movies/overview-keeppeek-tour.movie';
import { publicDemoWizardStory } from '../demo/public-demo-wizard.story';
import { pythonAiDetectionStory } from '../demo/python-ai-detection.story';
import {
	assertDemoNarrationManifest,
	createPhraseWrappedWebVtt,
	type DemoNarrationManifest
} from '../src/lib/server/storybook/demo-narration';
import {
	assertH264AacVideo,
	assertNarrationFreezeBudget,
	computeContinuousFreezeDurationMs,
	createEditedMovieMuxArgs,
	createEditedMoviePlan,
	createFfprobeDurationArgs,
	createFfprobeStreamsArgs,
	createPosterExtractArgs,
	NARRATED_DEMO_AUDIO_SAMPLE_RATE,
	NARRATED_DEMO_FRAME_RATE,
	parseFfprobeDurationMs,
	type EditedMovieBackgroundBed,
	type EditedMovieClip,
	type EditedMovieMuxOptions,
	type EditedMoviePlan
} from '../src/lib/server/storybook/demo-video';
import {
	createDemoWebVtt,
	demoAssetId,
	validateStoryScenarioMetadata,
	type StoryScenarioMetadata
} from '../src/lib/storybook/demo';
import { RETINA_CHROMIUM_LAUNCH_ARGS } from './demo-director';

export const FLAGSHIP_OUTPUT_WIDTH = 1_920;
export const FLAGSHIP_OUTPUT_HEIGHT = 1_080;
export const MIN_SCENE_CLIP_DURATION_MS = 500;
const DURATION_TOLERANCE_MS = 180;
const MAX_FLAGSHIP_SCENES = 32;

function createSingleSourceMovieSpec(
	story: StoryScenarioMetadata,
	badge: string,
	footer: string
): FlagshipMovieSpec {
	const demo = story.demo;
	if (demo === undefined) {
		throw new Error(`Flagship story ${story.storyId} is missing demo metadata`);
	}
	const assetId = demoAssetId(story);
	const cuts =
		demo.cuts !== undefined && demo.cuts.length > 0
			? demo.cuts
			: [{ startMs: 0, endMs: demo.durationMs, transition: 'cut' as const }];
	const scenes: FlagshipSceneSpec[] = cuts.map((cut, index) => ({
		id: `${assetId}-cut-${index + 1}`,
		label: `${demo.title} segment ${index + 1}`,
		sourceAssetId: assetId,
		beat: demo.actions[index]?.beat ?? 'segment',
		startMs: cut.startMs,
		endMs: cut.endMs,
		transition: cut.transition ?? 'cut',
		...(cut.transitionDurationMs === undefined
			? {}
			: { transitionDurationMs: cut.transitionDurationMs }),
		...(cut.audioLeadInMs === undefined ? {} : { audioLeadInMs: cut.audioLeadInMs })
	}));
	return {
		assetId,
		kind: 'real-server',
		metadata: story,
		targetRuntimeMs: demo.durationMs,
		narrationDelayMs: demo.introCard?.durationMs ?? 0,
		introSlate: {
			badge,
			title: demo.introCard?.title ?? demo.title,
			subtitle: demo.introCard?.subtitle ?? demo.purpose,
			durationMs: demo.introCard?.durationMs ?? 1_400,
			transition: 'cut'
		},
		outroSlate: {
			badge: 'KEEPPEEK · LOCAL-FIRST NVR',
			title: demo.outroCard?.title ?? demo.title,
			subtitle: demo.outroCard?.subtitle ?? 'github.com/xnorpx/keeppeek',
			footer,
			durationMs: demo.outroCard?.durationMs ?? 1_800,
			transition: 'xfade',
			transitionDurationMs: 200
		},
		scenes
	};
}

export const publicDemoWizardMovie: FlagshipMovieSpec = createSingleSourceMovieSpec(
	publicDemoWizardStory,
	'ZERO-HARDWARE TRYOUT · DIRECT WEBRTC',
	'Remove demo cameras in one click when you connect your local fleet.'
);

export const pythonAiDetectionMovie: FlagshipMovieSpec = createSingleSourceMovieSpec(
	pythonAiDetectionStory,
	'AGPL-3.0-ONLY EXAMPLE · UPSTREAM YOLO AGPL/ENTERPRISE · MIT PUBLIC API',
	'Build your own detector service against api/ under any license.'
);

export const FLAGSHIP_MOVIE_SPECS: readonly FlagshipMovieSpec[] = [
	overviewKeepPeekTourMovie,
	publicDemoWizardMovie,
	pythonAiDetectionMovie
] as const;

export const FLAGSHIP_STORIES: readonly StoryScenarioMetadata[] = FLAGSHIP_MOVIE_SPECS.map(
	(movie) => movie.metadata
);

export type FlagshipCliOptions = {
	readonly assetIds: readonly string[];
	readonly assetsDir: string;
	readonly silentDir?: string;
	readonly narrationDir?: string;
	readonly narrationManifestPath?: string;
	readonly bedAudioPath?: string;
	readonly dryRun: boolean;
	readonly renderSlates: boolean;
};

export type FlagshipEditBundle = {
	readonly editOptions: EditedMovieMuxOptions;
	readonly plan: EditedMoviePlan;
	readonly muxArgs: string[];
	readonly posterArgs: string[];
	readonly posterAtMs: number;
};

export function parseFlagshipCliArgs(argv: readonly string[]): FlagshipCliOptions {
	const assetIds: string[] = [];
	let assetsDir = resolve(process.env.DEMO_OUTPUT_DIR ?? 'test-results/demo-videos/assets');
	let silentDir: string | undefined;
	let narrationDir: string | undefined;
	let narrationManifestPath: string | undefined;
	let bedAudioPath: string | undefined;
	let dryRun = false;
	let renderSlates = true;
	let selectAll = false;

	for (let index = 0; index < argv.length; index += 1) {
		const token = argv[index]!;
		if (token === '--all') {
			selectAll = true;
		} else if (token === '--dry-run') {
			dryRun = true;
		} else if (token === '--no-slates') {
			renderSlates = false;
		} else if (token === '--assets-dir') {
			const next = argv[++index];
			if (!next) throw new Error('--assets-dir requires a directory path');
			assetsDir = resolve(next);
		} else if (token === '--silent-dir') {
			const next = argv[++index];
			if (!next) throw new Error('--silent-dir requires a directory path');
			silentDir = resolve(next);
		} else if (token === '--narration-dir') {
			const next = argv[++index];
			if (!next) throw new Error('--narration-dir requires a directory path');
			narrationDir = resolve(next);
		} else if (token === '--narration-manifest') {
			const next = argv[++index];
			if (!next) throw new Error('--narration-manifest requires a file path');
			narrationManifestPath = resolve(next);
		} else if (token === '--bed-audio') {
			const next = argv[++index];
			if (!next) throw new Error('--bed-audio requires an audio file path');
			bedAudioPath = resolve(next);
		} else if (token.startsWith('--')) {
			throw new Error(`Unknown option: ${token}`);
		} else {
			assetIds.push(token);
		}
	}

	const resolvedIds = selectAll
		? FLAGSHIP_MOVIE_SPECS.map((movie) => movie.assetId)
		: assetIds.length > 0
			? assetIds
			: [overviewKeepPeekTourMovie.assetId];
	if (narrationManifestPath !== undefined && resolvedIds.length !== 1) {
		throw new Error('--narration-manifest can only be used when assembling a single movie');
	}
	return {
		assetIds: resolvedIds,
		assetsDir,
		silentDir,
		narrationDir,
		narrationManifestPath,
		bedAudioPath,
		dryRun,
		renderSlates
	};
}

export function resolveFlagshipMovie(assetId: string): FlagshipMovieSpec {
	const match = FLAGSHIP_MOVIE_SPECS.find((movie) => movie.assetId === assetId);
	if (match === undefined) {
		throw new Error(`Unknown flagship movie asset ID: ${assetId}`);
	}
	return match;
}

export function clampSceneClipsToProbedDurations(
	scenes: readonly FlagshipSceneSpec[],
	probedDurationByAssetId: ReadonlyMap<string, number>,
	resolveVideoPath: (sourceAssetId: string) => string,
	options?: { readonly extendLastSceneToProbedDuration?: boolean }
): EditedMovieClip[] {
	if (scenes.length === 0 || scenes.length > MAX_FLAGSHIP_SCENES) {
		throw new Error(`Flagship movies require between 1 and ${MAX_FLAGSHIP_SCENES} scene clips`);
	}
	return scenes.map((scene, index) => {
		const probedMs = probedDurationByAssetId.get(scene.sourceAssetId);
		if (probedMs === undefined || !Number.isInteger(probedMs) || probedMs <= 0) {
			throw new Error(`Missing probed source clip duration for "${scene.sourceAssetId}"`);
		}
		if (scene.endMs <= scene.startMs) {
			throw new Error(`Scene "${scene.id}" endMs must exceed startMs`);
		}
		const isLastScene = index === scenes.length - 1;
		const effectiveEndMs =
			options?.extendLastSceneToProbedDuration === true && isLastScene && probedMs > scene.endMs
				? probedMs
				: scene.endMs;
		const requestedDurationMs = effectiveEndMs - scene.startMs;
		const startMs = Math.min(scene.startMs, Math.max(0, probedMs - requestedDurationMs));
		const endMs = Math.min(probedMs, startMs + requestedDurationMs);
		if (endMs - startMs < MIN_SCENE_CLIP_DURATION_MS) {
			throw new Error(
				`Scene "${scene.id}" source "${scene.sourceAssetId}" is too short (${endMs - startMs}ms)`
			);
		}
		return {
			videoPath: resolveVideoPath(scene.sourceAssetId),
			startMs,
			endMs,
			transition: scene.transition,
			...(scene.transitionDurationMs === undefined
				? {}
				: { transitionDurationMs: scene.transitionDurationMs }),
			...(scene.audioLeadInMs === undefined ? {} : { audioLeadInMs: scene.audioLeadInMs })
		};
	});
}

export function buildFlagshipEditBundle(options: {
	readonly movie: FlagshipMovieSpec;
	readonly clips: readonly EditedMovieClip[];
	readonly narrationAudioPath: string;
	readonly outputPath: string;
	readonly posterPath: string;
	readonly introSlateImagePath?: string;
	readonly outroSlateImagePath?: string;
	readonly backgroundBed?: EditedMovieBackgroundBed;
	readonly masterAudio?: boolean;
}): FlagshipEditBundle {
	const demo = options.movie.metadata.demo;
	if (demo === undefined) {
		throw new Error(`Flagship movie ${options.movie.assetId} is missing demo metadata`);
	}
	const editOptions: EditedMovieMuxOptions = {
		clips: options.clips,
		narrationAudioPath: options.narrationAudioPath,
		outputPath: options.outputPath,
		width: FLAGSHIP_OUTPUT_WIDTH,
		height: FLAGSHIP_OUTPUT_HEIGHT,
		frameRate: NARRATED_DEMO_FRAME_RATE,
		narrationDelayMs: options.movie.narrationDelayMs,
		introSlate: {
			durationMs: options.movie.introSlate.durationMs,
			transition: options.movie.introSlate.transition ?? 'cut',
			...(options.introSlateImagePath === undefined
				? {}
				: { imagePath: options.introSlateImagePath })
		},
		outroSlate: {
			durationMs: options.movie.outroSlate.durationMs,
			transition: options.movie.outroSlate.transition ?? 'xfade',
			transitionDurationMs: options.movie.outroSlate.transitionDurationMs ?? 200,
			...(options.outroSlateImagePath === undefined
				? {}
				: { imagePath: options.outroSlateImagePath })
		},
		...(options.backgroundBed === undefined ? {} : { backgroundBed: options.backgroundBed }),
		masterAudio: options.masterAudio ?? true
	};
	const plan = createEditedMoviePlan(editOptions);
	const muxArgs = createEditedMovieMuxArgs(editOptions);
	const posterAtMs = Math.min(
		Math.max(0, plan.outputDurationMs - 100),
		demo.posterAtMs ?? Math.round(plan.outputDurationMs * 0.35)
	);
	const posterArgs = createPosterExtractArgs({
		videoPath: options.outputPath,
		outputPath: options.posterPath,
		atMs: posterAtMs
	});
	return { editOptions, plan, muxArgs, posterArgs, posterAtMs };
}

function escapeHtml(value: string): string {
	return value
		.replaceAll('&', '&amp;')
		.replaceAll('<', '&lt;')
		.replaceAll('>', '&gt;')
		.replaceAll('"', '&quot;')
		.replaceAll("'", '&#39;');
}

export function renderBrandedSlateHtml(
	slate: FlagshipSlateSpec,
	kind: 'intro' | 'outro',
	assetId: string
): string {
	const badgesMarkup = (slate.badges ?? [])
		.map(
			(label) =>
				`<span style="padding:8px 16px;border-radius:9999px;border:1px solid rgba(56,189,248,0.28);background:rgba(15,23,42,0.85);font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:16px;letter-spacing:0.12em;color:#e2e8f0">${escapeHtml(label)}</span>`
		)
		.join('');
	const footerMarkup = slate.footer
		? `<p style="margin:28px 0 0;font-size:22px;color:#94a3b8;max-width:960px;line-height:1.5">${escapeHtml(slate.footer)}</p>`
		: '';
	return `<!doctype html>
<html lang="en">
<body style="margin:0;width:${FLAGSHIP_OUTPUT_WIDTH}px;height:${FLAGSHIP_OUTPUT_HEIGHT}px;display:grid;place-items:center;background:radial-gradient(circle at 22% 18%,rgba(14,165,233,0.18),transparent 46%),radial-gradient(circle at 82% 84%,rgba(16,185,129,0.12),transparent 42%),#090d16;color:#f8fafc;font-family:system-ui,-apple-system,Segoe UI,sans-serif">
	<main data-flagship-${kind}="${escapeHtml(assetId)}" style="display:flex;flex-direction:column;align-items:center;text-align:center;padding:64px;max-width:1420px">
		<div style="display:inline-flex;align-items:center;gap:12px;padding:10px 20px;border-radius:9999px;border:1px solid rgba(148,163,184,0.24);background:rgba(15,23,42,0.78);font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:17px;letter-spacing:0.14em;color:#38bdf8">
			<span style="width:10px;height:10px;border-radius:9999px;background:#38bdf8"></span>
			<span>${escapeHtml(slate.badge)}</span>
		</div>
		<h1 style="margin:34px 0 0;font-size:78px;line-height:1.06;letter-spacing:-0.03em;font-weight:700;color:#f8fafc">${escapeHtml(slate.title)}</h1>
		<p style="margin:24px 0 0;font-size:30px;line-height:1.4;color:#cbd5e1;max-width:1080px">${escapeHtml(slate.subtitle)}</p>
		${badgesMarkup ? `<div style="margin-top:42px;display:flex;flex-wrap:wrap;justify-content:center;gap:14px">${badgesMarkup}</div>` : ''}
		${footerMarkup}
	</main>
</body>
</html>`;
}

export function createSilentAudioWavArgs(durationMs: number, outputPath: string): string[] {
	if (!Number.isInteger(durationMs) || durationMs <= 0) {
		throw new Error('durationMs must be a positive integer');
	}
	return [
		'-y',
		'-f',
		'lavfi',
		'-i',
		`anullsrc=channel_layout=mono:sample_rate=${NARRATED_DEMO_AUDIO_SAMPLE_RATE}`,
		'-t',
		(durationMs / 1_000).toFixed(3),
		'-c:a',
		'pcm_s16le',
		outputPath
	];
}

export function buildFlagshipCaptions(options: {
	readonly story: StoryScenarioMetadata;
	readonly plan: EditedMoviePlan;
	readonly narrationManifest?: DemoNarrationManifest;
}): string {
	const boundaries = options.narrationManifest?.wordBoundaries ?? [];
	if (boundaries.length > 0) {
		const shifted = boundaries.map((word) => ({
			...word,
			startMs: word.startMs + options.plan.narrationDelayMs
		}));
		return createPhraseWrappedWebVtt(shifted, options.plan.outputDurationMs);
	}
	const demo = options.story.demo;
	if (demo === undefined) {
		throw new Error(`Story ${options.story.storyId} is missing demo metadata`);
	}
	return createDemoWebVtt(demo);
}

async function renderSlatePng(browser: Browser, html: string, outputPath: string): Promise<void> {
	const context = await browser.newContext({
		viewport: { width: FLAGSHIP_OUTPUT_WIDTH, height: FLAGSHIP_OUTPUT_HEIGHT },
		deviceScaleFactor: 1,
		colorScheme: 'dark'
	});
	try {
		const page = await context.newPage();
		await page.setContent(html, { waitUntil: 'load' });
		await page.screenshot({ path: outputPath, type: 'png' });
	} finally {
		await context.close();
	}
}

async function loadOptionalManifest(
	movie: FlagshipMovieSpec,
	options: FlagshipCliOptions
): Promise<{ manifest: DemoNarrationManifest; audioPath: string } | undefined> {
	const manifestPath =
		options.narrationManifestPath ??
		(options.narrationDir === undefined
			? undefined
			: join(options.narrationDir, movie.assetId, 'manifest.json'));
	if (manifestPath === undefined) return undefined;
	try {
		await access(manifestPath);
	} catch {
		if (options.narrationManifestPath !== undefined) {
			throw new Error(`Narration manifest not found: ${manifestPath}`);
		}
		return undefined;
	}
	const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as DemoNarrationManifest;
	assertDemoNarrationManifest(movie.metadata, manifest);
	const audioFileName = manifest.audio?.fileName ?? manifest.cues[0]?.fileName;
	if (!audioFileName) {
		throw new Error(`Narration manifest for ${movie.assetId} has no audio file`);
	}
	return { manifest, audioPath: resolve(manifestPath, '..', audioFileName) };
}

async function probeSourceClipDurations(
	scenes: readonly FlagshipSceneSpec[],
	assetsDir: string
): Promise<Map<string, number>> {
	const uniqueIds = [...new Set(scenes.map((scene) => scene.sourceAssetId))];
	const durations = new Map<string, number>();
	for (const sourceAssetId of uniqueIds) {
		const sourcePath = join(assetsDir, `${sourceAssetId}.mp4`);
		await access(sourcePath);
		const durationMs = parseFfprobeDurationMs(
			await runProcess('ffprobe', createFfprobeDurationArgs(sourcePath), true)
		);
		durations.set(sourceAssetId, durationMs);
	}
	return durations;
}

async function prepareFlagshipSlates(
	movie: FlagshipMovieSpec,
	options: FlagshipCliOptions,
	browser: Browser | null,
	tempDir: string
): Promise<{ introSlateImagePath?: string; outroSlateImagePath?: string }> {
	if (!options.renderSlates || options.dryRun || browser === null) {
		return {};
	}
	const introSlateImagePath = join(tempDir, 'intro-slate.png');
	const outroSlateImagePath = join(tempDir, 'outro-slate.png');
	await renderSlatePng(
		browser,
		renderBrandedSlateHtml(movie.introSlate, 'intro', movie.assetId),
		introSlateImagePath
	);
	await renderSlatePng(
		browser,
		renderBrandedSlateHtml(movie.outroSlate, 'outro', movie.assetId),
		outroSlateImagePath
	);
	return { introSlateImagePath, outroSlateImagePath };
}

async function writeFlagshipMetadata(options: {
	readonly movie: FlagshipMovieSpec;
	readonly metadataPath: string;
	readonly outputPath: string;
	readonly captionsPath: string;
	readonly posterPath: string;
	readonly renderedDurationMs: number;
	readonly narrationDelayMs: number;
	readonly freezeDurationMs: number;
	readonly sceneCount: number;
	readonly narrationManifest?: DemoNarrationManifest;
}): Promise<void> {
	const sourceHash = createHash('sha256')
		.update(JSON.stringify({ assetId: options.movie.assetId, scenes: options.movie.scenes }))
		.digest('hex');
	const metadata = {
		...options.movie.metadata,
		recording: {
			schemaVersion: 1,
			commitSha: commitSha(),
			recordedAt: new Date().toISOString(),
			fixtureSha256: sourceHash,
			durationMs: options.renderedDurationMs,
			frameRate: NARRATED_DEMO_FRAME_RATE,
			width: FLAGSHIP_OUTPUT_WIDTH,
			height: FLAGSHIP_OUTPUT_HEIGHT,
			sceneCount: options.sceneCount,
			mp4FileName: basename(options.outputPath),
			captionsFileName: basename(options.captionsPath),
			posterFileName: basename(options.posterPath),
			videoCodec: 'h264',
			audioCodec: 'aac',
			streamCount: 2,
			...(options.narrationManifest === undefined
				? {}
				: {
						narration: {
							schemaVersion: 1,
							mode: options.narrationManifest.mode ?? 'continuous',
							provider: options.narrationManifest.provider ?? 'azure-speech',
							...(options.narrationManifest.region === undefined
								? {}
								: { region: options.narrationManifest.region }),
							commitSha: options.narrationManifest.commitSha,
							generatedAt: options.narrationManifest.generatedAt,
							voice: options.narrationManifest.voice,
							deployment: options.narrationManifest.deployment,
							...(options.narrationManifest.beats === undefined
								? {}
								: { beats: options.narrationManifest.beats }),
							cues: options.narrationManifest.cues.map((cue, index) => ({
								...cue,
								outputStartMs:
									index === 0
										? options.narrationDelayMs
										: cue.sourceAtMs + options.narrationDelayMs,
								freezeDurationMs: index === 0 ? options.freezeDurationMs : 0
							}))
						}
					})
		}
	};
	await writeFile(options.metadataPath, `${JSON.stringify(metadata, null, 2)}\n`);
}

async function renderAndVerifyMovieFiles(options: {
	readonly movie: FlagshipMovieSpec;
	readonly bundle: FlagshipEditBundle;
	readonly stagedOutputPath: string;
	readonly stagedPosterPath: string;
	readonly outputPath: string;
	readonly posterPath: string;
	readonly captionsPath: string;
	readonly narrationAudioPath: string;
	readonly narrationManifest?: DemoNarrationManifest;
}): Promise<number> {
	if (options.narrationManifest === undefined) {
		// ponytail: generate a silent 48 kHz track when assembling a visual preview without Azure TTS.
		await runProcess(
			'ffmpeg',
			createSilentAudioWavArgs(options.bundle.plan.outputDurationMs, options.narrationAudioPath)
		);
	}
	await writeFile(
		options.captionsPath,
		buildFlagshipCaptions({
			story: options.movie.metadata,
			plan: options.bundle.plan,
			narrationManifest: options.narrationManifest
		})
	);
	await runProcess('ffmpeg', options.bundle.muxArgs);

	const renderedDurationMs = parseFfprobeDurationMs(
		await runProcess('ffprobe', createFfprobeDurationArgs(options.stagedOutputPath), true)
	);
	if (Math.abs(renderedDurationMs - options.bundle.plan.outputDurationMs) > DURATION_TOLERANCE_MS) {
		throw new Error(
			`Assembled ${options.movie.assetId} duration ${renderedDurationMs}ms differs from planned ${options.bundle.plan.outputDurationMs}ms`
		);
	}
	assertH264AacVideo(
		await runProcess('ffprobe', createFfprobeStreamsArgs(options.stagedOutputPath), true),
		options.bundle.plan.outputDurationMs
	);
	await runProcess('ffmpeg', options.bundle.posterArgs);
	await copyFile(options.stagedOutputPath, options.outputPath);
	await copyFile(options.stagedPosterPath, options.posterPath);
	return renderedDurationMs;
}

async function assembleFlagshipMovie(
	movie: FlagshipMovieSpec,
	options: FlagshipCliOptions,
	browser: Browser | null
): Promise<void> {
	const issues = validateStoryScenarioMetadata(movie.metadata);
	if (issues.length > 0) {
		throw new Error(issues.map((issue) => `${issue.path} ${issue.message}`).join('; '));
	}
	const probedDurations = await probeSourceClipDurations(movie.scenes, options.assetsDir);
	const clips = clampSceneClipsToProbedDurations(
		movie.scenes,
		probedDurations,
		(sourceAssetId) => join(options.assetsDir, `${sourceAssetId}.mp4`),
		{ extendLastSceneToProbedDuration: movie.kind === 'real-server' }
	);
	const loadedNarration = await loadOptionalManifest(movie, options);
	const stem = join(options.assetsDir, movie.assetId);
	const outputPath = `${stem}.mp4`;
	const posterPath = `${stem}.jpg`;
	const captionsPath = `${stem}.vtt`;
	const metadataPath = `${stem}.json`;

	const tempDir = await mkdtemp(join(tmpdir(), 'keeppeek-flagship-'));
	try {
		const slates = await prepareFlagshipSlates(movie, options, browser, tempDir);
		const narrationAudioPath = loadedNarration?.audioPath ?? join(tempDir, 'silent-narration.wav');
		// Stage FFmpeg output in tempDir so single-source movies never overwrite their own input file.
		const stagedOutputPath = join(tempDir, `${movie.assetId}.mp4`);
		const stagedPosterPath = join(tempDir, `${movie.assetId}.jpg`);
		const bundle = buildFlagshipEditBundle({
			movie,
			clips,
			narrationAudioPath,
			outputPath: stagedOutputPath,
			posterPath: stagedPosterPath,
			...slates,
			backgroundBed:
				options.bedAudioPath === undefined ? undefined : { audioPath: options.bedAudioPath },
			masterAudio: loadedNarration !== undefined
		});

		let freezeDurationMs = 0;
		if (loadedNarration?.manifest.audio !== undefined) {
			freezeDurationMs = computeContinuousFreezeDurationMs(
				bundle.plan,
				loadedNarration.manifest.audio.durationMs
			);
			assertNarrationFreezeBudget([{ freezeDurationMs }]);
		}
		if (options.dryRun) {
			console.log(
				JSON.stringify({
					assetId: movie.assetId,
					dryRun: true,
					sceneCount: clips.length,
					plan: bundle.plan,
					posterAtMs: bundle.posterAtMs
				})
			);
			return;
		}

		await mkdir(options.assetsDir, { recursive: true });
		const renderedDurationMs = await renderAndVerifyMovieFiles({
			movie,
			bundle,
			stagedOutputPath,
			stagedPosterPath,
			outputPath,
			posterPath,
			captionsPath,
			narrationAudioPath,
			narrationManifest: loadedNarration?.manifest
		});
		await writeFlagshipMetadata({
			movie,
			metadataPath,
			outputPath,
			captionsPath,
			posterPath,
			renderedDurationMs,
			narrationDelayMs: bundle.plan.narrationDelayMs,
			freezeDurationMs,
			sceneCount: clips.length,
			narrationManifest: loadedNarration?.manifest
		});
		if (options.silentDir !== undefined) {
			await mkdir(options.silentDir, { recursive: true });
			const silentVideoPath = join(options.silentDir, `${movie.assetId}.mp4`);
			await runProcess('ffmpeg', [
				'-v',
				'error',
				'-y',
				'-i',
				stagedOutputPath,
				'-an',
				'-c:v',
				'copy',
				'-movflags',
				'+faststart',
				silentVideoPath
			]);
			await Promise.all([
				copyFile(captionsPath, join(options.silentDir, `${movie.assetId}.vtt`)),
				copyFile(metadataPath, join(options.silentDir, `${movie.assetId}.json`))
			]);
		}
		console.log(
			JSON.stringify({
				assetId: movie.assetId,
				outputDurationMs: renderedDurationMs,
				mp4: outputPath,
				poster: posterPath,
				captions: captionsPath,
				metadata: metadataPath
			})
		);
	} finally {
		await rm(tempDir, { recursive: true, force: true });
	}
}

async function runProcess(command: string, args: string[], captureStdout = false): Promise<string> {
	return new Promise((resolveProcess, rejectProcess) => {
		const processHandle = spawn(command, args, {
			stdio: captureStdout ? ['ignore', 'pipe', 'pipe'] : 'inherit'
		});
		let stdout = '';
		let stderr = '';
		if (captureStdout) {
			processHandle.stdout?.setEncoding('utf8');
			processHandle.stderr?.setEncoding('utf8');
			processHandle.stdout?.on('data', (chunk: string) => (stdout += chunk));
			processHandle.stderr?.on('data', (chunk: string) => (stderr += chunk));
		}
		processHandle.on('error', rejectProcess);
		processHandle.on('close', (exitCode) => {
			if (exitCode !== 0) {
				rejectProcess(new Error(`${command} failed: ${stderr.trim()}`));
				return;
			}
			resolveProcess(stdout);
		});
	});
}

function commitSha(): string {
	if (process.env.GITHUB_SHA?.trim()) return process.env.GITHUB_SHA.trim();
	try {
		return execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
	} catch {
		return 'local';
	}
}

async function main(): Promise<void> {
	const options = parseFlagshipCliArgs(process.argv.slice(2));
	const movies = options.assetIds.map((id) => resolveFlagshipMovie(id));
	let browser: Browser | null = null;
	try {
		if (!options.dryRun && options.renderSlates) {
			browser = await chromium.launch({
				headless: true,
				args: [...RETINA_CHROMIUM_LAUNCH_ARGS]
			});
		}
		for (const movie of movies) {
			await assembleFlagshipMovie(movie, options, browser);
		}
	} finally {
		await browser?.close();
	}
}

if (import.meta.main) {
	await main();
}
