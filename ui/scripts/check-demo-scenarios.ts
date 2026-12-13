import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { cameraLifecycleStory } from '../demo/camera-lifecycle.story';
import { overviewKeepPeekTourMovie } from '../demo/movies/overview-keeppeek-tour.movie';
import { nineCameraLiveStory } from '../demo/nine-camera-live.story';
import { publicDemoWizardStory } from '../demo/public-demo-wizard.story';
import { pythonAiDetectionStory } from '../demo/python-ai-detection.story';
import { demoAssetId, validateStoryScenarioMetadata } from '../src/lib/storybook/demo';
import { demoScenarios } from '../visual-harness/demo-scenarios';

type ScenarioManifest = {
	scenarios: Array<{ id: string; boardId: string; kind: string; storybookStoryId: string | null }>;
};

const manifest = JSON.parse(
	await readFile(resolve('design/paper/keeppeek-nvr-v34/scenarios.json'), 'utf8')
) as ScenarioManifest;
const scenariosById = new Map(manifest.scenarios.map((scenario) => [scenario.id, scenario]));
const storyIds = new Set<string>([
	cameraLifecycleStory.storyId,
	nineCameraLiveStory.storyId,
	publicDemoWizardStory.storyId,
	pythonAiDetectionStory.storyId,
	overviewKeepPeekTourMovie.metadata.storyId
]);
const realServerAssetIds = new Set<string>([
	demoAssetId(cameraLifecycleStory),
	demoAssetId(nineCameraLiveStory),
	demoAssetId(publicDemoWizardStory),
	demoAssetId(pythonAiDetectionStory)
]);
const assetIds = new Set<string>([...realServerAssetIds, overviewKeepPeekTourMovie.assetId]);
const storybookAssetIds = new Set<string>();

for (const definition of demoScenarios) {
	const issues = validateStoryScenarioMetadata(definition.metadata);
	if (issues.length > 0) {
		throw new Error(
			`${definition.metadata.storyId}: ${issues.map((issue) => `${issue.path} ${issue.message}`).join('; ')}`
		);
	}
	if (storyIds.has(definition.metadata.storyId)) {
		throw new Error(`Duplicate demo story ID: ${definition.metadata.storyId}`);
	}
	storyIds.add(definition.metadata.storyId);
	const scenarioId = definition.metadata.paper.scenarioId;
	const assetId = demoAssetId(definition.metadata);
	if (assetIds.has(assetId)) throw new Error(`Duplicate demo asset ID: ${assetId}`);
	assetIds.add(assetId);
	storybookAssetIds.add(assetId);
	const manifestScenario = scenariosById.get(scenarioId);
	if (!manifestScenario) throw new Error(`Demo has no Paper scenario: ${scenarioId}`);
	if (manifestScenario.kind !== 'interaction' && manifestScenario.kind !== 'screen') {
		throw new Error(`Demo scenario must be an interaction or screen: ${scenarioId}`);
	}
	if (definition.metadata.paper.boardId !== manifestScenario.boardId) {
		throw new Error(
			`Demo boardId ${definition.metadata.paper.boardId} does not match ${scenarioId} (${manifestScenario.boardId})`
		);
	}
	if (definition.previewScenarioId !== scenarioId) {
		throw new Error(`Demo preview and Paper scenario must match: ${scenarioId}`);
	}
	if (
		definition.metadata.demo!.viewport.width % 2 ||
		definition.metadata.demo!.viewport.height % 2
	) {
		throw new Error(`Demo viewport must use even H.264 dimensions: ${scenarioId}`);
	}
	const storySource = await readFile(resolve(definition.storySource), 'utf8');
	if (!storySource.includes('metadata.demo') || !storySource.includes('metadata.paper')) {
		throw new Error(`Story does not expose demo and Paper metadata: ${definition.storySource}`);
	}
	for (const fixtureSource of definition.fixtureSources) {
		await readFile(resolve(fixtureSource));
	}
}

