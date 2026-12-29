import { createHash } from 'node:crypto';
import { execFileSync, spawn } from 'node:child_process';
import { access, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { basename, join, resolve } from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import {
	probePublicDemoCamera,
	type DemoCameraCheckResult
} from '../scripts/check-public-demo-cameras';
import {
	createDemoDirector,
	installDemoDirectorOverlay,
	resolveActionSchedule,
	resolveRetinaCaptureSize,
	resolveVoiceLedDurationMs,
	waitUntilDemoTimestamp,
	type DemoDirector
} from '../scripts/demo-director';
import { PUBLIC_DEMO_CAMERAS, type PublicDemoCamera } from '../src/lib/public-demo-cameras';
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
	evaluatePublicDemoReachability,
	isTransientPublicCameraConsoleError,
	MIN_REACHABLE_PUBLIC_DEMO_CAMERAS,
	parseOfflineFallbackFlag,
	publicDemoWizardStory,
	type PublicDemoModeDecision
} from './public-demo-wizard.story';

type LocalCameraDraft = {
	ip: string;
	displayName: string;
	username: string;
	password: string;
	onvifPort: string;
	httpPort: string;
	mainRtspUrl: string;
	subRtspUrl: string;
	backend: string;
	transport: string;
};

const { demo } = publicDemoWizardStory;
const assetId = demoAssetId(publicDemoWizardStory);
const viewport = demo.viewport;
const outputDirectory = resolve(process.env.DEMO_OUTPUT_DIR ?? 'test-results/demo-videos/assets');
const recordingDirectory = resolve('test-results/public-demo-wizard-playwright/recordings');
const cameraDraftPath = resolve('../target/ui-logging-e2e-public-demo-wizard/camera-draft.json');
const scenarioStem = join(outputDirectory, assetId);
const recordingTailMs = 600;
const probeOptions = {
	connectTimeoutMs: 5_000,
	attemptTimeoutMs: 10_000,
	minVideoPackets: 3,
	maxAttempts: 2,
	retryDelayMs: 1_000
} as const;

test('records public RTSP demo streams and camera wizard showcase', async ({
	browser
}, testInfo) => {
	const forceOfflineFallback = parseOfflineFallbackFlag(process.argv, process.env);
	const offlineFallbackAllowed = forceOfflineFallback || process.env.CI === 'true';
	const probeResults = forceOfflineFallback ? [] : await probeAllPublicDemoCameras();
	const modeDecision = evaluatePublicDemoReachability(probeResults, {
		offlineFallbackAllowed,
		forceOfflineFallback,
		minimumReachable: MIN_REACHABLE_PUBLIC_DEMO_CAMERAS
	});

	const narrationManifest = await loadOptionalNarrationManifest();
	const targetDurationMs = resolveVoiceLedDurationMs(demo, narrationManifest);
	const beatTimes = buildBeatClock(narrationManifest);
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

	try {
		const browserErrors: string[] = [];
		const publicCameraIps = new Set(PUBLIC_DEMO_CAMERAS.map((camera) => camera.ip));
		page.on('pageerror', (error) => browserErrors.push(error.message));
		page.on('console', (message) => {
			if (message.type() !== 'error') return;
			const text = message.text();
			if (isTransientPublicCameraConsoleError(text, modeDecision.mode, publicCameraIps)) return;
			browserErrors.push(text);
		});

		await page.goto('/cameras');
		await expect(page.getByText('No cameras configured.')).toBeVisible();
		await documentReady(page);
		await installDemoDirectorOverlay(page);
		const director = createDemoDirector(page, viewport);
		const demoStartAt = performance.now();

		await runOpeningAndLocalWizardTour(page, director, demoStartAt, beatTimes);
		const addedCameraCount = await runPublicDemoSelectionFlow(
			page,
			director,
			demoStartAt,
			beatTimes,
			modeDecision
		);
		await runDashboardLiveWallPayoff(page, director, demoStartAt, beatTimes, addedCameraCount);

		await page.locator(demo.completionSignal.selector).first().waitFor({
			state: demo.completionSignal.state,
			timeout: 30_000
		});
		await waitUntilDemoTimestamp(page, demoStartAt, targetDurationMs);
		await page.waitForTimeout(recordingTailMs);
		expect(browserErrors).toEqual([]);

		const video = page.video();
		if (!video) throw new Error('Playwright did not create the public demo wizard recording');
		await context.close();
		contextClosed = true;

		const rawVideoPath = await video.path();
		const recordingPreRollMs = Math.max(0, Math.round(demoStartAt - pageCreatedAt));
		await finalizeOutputArtifacts({
			rawVideoPath,
			recordingPreRollMs,
			targetDurationMs,
			voiceLed: narrationManifest?.mode === 'continuous',
			modeDecision,
			probeResults,
			addedCameraCount
		});
		recordingCompleted = true;
	} finally {
		if (!contextClosed) await context.close().catch(() => {});
		await finalizeDemoRecordingDirectory({ recordingDirectory, completed: recordingCompleted });
		if (!recordingCompleted && recording) {
			const failedPath = await recording.path().catch(() => null);
			if (failedPath) {
				await testInfo.attach('failed-public-demo-wizard.webm', {
					path: failedPath,
					contentType: 'video/webm'
				});
			}
		}
	}
});

