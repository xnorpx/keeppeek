import { createHash } from 'node:crypto';
import { execFileSync, spawn } from 'node:child_process';
import { access, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { basename, join, resolve } from 'node:path';
import { chromium, type Browser } from 'playwright';
import { createServer } from 'vite';
import {
	assertDemoNarrationManifest,
	type DemoNarrationManifest
} from '../src/lib/server/storybook/demo-narration';
import {
	assertDemoRecordingCovers,
	assertH264OnlyVideo,
	createFfprobeDurationArgs,
	createFfprobeStreamsArgs,
	createPosterExtractArgs,
	createSilentDemoVideoMuxArgs,
	finalizeDemoRecordingDirectory,
	NARRATED_DEMO_FRAME_RATE,
	parseFfprobeDurationMs
} from '../src/lib/server/storybook/demo-video';
import {
	createDemoWebVtt,
	demoAssetId,
	type DemoScenarioDefinition,
	validateStoryScenarioMetadata
} from '../src/lib/storybook/demo';
import { demoScenarios } from '../visual-harness/demo-scenarios';
import {
	createDemoDirector,
	installDemoDirectorOverlay,
	performDirectorAction,
	resolveActionSchedule,
	resolveRetinaCaptureSize,
	resolveVoiceLedDurationMs,
	RETINA_CHROMIUM_LAUNCH_ARGS,
	waitUntilDemoTimestamp
} from './demo-director';

type DemoRecordingMetadata = DemoScenarioDefinition['metadata'] & {
	recording: {
		schemaVersion: 1;
		commitSha: string;
		recordedAt: string;
		fixtureSha256: string;
		recordingPreRollMs: number;
		durationMs: number;
		frameRate: number;
		voiceLed: boolean;
		mp4FileName: string;
		captionsFileName: string;
		posterFileName: string;
		videoCodec: 'h264';
		streamCount: 1;
	};
};

type RenderCliOptions = {
	scenarioIds: string[];
	narrationManifestPath?: string;
	narrationDirectory?: string;
	retina: boolean;
};

function parseCliArgs(argv: readonly string[]): RenderCliOptions {
	const scenarioIds: string[] = [];
	let narrationManifestPath: string | undefined;
	let narrationDirectory: string | undefined;
	let retina = true;

	for (let index = 0; index < argv.length; index += 1) {
		const token = argv[index]!;
		if (token === '--narration-manifest') {
			const next = argv[++index];
			if (!next) throw new Error('--narration-manifest requires a file path');
			narrationManifestPath = resolve(next);
		} else if (token === '--narration-dir') {
			const next = argv[++index];
			if (!next) throw new Error('--narration-dir requires a directory path');
			narrationDirectory = resolve(next);
		} else if (token === '--no-retina') {
			retina = false;
		} else if (token.startsWith('--')) {
			throw new Error(`Unknown option: ${token}`);
		} else {
			scenarioIds.push(token);
		}
	}
	return { scenarioIds, narrationManifestPath, narrationDirectory, retina };
}

const cliOptions = parseCliArgs(process.argv.slice(2));
const selectedScenarios =
	cliOptions.scenarioIds.length === 0
		? [...demoScenarios]
		: cliOptions.scenarioIds.map((requestedId) => {
				const matches = demoScenarios.filter(
					(candidate) =>
						candidate.metadata.paper.scenarioId === requestedId ||
						demoAssetId(candidate.metadata) === requestedId
				);
				if (matches.length === 0) throw new Error(`Unknown demo scenario: ${requestedId}`);
				if (matches.length > 1) throw new Error(`Ambiguous demo scenario: ${requestedId}`);
				return matches[0];
			});

if (cliOptions.narrationManifestPath !== undefined && selectedScenarios.length !== 1) {
	throw new Error('--narration-manifest can only be used when rendering a single scenario');
}

const outputDirectory = resolve(process.env.DEMO_OUTPUT_DIR ?? 'test-results/demo-videos/assets');
const recordingDirectory = resolve('test-results/demo-videos/playwright-recordings');
if (cliOptions.scenarioIds.length === 0) {
	await rm(outputDirectory, { recursive: true, force: true });
}
await mkdir(outputDirectory, { recursive: true });
await rm(recordingDirectory, { recursive: true, force: true });
await mkdir(recordingDirectory, { recursive: true });

const server = await createServer({
	configFile: resolve('visual-harness/vite.local.config.ts'),
	logLevel: 'error',
	server: { host: '127.0.0.1', port: 0, strictPort: false }
});
let browser: Browser | null = null;
let renderingCompleted = false;

try {
	await server.listen();
	const baseUrl = server.resolvedUrls?.local[0];
	if (!baseUrl) throw new Error('Demo preview server did not publish a local URL');
	browser = await chromium.launch({
		headless: true,
		args: cliOptions.retina ? [...RETINA_CHROMIUM_LAUNCH_ARGS] : []
	});
	for (const scenario of selectedScenarios) {
		const manifest = await loadScenarioNarrationManifest(scenario, cliOptions);
		await renderScenario(browser, baseUrl, scenario, manifest, cliOptions.retina);
	}
	renderingCompleted = true;
} finally {
	await browser?.close();
	await server.close();
	await finalizeDemoRecordingDirectory({ recordingDirectory, completed: renderingCompleted });
}

async function loadScenarioNarrationManifest(
	scenario: DemoScenarioDefinition,
	options: RenderCliOptions
): Promise<DemoNarrationManifest | undefined> {
	const assetId = demoAssetId(scenario.metadata);
	const candidatePath =
		options.narrationManifestPath ??
		(options.narrationDirectory === undefined
			? undefined
			: join(options.narrationDirectory, assetId, 'manifest.json'));
	if (candidatePath === undefined) return undefined;
	try {
		await access(candidatePath);
	} catch {
		if (options.narrationManifestPath !== undefined) {
			throw new Error(`Narration manifest not found: ${candidatePath}`);
		}
		return undefined;
	}
	const manifest = JSON.parse(await readFile(candidatePath, 'utf8')) as DemoNarrationManifest;
	assertDemoNarrationManifest(scenario.metadata, manifest);
	return manifest;
}

async function renderScenario(
	browserInstance: Browser,
	baseUrl: string,
	scenario: DemoScenarioDefinition,
	narrationManifest: DemoNarrationManifest | undefined,
	useRetina: boolean
): Promise<void> {
	const issues = validateStoryScenarioMetadata(scenario.metadata);
	if (issues.length > 0) {
		throw new Error(issues.map((issue) => `${issue.path} ${issue.message}`).join('; '));
	}
	const demo = scenario.metadata.demo;
	if (!demo) throw new Error(`Scenario ${scenario.metadata.storyId} has no demo metadata`);

	const scenarioId = scenario.metadata.paper.scenarioId;
	const assetId = demoAssetId(scenario.metadata);
	const stem = join(outputDirectory, assetId);
	const mp4Path = `${stem}.mp4`;
	const captionsPath = `${stem}.vtt`;
	const posterPath = `${stem}.jpg`;
	const metadataPath = `${stem}.json`;
	const voiceLed = narrationManifest?.mode === 'continuous';
	const schedule = resolveActionSchedule(demo.actions, narrationManifest?.beats);
	const targetDurationMs = resolveVoiceLedDurationMs(demo, narrationManifest);
	const captureSize = useRetina ? resolveRetinaCaptureSize(demo.viewport) : demo.viewport;

	const context = await browserInstance.newContext({
		viewport: demo.viewport,
		deviceScaleFactor: useRetina ? 2 : 1,
		colorScheme: 'dark',
		recordVideo: { dir: recordingDirectory, size: captureSize }
	});
	const pageCreatedAt = performance.now();
	const page = await context.newPage();
	let signalDemoStart: ((startAt: number) => void) | null = null;
	const demoStarted = new Promise<number>((resolveStart) => {
		signalDemoStart = resolveStart;
	});
	await page.exposeFunction('__keepPeekDemoStart', () => {
		signalDemoStart?.(performance.now());
		signalDemoStart = null;
	});
	const browserErrors: string[] = [];
	page.on('pageerror', (error) => browserErrors.push(error.message));
	page.on('console', (message) => {
		if (message.type() === 'error') browserErrors.push(message.text());
	});

	const previewUrl = new URL('local-preview.html', baseUrl);
	previewUrl.searchParams.set('scenario', scenario.previewScenarioId);
	previewUrl.searchParams.set('demo', 'true');
	previewUrl.searchParams.set('demoAsset', assetId);
	await page.goto(previewUrl.href);
	const demoStartAt = await withTimeout(
		demoStarted,
		15_000,
		`Story ${scenarioId} did not signal demo-start`
	);
	await page.locator('html[data-demo-ready="true"]').waitFor({ state: 'attached' });
	const bounds = await page.locator('[data-paper-scenario]').boundingBox();
	if (
		!bounds ||
		Math.round(bounds.width) !== demo.viewport.width ||
		Math.round(bounds.height) !== demo.viewport.height
	) {
		throw new Error(
			`${scenarioId} demo frame does not fill ${demo.viewport.width}x${demo.viewport.height}`
		);
	}

	await installDemoDirectorOverlay(page);
	const director = createDemoDirector(page, demo.viewport);
	for (const entry of schedule) {
		await performDirectorAction({ page, director, entry, demoStartAt, scenarioId });
	}
	await waitUntilDemoTimestamp(page, demoStartAt, targetDurationMs);
	await page.locator(demo.completionSignal.selector).waitFor({
		state: demo.completionSignal.state,
		timeout: 5_000
	});
	await page.waitForTimeout(750);
	if (browserErrors.length > 0) {
		throw new Error(`Demo ${scenarioId} emitted browser errors:\n${browserErrors.join('\n')}`);
	}

	const video = page.video();
	if (!video) throw new Error(`Playwright did not create a video for ${scenarioId}`);
	await context.close();
	const recordedPath = await video.path();
	const videoDurationMs = await probeDurationMs(recordedPath);
	const recordingPreRollMs = Math.max(0, Math.round(demoStartAt - pageCreatedAt));
	assertDemoRecordingCovers({
		demoDurationMs: targetDurationMs,
		videoDurationMs,
		recordingPreRollMs
	});

	await writeFile(captionsPath, createDemoWebVtt(demo));
	await runProcess(
		'ffmpeg',
		createSilentDemoVideoMuxArgs({
			videoPath: recordedPath,
			outputPath: mp4Path,
			durationMs: targetDurationMs,
			recordingPreRollMs,
			frameRate: NARRATED_DEMO_FRAME_RATE
		})
	);
	const mp4DurationMs = await probeDurationMs(mp4Path);
	if (Math.abs(mp4DurationMs - targetDurationMs) > 120) {
		throw new Error(
			`Rendered MP4 duration ${mp4DurationMs}ms does not match ${targetDurationMs}ms`
		);
	}
	assertH264OnlyVideo(await runProcess('ffprobe', createFfprobeStreamsArgs(mp4Path), true));

	const posterAtMs = Math.min(
		Math.max(0, mp4DurationMs - 100),
		demo.posterAtMs ?? Math.round(mp4DurationMs * 0.35)
	);
	await runProcess(
		'ffmpeg',
		createPosterExtractArgs({ videoPath: mp4Path, outputPath: posterPath, atMs: posterAtMs })
	);

	const metadata: DemoRecordingMetadata = {
		...scenario.metadata,
		recording: {
			schemaVersion: 1,
			commitSha: commitSha(),
			recordedAt: new Date().toISOString(),
			fixtureSha256: await fixtureHash(scenario.fixtureSources),
			recordingPreRollMs,
			durationMs: mp4DurationMs,
			frameRate: NARRATED_DEMO_FRAME_RATE,
			voiceLed,
			mp4FileName: basename(mp4Path),
			captionsFileName: basename(captionsPath),
			posterFileName: basename(posterPath),
			videoCodec: 'h264',
			streamCount: 1
		}
	};
	await writeFile(metadataPath, `${JSON.stringify(metadata, null, 2)}\n`);
	console.log(
		JSON.stringify({
			scenarioId,
			assetId,
			voiceLed,
			captureSize,
			videoDurationMs,
			recordingPreRollMs,
			mp4DurationMs,
			mp4: mp4Path,
			poster: posterPath,
			captions: captionsPath,
			metadata: metadataPath
		})
	);
}

async function probeDurationMs(mediaPath: string): Promise<number> {
	const output = await runProcess('ffprobe', createFfprobeDurationArgs(mediaPath), true);
	return parseFfprobeDurationMs(output);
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

async function fixtureHash(sources: readonly string[]): Promise<string> {
	const hash = createHash('sha256');
	for (const source of [...sources].toSorted()) {
		hash.update(source);
		hash.update('\0');
		hash.update(await readFile(resolve(source)));
		hash.update('\0');
	}
	return hash.digest('hex');
}

function commitSha(): string {
	if (process.env.GITHUB_SHA?.trim()) return process.env.GITHUB_SHA.trim();
	try {
		return execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
	} catch {
		return 'local';
	}
}

async function withTimeout<T>(promise: Promise<T>, timeoutMs: number, message: string): Promise<T> {
	let timeout: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			promise,
			new Promise<T>((_, reject) => {
				timeout = setTimeout(() => reject(new Error(message)), timeoutMs);
			})
		]);
	} finally {
		if (timeout) clearTimeout(timeout);
	}
}