const lifecycleIssues = validateStoryScenarioMetadata(cameraLifecycleStory);
if (lifecycleIssues.length > 0) {
	throw new Error(
		`${cameraLifecycleStory.storyId}: ${lifecycleIssues.map((issue) => `${issue.path} ${issue.message}`).join('; ')}`
	);
}
const lifecycleScenario = scenariosById.get(cameraLifecycleStory.paper.scenarioId);
if (!lifecycleScenario) {
	throw new Error(
		`Camera lifecycle story has no Paper scenario: ${cameraLifecycleStory.paper.scenarioId}`
	);
}
if (cameraLifecycleStory.demo.viewport.width % 2 || cameraLifecycleStory.demo.viewport.height % 2) {
	throw new Error('Camera lifecycle viewport must use even H.264 dimensions');
}
for (const source of [
	'demo/camera-lifecycle.story.ts',
	'demo/camera-lifecycle.demo.ts',
	'playwright.demo.config.ts'
]) {
	await readFile(resolve(source));
}
const lifecyclePlaywrightConfig = await readFile(resolve('playwright.demo.config.ts'), 'utf8');
if (!lifecyclePlaywrightConfig.includes("testMatch: '**/camera-lifecycle.demo.ts'")) {
	throw new Error('Camera lifecycle Playwright config must select only its own recorder');
}

const nineCameraIssues = validateStoryScenarioMetadata(nineCameraLiveStory);
if (nineCameraIssues.length > 0) {
	throw new Error(
		`${nineCameraLiveStory.storyId}: ${nineCameraIssues.map((issue) => `${issue.path} ${issue.message}`).join('; ')}`
	);
}
const nineCameraScenario = scenariosById.get(nineCameraLiveStory.paper.scenarioId);
if (!nineCameraScenario) {
	throw new Error(
		`Nine-camera story has no Paper scenario: ${nineCameraLiveStory.paper.scenarioId}`
	);
}
if (nineCameraLiveStory.demo.viewport.width % 2 || nineCameraLiveStory.demo.viewport.height % 2) {
	throw new Error('Nine-camera viewport must use even H.264 dimensions');
}
const nineCameraActions = nineCameraLiveStory.demo.actions;
if (
	nineCameraActions.length !== 3 ||
	nineCameraActions.filter((action) => action.selector === 'a[aria-label="Peek"]').length !== 1 ||
	nineCameraActions.filter(
		(action) => action.selector === '[data-camera-id="192.0.2.101"] button[data-peek-camera-label]'
	).length !== 2
) {
	throw new Error('Nine-camera demo must open Peek and toggle one camera diagnostic twice');
}
for (const source of [
	'demo/nine-camera-live.story.ts',
	'demo/nine-camera-live.demo.ts',
	'playwright.nine-camera-demo.config.ts',
	'scripts/prepare-nine-camera-demo-fixture.ts',
	'scripts/start-nine-camera-demo-server.ts',
	'src/lib/server/storybook/nine-camera-fixture.ts'
]) {
	await readFile(resolve(source));
}
const nineCameraPlaywrightConfig = await readFile(
	resolve('playwright.nine-camera-demo.config.ts'),
	'utf8'
);
if (!nineCameraPlaywrightConfig.includes("testMatch: '**/nine-camera-live.demo.ts'")) {
	throw new Error('Nine-camera Playwright config must select only its own recorder');
}
const nineCameraLauncher = await readFile(
	resolve('scripts/start-nine-camera-demo-server.ts'),
	'utf8'
);
if (
	!nineCameraLauncher.includes('camera-drafts.json') ||
	!nineCameraLauncher.includes('testCameras.map((camera) => camera.config)')
) {
	throw new Error('Nine-camera demo server must retain drafts and start from camera tables');
}
const fourKSource = await readFile(
	resolve('../crates/test-camera/testdata/big-buck-bunny-3840x2160-h264.mp4')
);
if (
	fourKSource.byteLength > 50_000_000 ||
	createHash('sha256').update(fourKSource).digest('hex') !==
		'21be06202908ddfb5adaa53cb63f8b0564fcab446045bc37be7b8faece6a564c'
) {
	throw new Error('Committed 4K Big Buck Bunny source must match its reviewed fixture');
}