async function probeAllPublicDemoCameras(): Promise<DemoCameraCheckResult[]> {
	return Promise.all(
		PUBLIC_DEMO_CAMERAS.map((camera) => probePublicDemoCamera(camera, probeOptions))
	);
}

function buildBeatClock(manifest?: DemoNarrationManifest): Readonly<Record<string, number>> {
	const fallback: Record<string, number> = {
		'open-wizard': 0,
		'tour-local-wizard': 14_000,
		'scroll-public-demos': 36_000,
		'open-live-wall': 58_000,
		'closing-wall': 76_000
	};
	if (manifest?.mode !== 'continuous' || manifest.beats === undefined) {
		// Validate authored action schedule even when recording silently.
		resolveActionSchedule(demo.actions);
		return fallback;
	}
	resolveActionSchedule(demo.actions, manifest.beats);
	return { ...fallback, ...manifest.beats };
}

async function runOpeningAndLocalWizardTour(
	page: Page,
	director: DemoDirector,
	demoStartAt: number,
	beats: Readonly<Record<string, number>>
): Promise<void> {
	await director.showLowerThird(
		'ADD CAMERA WIZARD',
		'Local LAN setup + 1-click live public RTSP demos',
		4_800
	);
	await waitUntilDemoTimestamp(page, demoStartAt, (beats['open-wizard'] ?? 0) + 3_000);
	await director.clickSelector('a[href="/cameras/new"]');
	await expect(page).toHaveURL(/\/cameras\/new$/);
	await expect(page.locator('[data-desktop-camera-wizard]')).toBeVisible();
	await installDemoDirectorOverlay(page);

	const tourStartMs = beats['tour-local-wizard'] ?? 14_000;
	await waitUntilDemoTimestamp(page, demoStartAt, tourStartMs);
	await director.showLowerThird(
		'LOCAL DISCOVERY',
		'Subnet scan · CCTV Database · Keyframe verification',
		6_000
	);
	await director.focusCamera('#discover-camera', 1.35, 520);
	await waitUntilDemoTimestamp(page, demoStartAt, tourStartMs + 6_500);
	await director.focusCamera('#manual-camera', 1.35, 520);
	await director.humanType('input[placeholder="Search catalog"]', 'Reolink', 50);
	const searchButton = page.locator('#manual-camera button:has-text("Search")');
	if (await searchButton.isEnabled()) {
		await director.clickSelector('#manual-camera button:has-text("Search")');
	}
	await waitUntilDemoTimestamp(page, demoStartAt, tourStartMs + 16_000);
	await director.resetCamera(420);
}

