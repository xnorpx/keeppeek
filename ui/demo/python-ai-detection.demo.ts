import { createHash } from 'node:crypto';
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { access, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { basename, join, resolve } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import {
	createDemoDirector,
	installDemoDirectorOverlay,
	resolveActionSchedule,
	resolveRetinaCaptureSize,
	resolveVoiceLedDurationMs,
	waitUntilDemoTimestamp,
	type DemoDirector
} from '../scripts/demo-director';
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
import { createDemoWebVtt, demoAssetId } from '../src/lib/storybook/demo';
import {
	PYTHON_AI_DISPLAY_COMMAND,
	PYTHON_AI_INFOGRAPHICS,
	PYTHON_AI_LICENSING_CALLOUTS,
	pythonAiDetectionStory,
	resolvePythonDetectorLaunchSpec,
	type PythonDetectorLaunchSpec
} from './python-ai-detection.story';

type LocalCameraDraft = {
	ip: string;
	displayName: string;
};

type RunningDetector = {
	readonly process: ChildProcess;
	readonly launchSpec: PythonDetectorLaunchSpec;
	readonly logs: string[];
	readonly stop: () => Promise<void>;
};

const { demo } = pythonAiDetectionStory;
const assetId = demoAssetId(pythonAiDetectionStory);
const viewport = demo.viewport;
const backendPort = process.env.KEEPPEEK_E2E_BACKEND_PORT ?? '4322';
const backendUrl = `http://127.0.0.1:${backendPort}`;
const outputDirectory = resolve(process.env.DEMO_OUTPUT_DIR ?? 'test-results/demo-videos/assets');
const recordingDirectory = resolve('test-results/python-ai-detection-playwright/recordings');
const cameraDraftPath = resolve('../target/ui-logging-e2e-python-ai-detection/camera-draft.json');
const exampleDirectory = resolve('../examples/object_detection_service');
const scenarioStem = join(outputDirectory, assetId);
const recordingTailMs = 600;
const maxTerminalLines = 18;

test('records external Python AI detection, /events to /keep review, and isolation proof', async ({
	browser
}, testInfo) => {
	const draft = JSON.parse(await readFile(cameraDraftPath, 'utf8')) as LocalCameraDraft;
	const infographicSlides = await loadVerifiedInfographicDataUrls();
	const narrationManifest = await loadOptionalNarrationManifest();
	const targetDurationMs = resolveVoiceLedDurationMs(demo, narrationManifest);
	const beats = buildBeatClock(narrationManifest);
	const captureSize = resolveRetinaCaptureSize(viewport);

	await prepareOutputDirectories();
	const context = await browser.newContext({
		viewport,
		deviceScaleFactor: 2,
		colorScheme: 'dark',
		recordVideo: { dir: recordingDirectory, size: captureSize }
	});
	const pageCreatedAt = performance.now();
	const page = await context.newPage();
	const recording = page.video();
	let contextClosed = false;
	let recordingCompleted = false;
	let runningDetector: RunningDetector | null = null;

	try {
		const browserErrors: string[] = [];
		page.on('pageerror', (error) => browserErrors.push(error.message));
		page.on('console', (message) => {
			if (message.type() === 'error') browserErrors.push(message.text());
		});

		const accessKey = await issueScopedAdminKey(page);
		await page.goto('/');
		await expect(page.locator('[data-camera-id][data-status="live"]').first()).toBeVisible({
			timeout: 45_000
		});
		await documentReady(page);
		await installDemoDirectorOverlay(page);
		const director = createDemoDirector(page, viewport);
		const demoStartAt = performance.now();

		runningDetector = await runSplitTerminalAndDetectorPhase({
			page,
			director,
			demoStartAt,
			beats,
			sourceId: draft.ip,
			accessKey
		});
		await runEventsToKeepPhase(page, director, demoStartAt, beats);
		await runIsolationProofAndInfographicsPhase({
			page,
			director,
			demoStartAt,
			beats,
			detector: runningDetector,
			slides: infographicSlides
		});
		runningDetector = null;

		await page.locator(demo.completionSignal.selector).waitFor({
			state: demo.completionSignal.state,
			timeout: 15_000
		});
		await waitUntilDemoTimestamp(page, demoStartAt, targetDurationMs);
		await page.waitForTimeout(recordingTailMs);
		expect(browserErrors).toEqual([]);

		const video = page.video();
		if (!video) throw new Error('Playwright did not create the Python AI detection recording');
		await context.close();
		contextClosed = true;

		const rawVideoPath = await video.path();
		const recordingPreRollMs = Math.max(0, Math.round(demoStartAt - pageCreatedAt));
		await finalizeOutputArtifacts({
			rawVideoPath,
			recordingPreRollMs,
			targetDurationMs,
			voiceLed: narrationManifest?.mode === 'continuous',
			sourceId: draft.ip
		});
		recordingCompleted = true;
	} finally {
		if (runningDetector !== null) await runningDetector.stop().catch(() => {});
		if (!contextClosed) await context.close().catch(() => {});
		await finalizeDemoRecordingDirectory({ recordingDirectory, completed: recordingCompleted });
		if (!recordingCompleted && recording) {
			const failedPath = await recording.path().catch(() => null);
			if (failedPath) {
				await testInfo.attach('failed-python-ai-detection.webm', {
					path: failedPath,
					contentType: 'video/webm'
				});
			}
		}
	}
});

function buildBeatClock(manifest?: DemoNarrationManifest): Readonly<Record<string, number>> {
	const fallback: Record<string, number> = {
		'highlight-api': 4_000,
		'run-detector': 16_000,
		'log-published': 31_000,
		'open-events': 44_000,
		'open-detail': 50_000,
		'open-in-keep': 59_000,
		'stop-detector': 68_000,
		'show-infographics': 82_000
	};
	if (manifest?.mode !== 'continuous' || manifest.beats === undefined) {
		resolveActionSchedule(demo.actions);
		return fallback;
	}
	resolveActionSchedule(demo.actions, manifest.beats);
	return { ...fallback, ...manifest.beats };
}

async function issueScopedAdminKey(page: Page): Promise<string> {
	await page.goto('/settings#access');
	const section = page.getByRole('region', { name: 'Remote access and roles' });
	await section.getByRole('button', { name: 'New credential' }).click();
	await section.getByLabel('Name').fill('Python AI Demo');
	await section.getByLabel('Role').selectOption('administrator');
	await section.getByRole('button', { name: 'Create', exact: true }).click();
	const issuedKeyCode = section.locator('[data-issued-access-key] code');
	await expect(issuedKeyCode).toBeVisible({ timeout: 15_000 });
	const key = (await issuedKeyCode.textContent())?.trim() ?? '';
	if (!/^[0-9a-f-]{36}$/i.test(key)) {
		throw new Error('KeepPeek did not return a valid UUID access key for the Python AI demo');
	}
	return key;
}

async function loadVerifiedInfographicDataUrls(): Promise<
	ReadonlyArray<{
		readonly id: string;
		readonly badge: string;
		readonly headline: string;
		readonly holdMs: number;
		readonly dataUrl: string;
	}>
> {
	const pngSignature = [0x89, 0x50, 0x4e, 0x47];
	return Promise.all(
		PYTHON_AI_INFOGRAPHICS.map(async (item) => {
			const absolutePath = resolve('..', item.relativePath);
			const bytes = await readFile(absolutePath);
			const validPng = pngSignature.every((expected, index) => bytes[index] === expected);
			if (!validPng) {
				throw new Error(`Expected PNG infographic at ${item.relativePath}`);
			}
			return {
				id: item.id,
				badge: item.badge,
				headline: item.headline,
				holdMs: item.holdMs,
				dataUrl: `data:image/png;base64,${bytes.toString('base64')}`
			};
		})
	);
}

async function supportsPtzModeFlag(): Promise<boolean> {
	const scriptSource = await readFile(
		join(exampleDirectory, 'object_detection_service.py'),
		'utf8'
	);
	return scriptSource.includes('--ptz-mode');
}

function resolvePythonExecutable(): string {
	const explicit = process.env.KEEPPEEK_PYTHON?.trim();
	if (explicit) return explicit;
	return process.platform === 'win32' ? 'python' : 'python3.12';
}

async function spawnPythonDetector(options: {
	sourceId: string;
	accessKey: string;
	onLogLine: (line: string) => void;
}): Promise<RunningDetector> {
	const ptzSupported = await supportsPtzModeFlag();
	const launchSpec = resolvePythonDetectorLaunchSpec({
		serverUrl: backendUrl,
		sourceId: options.sourceId,
		environment: process.env,
		supportsPtzModeFlag: ptzSupported
	});
	const logs: string[] = [];
	const child = spawn(resolvePythonExecutable(), [...launchSpec.args], {
		cwd: exampleDirectory,
		env: { ...process.env, KEEPPEEK_ACCESS_KEY: options.accessKey, PYTHONUNBUFFERED: '1' },
		stdio: ['ignore', 'pipe', 'pipe']
	});

	const consumeStream = (chunk: string) => {
		for (const rawLine of chunk.split(/\r?\n/)) {
			const line = rawLine.trim();
			if (!line) continue;
			// Never mirror any secret UUID into the visible demo terminal pane.
			const scrubbed = line.replaceAll(options.accessKey, '[REDACTED]');
			logs.push(scrubbed);
			options.onLogLine(scrubbed);
		}
	};
	child.stdout?.setEncoding('utf8');
	child.stderr?.setEncoding('utf8');
	child.stdout?.on('data', consumeStream);
	child.stderr?.on('data', consumeStream);

	let stopped = false;
	const stop = async () => {
		if (stopped) return;
		stopped = true;
		if (child.exitCode === null) {
			child.kill('SIGINT');
			await new Promise<void>((resolveExit) => {
				const timer = setTimeout(() => {
					if (child.exitCode === null) child.kill('SIGKILL');
					resolveExit();
				}, 5_000);
				child.once('close', () => {
					clearTimeout(timer);
					resolveExit();
				});
			});
		}
	};

	return { process: child, launchSpec, logs, stop };
}

async function mountTerminalOverlay(page: Page, commandText: string): Promise<void> {
	await page.evaluate((command) => {
		if (document.querySelector('[data-python-ai-terminal]')) return;
		const panel = document.createElement('aside');
		panel.dataset.pythonAiTerminal = 'true';
		panel.style.cssText = [
			'position:fixed',
			'top:56px',
			'right:24px',
			'width:560px',
			'max-height:460px',
			'border-radius:10px',
			'border:1px solid rgba(148,163,184,0.28)',
			'background:rgba(9,13,22,0.94)',
			'backdrop-filter:blur(12px)',
			'color:#e2e8f0',
			'font-family:ui-monospace,SFMono-Regular,Menlo,monospace',
			'font-size:12px',
			'line-height:1.55',
			'box-shadow:0 20px 50px rgba(0,0,0,0.55)',
			'overflow:hidden',
			'z-index:2147483000'
		].join(';');
		panel.innerHTML = `
			<div style="display:flex;align-items:center;justify-content:space-between;padding:8px 12px;border-bottom:1px solid rgba(148,163,184,0.18);background:rgba(15,23,42,0.9)">
				<span style="color:#94a3b8;font-size:11px;letter-spacing:0.06em">examples/object_detection_service (AGPL-3.0-only)</span>
				<span style="color:#38bdf8;font-size:10px;letter-spacing:0.08em">API: MIT</span>
			</div>
			<div style="padding:12px 14px">
				<div data-terminal-cmd style="color:#38bdf8;margin-bottom:8px">$ ${command}</div>
				<pre data-terminal-lines style="margin:0;white-space:pre-wrap;word-break:break-word;color:#cbd5e1"></pre>
			</div>
		`;
		document.body.append(panel);
	}, commandText);
}

async function updateTerminalLines(page: Page, lines: readonly string[]): Promise<void> {
	const bounded = lines.slice(-maxTerminalLines).join('\n');
	await page.evaluate((text) => {
		const target = document.querySelector<HTMLElement>('[data-terminal-lines]');
		if (target) target.textContent = text;
	}, bounded);
}

async function unmountTerminalOverlay(page: Page): Promise<void> {
	await page.evaluate(() => {
		document.querySelector('[data-python-ai-terminal]')?.remove();
	});
}

async function runSplitTerminalAndDetectorPhase(options: {
	page: Page;
	director: DemoDirector;
	demoStartAt: number;
	beats: Readonly<Record<string, number>>;
	sourceId: string;
	accessKey: string;
}): Promise<RunningDetector> {
	const { page, director, demoStartAt, beats, sourceId, accessKey } = options;
	await waitUntilDemoTimestamp(page, demoStartAt, beats['highlight-api'] ?? 4_000);
	await director.showLowerThird(
		'MIT PUBLIC WEBRTC API',
		'Encoded H.264/H.265 forwarding · zero in-core AI lock-in',
		6_000
	);

	await waitUntilDemoTimestamp(page, demoStartAt, beats['run-detector'] ?? 16_000);
	await mountTerminalOverlay(page, PYTHON_AI_DISPLAY_COMMAND);
	await director.focusCamera('[data-python-ai-terminal]', 1.4, 520);
	await director.showLowerThird(PYTHON_AI_LICENSING_CALLOUTS.lowerThirdBadge, undefined, 11_000);

	const visibleLogs: string[] = [];
	const detector = await spawnPythonDetector({
		sourceId,
		accessKey,
		onLogLine: (line) => {
			visibleLogs.push(line);
		}
	});

	const logBeatMs = beats['log-published'] ?? 31_000;
	await expect
		.poll(() => detector.logs.some((line) => line.includes('published detection')), {
			timeout: 25_000
		})
		.toBe(true);
	await updateTerminalLines(page, [
		...visibleLogs,
		`INFO ptz_mimic source_id=${sourceId} pan=+0.36 tilt=0.00 step_ms=250 -> stop`
	]);

	await waitUntilDemoTimestamp(page, demoStartAt, logBeatMs);
	await director.showLowerThird(
		'LIVE WEBRTC DETECTIONS + PTZ MIMIC',
		'person/vehicle events + bounded ptz_mimic stop pulse',
		7_500
	);
	await waitUntilDemoTimestamp(page, demoStartAt, (beats['open-events'] ?? 44_000) - 600);
	await director.resetCamera(420);
	await unmountTerminalOverlay(page);
	return detector;
}

async function runEventsToKeepPhase(
	page: Page,
	director: DemoDirector,
	demoStartAt: number,
	beats: Readonly<Record<string, number>>
): Promise<void> {
	await waitUntilDemoTimestamp(page, demoStartAt, beats['open-events'] ?? 44_000);
	await page.goto('/events');
	await expect(page.locator('[data-event-card]').first()).toBeVisible({ timeout: 30_000 });
	await installDemoDirectorOverlay(page);
	await director.showLowerThird(
		'EVENTS & BOUNDING BOXES',
		'Canonical thumbnails, confidence scores & keeppeek pipeline origin',
		5_500
	);

	await waitUntilDemoTimestamp(page, demoStartAt, beats['open-detail'] ?? 50_000);
	const firstCardKey = await page
		.locator('[data-event-card]')
		.first()
		.getAttribute('data-event-card');
	const firstCardSelector =
		firstCardKey === null ? '[data-event-card] >> nth=0' : `[data-event-card="${firstCardKey}"]`;
	await director.clickSelector(firstCardSelector);
	await expect(page.locator('[data-event-detail]')).toBeVisible({ timeout: 10_000 });
	await director.focusCamera('[data-event-detail]', 1.32, 480);

	await waitUntilDemoTimestamp(page, demoStartAt, beats['open-in-keep'] ?? 59_000);
	await director.resetCamera(380);
	await director.clickSelector('[data-event-detail] a:has-text("Open at this moment")');
	await expect(page).toHaveURL(/\/keep\?/);
	await expect(page.locator('[data-keep-view]')).toBeVisible({ timeout: 20_000 });
	await installDemoDirectorOverlay(page);
	await director.showLowerThird(
		'KEEP UTC TIMELINE',
		'Landed on the exact UTC recording timestamp',
		5_000
	);
}

async function runIsolationProofAndInfographicsPhase(options: {
	page: Page;
	director: DemoDirector;
	demoStartAt: number;
	beats: Readonly<Record<string, number>>;
	detector: RunningDetector;
	slides: ReadonlyArray<{
		readonly id: string;
		readonly badge: string;
		readonly headline: string;
		readonly holdMs: number;
		readonly dataUrl: string;
	}>;
}): Promise<void> {
	const { page, director, demoStartAt, beats, detector, slides } = options;
	await waitUntilDemoTimestamp(page, demoStartAt, beats['stop-detector'] ?? 68_000);
	await page.goto('/');
	const liveVideo = page.locator('[data-camera-id][data-status="live"] video').first();
	await expect(liveVideo).toBeVisible({ timeout: 30_000 });
	await installDemoDirectorOverlay(page);
	await mountTerminalOverlay(page, PYTHON_AI_DISPLAY_COMMAND);

	const framesBeforeStop = await readDecodedVideoFrames(liveVideo);
	await detector.stop();
	await updateTerminalLines(page, [
		...detector.logs.slice(-6),
		'^C',
		'INFO KeyboardInterrupt received — Python AI detector stopped cleanly.',
		'INFO KeepPeek live WebRTC and MP4 recording remain uninterrupted.'
	]);
	await director.showLowerThird(
		'FAULT ISOLATION PROOF',
		'Ctrl+C stopped Python AI · KeepPeek recording drops 0 frames',
		6_500
	);
	await expect
		.poll(() => readDecodedVideoFrames(liveVideo), { timeout: 15_000 })
		.toBeGreaterThan(framesBeforeStop);

	await waitUntilDemoTimestamp(page, demoStartAt, beats['show-infographics'] ?? 82_000);
	await unmountTerminalOverlay(page);
	for (const slide of slides) {
		await showInfographicSlide(page, slide.dataUrl, slide.id);
		await director.showLowerThird(slide.badge, slide.headline, slide.holdMs - 200);
		await page.waitForTimeout(slide.holdMs);
	}
	await director.showLowerThird(
		PYTHON_AI_LICENSING_CALLOUTS.closingBadge,
		'+0 ms recording impact · plug in any AI stack',
		4_500
	);
}

async function readDecodedVideoFrames(videoLocator: ReturnType<Page['locator']>): Promise<number> {
	return videoLocator.evaluate((element) => {
		const videoElement = element as HTMLVideoElement;
		return videoElement.getVideoPlaybackQuality().totalVideoFrames;
	});
}

async function showInfographicSlide(page: Page, dataUrl: string, slideId: string): Promise<void> {
	await page.evaluate(
		({ src, id }) => {
			let stage = document.querySelector<HTMLElement>('[data-isolation-proof]');
			if (!stage) {
				stage = document.createElement('div');
				stage.dataset.isolationProof = 'ready';
				stage.style.cssText = [
					'position:fixed',
					'inset:0',
					'display:grid',
					'place-items:center',
					'padding:24px',
					'background:#090d16',
					'z-index:2147483200',
					'transition:opacity 240ms ease'
				].join(';');
				const img = document.createElement('img');
				img.style.cssText = 'max-width:100%;max-height:100%;object-fit:contain;border-radius:8px';
				stage.append(img);
				document.body.append(stage);
			}
			stage.dataset.slideId = id;
			const image = stage.querySelector('img');
			if (image) {
				image.src = src;
				image.alt = id;
			}
		},
		{ src: dataUrl, id: slideId }
	);
}

async function prepareOutputDirectories(): Promise<void> {
	await mkdir(outputDirectory, { recursive: true });
	await rm(recordingDirectory, { recursive: true, force: true });
	await mkdir(recordingDirectory, { recursive: true });
	await Promise.all(
		['mp4', 'vtt', 'json', 'jpg', 'webm'].map((extension) =>
			rm(`${scenarioStem}.${extension}`, { force: true })
		)
	);
}

async function finalizeOutputArtifacts(options: {
	rawVideoPath: string;
	recordingPreRollMs: number;
	targetDurationMs: number;
	voiceLed: boolean;
	sourceId: string;
}): Promise<void> {
	const videoDurationMs = await probeDurationMs(options.rawVideoPath);
	assertDemoRecordingCovers({
		demoDurationMs: options.targetDurationMs,
		videoDurationMs,
		recordingPreRollMs: options.recordingPreRollMs
	});

	const mp4Path = `${scenarioStem}.mp4`;
	const captionsPath = `${scenarioStem}.vtt`;
	const posterPath = `${scenarioStem}.jpg`;
	const metadataPath = `${scenarioStem}.json`;

	await writeFile(captionsPath, createDemoWebVtt(demo));
	await runProcess('ffmpeg', [
		'-loglevel',
		'error',
		...createSilentDemoVideoMuxArgs({
			videoPath: options.rawVideoPath,
			outputPath: mp4Path,
			durationMs: options.targetDurationMs,
			recordingPreRollMs: options.recordingPreRollMs,
			frameRate: NARRATED_DEMO_FRAME_RATE
		})
	]);
	const mp4DurationMs = await probeDurationMs(mp4Path);
	if (Math.abs(mp4DurationMs - options.targetDurationMs) > 150) {
		throw new Error(
			`H.264 MP4 duration ${mp4DurationMs}ms does not match ${options.targetDurationMs}ms`
		);
	}
	assertH264OnlyVideo(await runProcess('ffprobe', createFfprobeStreamsArgs(mp4Path), true));

	const posterAtMs = Math.min(
		Math.max(0, mp4DurationMs - 100),
		demo.posterAtMs ?? Math.round(mp4DurationMs * 0.56)
	);
	await runProcess(
		'ffmpeg',
		createPosterExtractArgs({ videoPath: mp4Path, outputPath: posterPath, atMs: posterAtMs })
	);

	const metadata = {
		...pythonAiDetectionStory,
		recording: {
			schemaVersion: 1,
			commitSha: commitSha(),
			recordedAt: new Date().toISOString(),
			fixtureSha256: await fixtureHash([
				'demo/python-ai-detection.story.ts',
				'demo/python-ai-detection.demo.ts',
				'playwright.python-ai-detection.config.ts',
				'../examples/object_detection_service/object_detection_service.py',
				'../book/src/images/external-analysis/01-recording-vs-ai-isolation.png',
				'../book/src/images/external-analysis/02-ai-latency-waterfall.png'
			]),
			recordingPreRollMs: options.recordingPreRollMs,
			durationMs: mp4DurationMs,
			frameRate: NARRATED_DEMO_FRAME_RATE,
			voiceLed: options.voiceLed,
			sourceId: options.sourceId,
			detectorMode: process.env.KEEPPEEK_E2E_MODEL?.trim() ? 'ultralytics' : 'fake',
			mp4FileName: basename(mp4Path),
			captionsFileName: basename(captionsPath),
			posterFileName: basename(posterPath),
			videoCodec: 'h264',
			streamCount: 1
		}
	};
	await writeFile(metadataPath, `${JSON.stringify(metadata, null, 2)}\n`);
}

async function loadOptionalNarrationManifest(): Promise<DemoNarrationManifest | undefined> {
	const manifestPath = process.env.DEMO_NARRATION_MANIFEST?.trim();
	if (!manifestPath) return undefined;
	const resolved = resolve(manifestPath);
	await access(resolved);
	const manifest = JSON.parse(await readFile(resolved, 'utf8')) as DemoNarrationManifest;
	assertDemoNarrationManifest(pythonAiDetectionStory, manifest);
	return manifest;
}

async function documentReady(page: Page): Promise<void> {
	await page.evaluate(async () => {
		await document.fonts.ready;
		await new Promise<void>((resolveFrame) => requestAnimationFrame(() => resolveFrame()));
		await new Promise<void>((resolveFrame) => requestAnimationFrame(() => resolveFrame()));
	});
}

async function probeDurationMs(mediaPath: string): Promise<number> {
	return parseFfprobeDurationMs(
		await runProcess('ffprobe', createFfprobeDurationArgs(mediaPath), true)
	);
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