for (const flagship of [
	{
		label: 'Public demo wizard',
		story: publicDemoWizardStory,
		sources: [
			'demo/public-demo-wizard.story.ts',
			'demo/public-demo-wizard.demo.ts',
			'playwright.public-demo-wizard.config.ts'
		],
		playwrightConfig: 'playwright.public-demo-wizard.config.ts',
		testMatch: "testMatch: '**/public-demo-wizard.demo.ts'"
	},
	{
		label: 'Python AI detection',
		story: pythonAiDetectionStory,
		sources: [
			'demo/python-ai-detection.story.ts',
			'demo/python-ai-detection.demo.ts',
			'playwright.python-ai-detection.config.ts'
		],
		playwrightConfig: 'playwright.python-ai-detection.config.ts',
		testMatch: "testMatch: '**/python-ai-detection.demo.ts'"
	}
]) {
	const flagshipIssues = validateStoryScenarioMetadata(flagship.story);
	if (flagshipIssues.length > 0) {
		throw new Error(
			`${flagship.story.storyId}: ${flagshipIssues.map((issue) => `${issue.path} ${issue.message}`).join('; ')}`
		);
	}
	if (!scenariosById.has(flagship.story.paper.scenarioId)) {
		throw new Error(
			`${flagship.label} story has no Paper scenario: ${flagship.story.paper.scenarioId}`
		);
	}
	if (flagship.story.demo.viewport.width % 2 || flagship.story.demo.viewport.height % 2) {
		throw new Error(`${flagship.label} viewport must use even H.264 dimensions`);
	}
	for (const source of flagship.sources) {
		await readFile(resolve(source));
	}
	const configSource = await readFile(resolve(flagship.playwrightConfig), 'utf8');
	if (!configSource.includes(flagship.testMatch)) {
		throw new Error(`${flagship.label} Playwright config must select only its own recorder`);
	}
}

const overviewIssues = validateStoryScenarioMetadata(overviewKeepPeekTourMovie.metadata);
if (overviewIssues.length > 0) {
	throw new Error(
		`${overviewKeepPeekTourMovie.metadata.storyId}: ${overviewIssues.map((issue) => `${issue.path} ${issue.message}`).join('; ')}`
	);
}
if (
	overviewKeepPeekTourMovie.metadata.demo!.viewport.width % 2 ||
	overviewKeepPeekTourMovie.metadata.demo!.viewport.height % 2
) {
	throw new Error('Overview tour viewport must use even H.264 dimensions');
}
for (const scene of overviewKeepPeekTourMovie.scenes) {
	if (!assetIds.has(scene.sourceAssetId)) {
		throw new Error(`Overview tour references unregistered source asset: ${scene.sourceAssetId}`);
	}
}
for (const source of [
	'demo/movies/overview-keeppeek-tour.movie.ts',
	'scripts/render-flagship-movies.ts',
	'scripts/flagship-movies.spec.ts'
]) {
	await readFile(resolve(source));
}

const previewSource = await readFile(resolve('visual-harness/local-preview.ts'), 'utf8');
for (const assetId of storybookAssetIds) {
	if (!previewSource.includes(`'${assetId}':`)) {
		throw new Error(`Local preview does not mount demo asset: ${assetId}`);
	}
}
if (
	!previewSource.includes('__keepPeekDemoStart') ||
	!previewSource.includes('dataset.demoReady')
) {
	throw new Error('Local preview must emit the explicit demo-start signal');
}