async function runPublicDemoSelectionFlow(
	page: Page,
	director: DemoDirector,
	demoStartAt: number,
	beats: Readonly<Record<string, number>>,
	decision: PublicDemoModeDecision
): Promise<number> {
	const scrollBeatMs = beats['scroll-public-demos'] ?? 36_000;
	await waitUntilDemoTimestamp(page, demoStartAt, scrollBeatMs);
	await director.smoothScroll('#free-demo-cameras', 'smooth');
	await director.focusCamera('#free-demo-cameras', 1.45, 520);
	await director.showLowerThird('FREE PUBLIC DEMO CAMERAS', 'Slovakia · France', 6_500);

	// Toggle one demo card off and back on so viewers see per-stream selection control.
	const toggleTarget = page.locator('#free-demo-cameras [role="group"] button').first();
	await toggleTarget.waitFor({ state: 'visible', timeout: 10_000 });
	await waitUntilDemoTimestamp(page, demoStartAt, scrollBeatMs + 2_500);
	await director.clickSelector('#free-demo-cameras [role="group"] button:first-child');
	await page.waitForTimeout(450);
	await director.clickSelector('#free-demo-cameras [role="group"] button:first-child');

	if (decision.mode === 'offline-fallback') {
		await addDeterministicLocalMirrorCamera(page, director);
		await expect(page.locator('[data-fleet-row]').first()).toBeVisible({ timeout: 30_000 });
		return waitForHealthyFleetRows(page, decision, demoStartAt, beats['open-live-wall'] ?? 58_000);
	}

	await deselectUnreachableDemoCameras(page, decision.unreachableCameras);
	await waitUntilDemoTimestamp(page, demoStartAt, scrollBeatMs + 5_000);
	await director.clickSelector('#free-demo-cameras button.bg-primary');
	await expect(page).toHaveURL(/\/cameras$/, { timeout: 60_000 });
	await director.resetCamera(320);
	await expect(page.locator('[data-fleet-row]').first()).toBeVisible({ timeout: 30_000 });
	return waitForHealthyFleetRows(page, decision, demoStartAt, beats['open-live-wall'] ?? 58_000);
}

async function waitForHealthyFleetRows(
	page: Page,
	decision: PublicDemoModeDecision,
	demoStartAt: number,
	liveWallMs: number
): Promise<number> {
	const remainingUntilLiveWallMs = Math.max(
		0,
		liveWallMs - 1_500 - (performance.now() - demoStartAt)
	);
	const healthWaitBudgetMs = Math.min(14_000, Math.max(8_000, remainingUntilLiveWallMs + 3_000));
	const deadline = Date.now() + healthWaitBudgetMs;

	while (Date.now() < deadline) {
		const states = await readFleetRowStates(page);
		if (states.length > 0 && states.every((row) => row.state === 'healthy')) {
			return states.length;
		}
		await page.waitForTimeout(400);
	}

	if (decision.mode === 'live-public-streams') {
		const states = await readFleetRowStates(page);
		const unhealthy = states.filter((row) => row.state !== 'healthy');
		for (const row of unhealthy) {
			await removeFleetCameraRow(page, row.id);
		}
	}

	const remaining = await readFleetRowStates(page);
	const healthy = remaining.filter((row) => row.state === 'healthy');
	const requiredHealthy =
		decision.mode === 'offline-fallback' ? 1 : MIN_REACHABLE_PUBLIC_DEMO_CAMERAS;
	if (healthy.length < requiredHealthy || healthy.length !== remaining.length) {
		throw new Error(
			`Expected at least ${requiredHealthy} healthy fleet cameras before opening Dashboard, found ${JSON.stringify(remaining)}`
		);
	}
	return healthy.length;
}

async function readFleetRowStates(
	page: Page
): Promise<Array<{ readonly id: string; readonly state: string }>> {
	return page.locator('[data-fleet-row]').evaluateAll((elements) =>
		elements.map((element) => ({
			id: element.getAttribute('data-fleet-row') ?? '',
			state: element.getAttribute('data-fleet-state') ?? ''
		}))
	);
}

async function removeFleetCameraRow(page: Page, cameraId: string): Promise<void> {
	const removeButton = page.locator(
		`[data-fleet-row="${cameraId}"] [data-fleet-remove="${cameraId}"]:visible`
	);
	await removeButton.first().click();
	const dialog = page.locator('[data-remove-camera-dialog]');
	await expect(dialog).toBeVisible({ timeout: 10_000 });
	await dialog.getByRole('button', { name: 'Remove camera', exact: true }).click();
	await expect(page.locator(`[data-fleet-row="${cameraId}"]`)).toHaveCount(0, { timeout: 15_000 });
}