const packageManifest = JSON.parse(await readFile(resolve('package.json'), 'utf8')) as {
	scripts: Record<string, string>;
};
if (
	packageManifest.scripts['demo:render'] !==
	'bun run demo:render:storybook && bun run demo:render:camera-lifecycle && bun run demo:render:nine-camera && bun run demo:render:public-demo-wizard && bun run demo:render:python-ai-detection'
) {
	throw new Error('demo:render must invoke every canonical recorder');
}
if (
	packageManifest.scripts['demo:gate'] !==
	'bun run demo:typecheck && bun run demo:check && bun run demo:render'
) {
	throw new Error('demo:gate must validate contracts before recording every canonical demo');
}
if (
	packageManifest.scripts['demo:render:camera-lifecycle'] !==
	'bun run test:e2e:prepare && playwright test --config playwright.demo.config.ts'
) {
	throw new Error('Camera lifecycle demo must use its real-server Playwright configuration');
}
if (
	packageManifest.scripts['demo:render:nine-camera'] !==
	'bun run demo:fixtures:prepare && bun run test:e2e:prepare && playwright test --config playwright.nine-camera-demo.config.ts'
) {
	throw new Error(
		'Nine-camera demo must prepare its fixture and use its real-server configuration'
	);
}
if (
	packageManifest.scripts['demo:render:public-demo-wizard'] !==
	'bun run test:e2e:prepare && playwright test --config playwright.public-demo-wizard.config.ts'
) {
	throw new Error('Public demo wizard must use its real-server Playwright configuration');
}
if (
	packageManifest.scripts['demo:render:python-ai-detection'] !==
	'bun run test:e2e:prepare && playwright test --config playwright.python-ai-detection.config.ts'
) {
	throw new Error('Python AI detection demo must use its real-server Playwright configuration');
}
if (packageManifest.scripts['demo:render:flagship'] !== 'bun scripts/render-flagship-movies.ts') {
	throw new Error('Flagship movie assembler script must stay wired in package.json');
}
if (
	packageManifest.scripts['demo:render:narrated'] !==
	'bun run demo:render && bun run demo:narrate:all'
) {
	throw new Error('Narrated demo rendering must preserve silent sources before Azure synthesis');
}
const generationWorkflow = await readFile(
	resolve('..', '.github/workflows/generate-demo-videos.yml'),
	'utf8'
);
for (const requiredText of [
	'name: Generate Demo Videos',
	'bun run demo:render',
	'bun run demo:narrate:all',
	'client-id: ${{ secrets.AZURE_CLIENT_ID }}',
	'AZURE_SPEECH_REGION',
	'AZURE_SPEECH_RESOURCE_ID: ${{ secrets.AZURE_SPEECH_RESOURCE_ID }}',
	'AZURE_SPEECH_AUTH_TOKEN',
	'en-US-Andrew:DragonHDLatestNeural',
	'src/lib/server/storybook/azure-speech-tts.spec.ts',
	'src/lib/server/storybook/demo-narration.spec.ts',
	'scripts/demo-director.spec.ts',
	'scripts/flagship-movies.spec.ts',
	'sample_rate == "48000"',
	'.freezeDurationMs <= 200',
	'bun run demo:publish:prepare',
	"find test-results/demo-videos -name '*.webm'",
	'stream=codec_name,codec_type,pix_fmt',
	'name: keeppeek-demo-videos'
]) {
	if (!generationWorkflow.includes(requiredText)) {
		throw new Error(`Demo generation workflow is missing: ${requiredText}`);
	}
}
const publishingWorkflow = await readFile(
	resolve('..', '.github/workflows/publish-demo-videos.yml'),
	'utf8'
);
for (const requiredText of [
	'workflows: [Generate Demo Videos]',
	'name: keeppeek-demo-videos',
	'path: demo-videos',
	'client-id: ${{ secrets.AZURE_CLIENT_ID }}',
	'AZURE_DEMO_BASE_URL'
]) {
	if (!publishingWorkflow.includes(requiredText)) {
		throw new Error(`Demo publishing workflow is missing: ${requiredText}`);
	}
}

const bookGallery = await readFile(resolve('..', 'book/src/demo-videos.md'), 'utf8');

for (const assetId of assetIds) {
	if (!bookGallery.includes(`${assetId}.mp4`) || !bookGallery.includes(`${assetId}.vtt`)) {
		throw new Error(`Book demo gallery is missing video or captions for: ${assetId}`);
	}
}

console.log(
	`Demo registry verified: ${demoScenarios.length} interactive Storybook scenario(s), ${realServerAssetIds.size} real-server Playwright stories, 1 multi-scene flagship movie (${assetIds.size} total)`
);