async function deselectUnreachableDemoCameras(
	page: Page,
	unreachableCameras: readonly PublicDemoCamera[]
): Promise<void> {
	for (const camera of unreachableCameras) {
		const card = page
			.locator('#free-demo-cameras [role="group"] button')
			.filter({ hasText: camera.name });
		if ((await card.count()) > 0 && (await card.first().getAttribute('aria-pressed')) === 'true') {
			await card.first().click();
		}
	}
}

async function addDeterministicLocalMirrorCamera(
	page: Page,
	director: DemoDirector
): Promise<void> {
	// ponytail: reuse start-logging-e2e-server's deterministic test_camera when outbound RTSP is blocked.
	const draft = JSON.parse(await readFile(cameraDraftPath, 'utf8')) as LocalCameraDraft;
	await director.resetCamera(380);
	await director.smoothScroll('#manual-camera', 'smooth');
	const wizard = page.locator('[data-desktop-camera-wizard]');
	await wizard.getByLabel('Address or RTSP URL').fill(draft.mainRtspUrl);
	await wizard.getByLabel('Username').fill(draft.username);
	await wizard.getByLabel('Password').fill(draft.password);
	await wizard.getByRole('button', { name: 'Continue' }).click();
	await expect(wizard.getByRole('heading', { name: 'Connection options' })).toBeVisible();
	await wizard.getByLabel('Protocol').selectOption(draft.backend);
	await wizard.getByLabel('Transport').selectOption(draft.transport);
	await wizard.getByRole('button', { name: 'Continue' }).click();
	await wizard.getByLabel(/Recording stream/).fill(draft.mainRtspUrl);
	await wizard.getByLabel(/Live stream/).fill(draft.subRtspUrl);
	await wizard.getByRole('button', { name: 'Verify streams' }).click();
	await expect(
		wizard.getByText('KeepPeek received authenticated video evidence.', { exact: true })
	).toBeVisible({ timeout: 30_000 });
	await wizard.getByRole('button', { name: 'Continue' }).click();
	await wizard.getByLabel('Camera name').fill('Demo Mirror (Local RTSP)');
	await wizard.getByRole('button', { name: 'Continue' }).click();
	await wizard.getByRole('button', { name: 'Save camera' }).click();
	await expect(page.getByRole('region', { name: 'Camera saved' })).toBeVisible({ timeout: 30_000 });
	await page.getByRole('link', { name: 'View fleet' }).click();
	await expect(page).toHaveURL(/\/cameras$/);
}

async function runDashboardLiveWallPayoff(
	page: Page,
	director: DemoDirector,
	demoStartAt: number,
	beats: Readonly<Record<string, number>>,
	expectedCameraCount: number
): Promise<void> {
	const liveWallMs = beats['open-live-wall'] ?? 58_000;
	await director.resetCamera(380);
	await waitUntilDemoTimestamp(page, demoStartAt, liveWallMs);
	const dashboardLink = page.getByRole('link', { name: 'Dashboard', exact: true });
	if ((await dashboardLink.count()) > 0) {
		await dashboardLink.first().click();
	} else {
		await page.goto('/');
	}
	await expect(page.locator('[data-peek-camera]')).toHaveCount(expectedCameraCount, {
		timeout: 30_000
	});
	await installDemoDirectorOverlay(page);

	await expect
		.poll(
			async () => {
				const tiles = await page.locator('[data-peek-camera]').evaluateAll((elements) =>
					elements.map((tile) => {
						const state = tile.getAttribute('data-peek-camera-state') ?? '';
						const liveHost = tile.querySelector('[data-camera-id]');
						const liveStatus = liveHost?.getAttribute('data-status') ?? '';
						const video = tile.querySelector('video');
						const hasDecodedFrame =
							video !== null &&
							video.readyState >= 2 &&
							video.videoWidth > 0 &&
							video.videoHeight > 0;
						const hasEvidenceBanner =
							tile.querySelector('[data-peek-camera-region="evidence"]') !== null;
						return { state, liveStatus, hasDecodedFrame, hasEvidenceBanner };
					})
				);
				return {
					total: tiles.length,
					healthyAndLive: tiles.filter(
						(tile) =>
							tile.state === 'healthy' &&
							tile.liveStatus === 'live' &&
							tile.hasDecodedFrame &&
							!tile.hasEvidenceBanner
					).length
				};
			},
			{ timeout: 30_000 }
		)
		.toEqual({ total: expectedCameraCount, healthyAndLive: expectedCameraCount });

	await expect(page.locator('[data-peek-camera-region="evidence"]')).toHaveCount(0);
	await expect(page.locator('[data-peek-missing-camera]')).toHaveCount(0);
	await expect(page.getByText('Waiting for live frame')).toHaveCount(0);

	await director.showLowerThird(
		'DIRECT WEBRTC LIVE WALL',
		`${expectedCameraCount} live stream${expectedCameraCount === 1 ? '' : 's'} · real-time H.264 telemetry`,
		5_500
	);

	const firstLiveCameraId = await page
		.locator('[data-camera-id][data-status="live"]')
		.first()
		.getAttribute('data-camera-id');
	const diagnosticsTrigger =
		firstLiveCameraId === null
			? null
			: `[data-camera-id="${firstLiveCameraId}"] button[data-peek-camera-label]`;
	const hasDiagnosticsTrigger =
		diagnosticsTrigger !== null && (await page.locator(diagnosticsTrigger).count()) > 0;
	if (hasDiagnosticsTrigger && diagnosticsTrigger !== null && firstLiveCameraId !== null) {
		const diagnosticsSelector = `[data-web-rtc-diagnostics="${firstLiveCameraId}"]`;
		await waitUntilDemoTimestamp(page, demoStartAt, liveWallMs + 8_000);
		await director.clickSelector(diagnosticsTrigger);
		await expect(page.locator(diagnosticsSelector)).toBeVisible({ timeout: 10_000 });
		await director.focusCamera(diagnosticsSelector, 1.32, 480);
		await waitUntilDemoTimestamp(page, demoStartAt, beats['closing-wall'] ?? 76_000);
		await director.resetCamera(520);
		await director.clickSelector(diagnosticsTrigger);
	} else {
		await waitUntilDemoTimestamp(page, demoStartAt, beats['closing-wall'] ?? 76_000);
		await director.resetCamera(520);
	}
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
	modeDecision: PublicDemoModeDecision;
	probeResults: readonly DemoCameraCheckResult[];
	addedCameraCount: number;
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
		demo.posterAtMs ?? Math.round(mp4DurationMs * 0.72)
	);
	await runProcess(
		'ffmpeg',
		createPosterExtractArgs({ videoPath: mp4Path, outputPath: posterPath, atMs: posterAtMs })
	);

	const metadata = {
		...publicDemoWizardStory,
		recording: {
			schemaVersion: 1,
			commitSha: commitSha(),
			recordedAt: new Date().toISOString(),
			fixtureSha256: await fixtureHash([
				'demo/public-demo-wizard.story.ts',
				'demo/public-demo-wizard.demo.ts',
				'playwright.public-demo-wizard.config.ts',
				'src/lib/public-demo-cameras.ts',
				'src/routes/cameras/new/+page.svelte'
			]),
			recordingPreRollMs: options.recordingPreRollMs,
			durationMs: mp4DurationMs,
			frameRate: NARRATED_DEMO_FRAME_RATE,
			voiceLed: options.voiceLed,
			publicDemoMode: options.modeDecision.mode,
			publicDemoReason: options.modeDecision.reason,
			addedCameraCount: options.addedCameraCount,
			probeResults: options.probeResults.map((entry) => ({
				name: entry.camera.name,
				ip: entry.camera.ip,
				ok: entry.ok,
				elapsedMs: entry.elapsedMs,
				detail: entry.detail
			})),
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
	assertDemoNarrationManifest(publicDemoWizardStory, manifest);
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
