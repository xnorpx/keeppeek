import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream, existsSync, statSync } from 'node:fs';
import { copyFile, mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium, type Browser, type Page } from 'playwright';

const UPSTREAM_REPO_URL = 'https://github.com/intel-iot-devkit/sample-videos.git';
const UPSTREAM_COMMIT_SHA = '57978890822836f2b4743852f04f62fc511757e4';
const UPSTREAM_LICENSE_SHA256 = 'e7edaaaeb0cd6da6a3dd97c54f3e8443ef027be685253fab64bf6eed2419ee7e';
const UPSTREAM_README_SHA256 = '77eac5b69b1901e7d349005dcdb118d83b1fa592b346f5f985fbae61a7a1123b';

const MAX_STILL_BYTES = 60_000;
const MIN_LUMINANCE_MEAN = 8;
const VIDEO_LOAD_TIMEOUT_MS = 15_000;
const VIDEO_SEEK_TIMEOUT_MS = 10_000;
const JPEG_QUALITIES = [0.84, 0.78, 0.72, 0.65, 0.58] as const;

type FrameSpec = {
	readonly outputName: string;
	readonly sourceVideo: string;
	readonly sourceSha256: string;
	readonly timestampSec: number;
	readonly width: number;
	readonly height: number;
	readonly description: string;
};

const FRAME_SPECS: readonly FrameSpec[] = [
	{
		outputName: 'front-door-person.jpg',
		sourceVideo: 'people-detection.mp4',
		sourceSha256: '18ffe8672d741e3e29c9d891d22c59d453720b086c25b35c88b393d55f92f693',
		timestampSec: 17.4,
		width: 768,
		height: 432,
		description: 'Overhead doorway entry with two people walking across the frame'
	},
	{
		outputName: 'driveway-car.jpg',
		sourceVideo: 'car-detection.mp4',
		sourceSha256: 'd31e0ebf194cc16e50eea784e7c3b0b1bb7976a4fb9b3fec26cb92a6704cca34',
		timestampSec: 16.5,
		width: 768,
		height: 432,
		description: 'Two passenger vehicles crossing an exterior driveway lane'
	},
	{
		outputName: 'backyard-cyclist.jpg',
		sourceVideo: 'person-bicycle-car-detection.mp4',
		sourceSha256: '452b11b7e0efbd019f1d9570d0c790e90416ad4ad29eec6003872d08443140ef',
		timestampSec: 47.0,
		width: 768,
		height: 432,
		description: 'Exterior parking lot with a cyclist and a passing vehicle'
	},
	{
		outputName: 'storefront-activity.jpg',
		sourceVideo: 'store-aisle-detection.mp4',
		sourceSha256: '3526fee39cac70d6366471e4324a6d63b337c8f8ab99c015521bee0d60ed6e04',
		timestampSec: 39.2,
		width: 720,
		height: 404,
		description: 'Retail aisle camera view with active shoppers'
	},
	{
		outputName: 'side-gate-evening.jpg',
		sourceVideo: 'worker-zone-detection.mp4',
		sourceSha256: 'b8b58b8100a81600bc42ee7ee082ced777b12a32a3619139ef289d27cbdcd284',
		timestampSec: 26.6,
		width: 960,
		height: 540,
		description: 'Marked concrete bay perimeter with a person crossing the zone line'
	},
	{
		outputName: 'hallway-entry.jpg',
		sourceVideo: 'face-demographics-walking.mp4',
		sourceSha256: '91af68da819a9c0caab06c6c21414e6ebdb378ff28fee90e1f937165bc1007c6',
		timestampSec: 21.3,
		width: 768,
		height: 432,
		description: 'Interior entry hallway with two people approaching the camera'
	}
] as const;

const repoRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)));
const sampleVideosDir = join(repoRoot, 'data', 'sample-videos');
const outputDir = join(repoRoot, 'ui', 'visual-harness', 'assets', 'sample-frames');

async function sha256File(filePath: string): Promise<string> {
	const bytes = await readFile(filePath);
	return createHash('sha256').update(bytes).digest('hex');
}

async function assertFileHash(filePath: string, expectedSha256: string): Promise<void> {
	const actual = await sha256File(filePath);
	if (actual !== expectedSha256) {
		throw new Error(`SHA-256 mismatch for ${filePath}: got ${actual}, expected ${expectedSha256}`);
	}
}

async function ensureSampleVideosClone(): Promise<void> {
	if (!existsSync(join(sampleVideosDir, '.git'))) {
		await mkdir(join(repoRoot, 'data'), { recursive: true });
		execFileSync('git', ['clone', '--depth', '1', UPSTREAM_REPO_URL, sampleVideosDir], {
			stdio: 'inherit'
		});
	}
	const headSha = execFileSync('git', ['-C', sampleVideosDir, 'rev-parse', 'HEAD'], {
		encoding: 'utf8'
	}).trim();
	if (headSha !== UPSTREAM_COMMIT_SHA) {
		throw new Error(
			`Unexpected sample-videos commit: got ${headSha}, expected ${UPSTREAM_COMMIT_SHA}`
		);
	}
	await assertFileHash(join(sampleVideosDir, 'LICENSE'), UPSTREAM_LICENSE_SHA256);
	await assertFileHash(join(sampleVideosDir, 'README.md'), UPSTREAM_README_SHA256);
	for (const spec of FRAME_SPECS) {
		await assertFileHash(join(sampleVideosDir, spec.sourceVideo), spec.sourceSha256);
	}
}

// Launch a Chromium-based browser that can decode H.264 MP4 frames natively.
async function launchVideoCapableBrowser(): Promise<Browser> {
	const launchPlans: Array<{ label: string; options: Parameters<typeof chromium.launch>[0] }> = [
		{ label: 'bundled chromium', options: { headless: true } },
		{ label: 'chrome channel', options: { channel: 'chrome', headless: true } },
		{ label: 'msedge channel', options: { channel: 'msedge', headless: true } }
	];
	const failures: string[] = [];
	for (const plan of launchPlans) {
		let browser: Browser | null = null;
		try {
			browser = await chromium.launch(plan.options);
			const page = await browser.newPage();
			const canPlayH264 = await page.evaluate(() =>
				document.createElement('video').canPlayType('video/mp4; codecs="avc1.42E01E"')
			);
			await page.close();
			if (canPlayH264 !== '') return browser;
			failures.push(`${plan.label}: H.264 MP4 playback unsupported`);
			await browser.close();
		} catch (error) {
			await browser?.close();
			failures.push(`${plan.label}: ${error instanceof Error ? error.message : String(error)}`);
		}
	}
	throw new Error(`No H.264-capable browser is available:\n${failures.join('\n')}`);
}

function createVideoServer(allowedFiles: ReadonlySet<string>): Promise<{
	baseUrl: string;
	close: () => Promise<void>;
}> {
	const handleRequest = (req: IncomingMessage, res: ServerResponse): void => {
		const rawPath = decodeURIComponent((req.url ?? '/').split('?')[0].slice(1));
		if (rawPath === '' || rawPath === 'index.html') {
			res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
			res.end(
				'<!doctype html><html><body style="margin:0;background:#000"><video id="v" muted playsinline preload="auto"></video></body></html>'
			);
			return;
		}
		if (!allowedFiles.has(rawPath)) {
			res.writeHead(404);
			res.end();
			return;
		}
		const filePath = join(sampleVideosDir, rawPath);
		const stat = statSync(filePath);
		const range = req.headers.range;
		if (range) {
			const [startPart, endPart] = range.replace(/^bytes=/, '').split('-');
			const start = Number.parseInt(startPart, 10);
			const end = endPart ? Number.parseInt(endPart, 10) : stat.size - 1;
			res.writeHead(206, {
				'Content-Range': `bytes ${start}-${end}/${stat.size}`,
				'Accept-Ranges': 'bytes',
				'Content-Length': end - start + 1,
				'Content-Type': 'video/mp4'
			});
			createReadStream(filePath, { start, end }).pipe(res);
			return;
		}
		res.writeHead(200, {
			'Content-Length': stat.size,
			'Content-Type': 'video/mp4',
			'Accept-Ranges': 'bytes'
		});
		createReadStream(filePath).pipe(res);
	};

	const server = createServer(handleRequest);
	return new Promise((resolveServer, rejectServer) => {
		server.on('error', rejectServer);
		server.listen(0, '127.0.0.1', () => {
			const address = server.address();
			if (!address || typeof address === 'string') {
				rejectServer(new Error('Local video server did not bind a TCP port'));
				return;
			}
			resolveServer({
				baseUrl: `http://127.0.0.1:${address.port}`,
				close: () =>
					new Promise<void>((resolveClose) => {
						server.close(() => resolveClose());
					})
			});
		});
	});
}

type EncodedCandidates = {
	meanLuminance: number;
	candidates: Array<{ quality: number; dataUrl: string }>;
};

async function renderFrameCandidates(page: Page, spec: FrameSpec): Promise<EncodedCandidates> {
	return page.evaluate(
		async ({
			sourceVideo,
			timestampSec,
			width,
			height,
			qualities,
			loadTimeoutMs,
			seekTimeoutMs
		}) => {
			const video = document.getElementById('v') as HTMLVideoElement | null;
			if (!video) throw new Error('Video element is missing');
			video.src = `/${encodeURIComponent(sourceVideo)}`;
			video.load();
			await new Promise<void>((resolveLoad, rejectLoad) => {
				const timer = setTimeout(
					() => rejectLoad(new Error(`Load timeout: ${sourceVideo}`)),
					loadTimeoutMs
				);
				video.onloadeddata = () => {
					clearTimeout(timer);
					resolveLoad();
				};
				video.onerror = () => {
					clearTimeout(timer);
					rejectLoad(new Error(`Video decode error: ${sourceVideo}`));
				};
			});
			const clampedTime = Math.max(0.1, Math.min(video.duration - 0.1, timestampSec));
			await new Promise<void>((resolveSeek, rejectSeek) => {
				const timer = setTimeout(
					() => rejectSeek(new Error(`Seek timeout: ${sourceVideo}`)),
					seekTimeoutMs
				);
				video.onseeked = () => {
					clearTimeout(timer);
					resolveSeek();
				};
				video.currentTime = clampedTime;
			});

			const canvas = document.createElement('canvas');
			canvas.width = width;
			canvas.height = height;
			const context = canvas.getContext('2d', { willReadFrequently: true });
			if (!context) throw new Error('Canvas 2D context is unavailable');
			context.drawImage(video, 0, 0, width, height);

			const image = context.getImageData(0, 0, width, height).data;
			let luminanceSum = 0;
			for (let offset = 0; offset < image.length; offset += 16) {
				luminanceSum += (image[offset] + image[offset + 1] + image[offset + 2]) / 3;
			}
			const meanLuminance = luminanceSum / (image.length / 16);
			return {
				meanLuminance,
				candidates: qualities.map((quality) => ({
					quality,
					dataUrl: canvas.toDataURL('image/jpeg', quality)
				}))
			};
		},
		{
			sourceVideo: spec.sourceVideo,
			timestampSec: spec.timestampSec,
			width: spec.width,
			height: spec.height,
			qualities: [...JPEG_QUALITIES],
			loadTimeoutMs: VIDEO_LOAD_TIMEOUT_MS,
			seekTimeoutMs: VIDEO_SEEK_TIMEOUT_MS
		}
	);
}

async function extractStillBytes(
	page: Page,
	spec: FrameSpec
): Promise<{ bytes: Buffer; quality: number; meanLuminance: number }> {
	const encoded = await renderFrameCandidates(page, spec);
	if (encoded.meanLuminance < MIN_LUMINANCE_MEAN) {
		throw new Error(
			`Extracted frame ${spec.outputName} appears blank (mean luminance ${encoded.meanLuminance.toFixed(1)})`
		);
	}
	for (const candidate of encoded.candidates) {
		const bytes = Buffer.from(candidate.dataUrl.split(',')[1], 'base64');
		if (bytes.byteLength <= MAX_STILL_BYTES) {
			return { bytes, quality: candidate.quality, meanLuminance: encoded.meanLuminance };
		}
	}
	throw new Error(`Unable to fit ${spec.outputName} within ${MAX_STILL_BYTES} bytes`);
}

function buildAttributionReadme(): string {
	const rows = FRAME_SPECS.map(
		(spec) =>
			`| \`${spec.outputName}\` | \`${spec.sourceVideo}\` | \`${spec.timestampSec.toFixed(1)}s\` | \`${spec.width}×${spec.height}\` | ${spec.description} |`
	).join('\n');
	return `# Sample camera frames (CC-BY-4.0)

These JPEG stills are extracted from Intel's archived [\`intel-iot-devkit/sample-videos\`](https://github.com/intel-iot-devkit/sample-videos) repository at pinned commit \`${UPSTREAM_COMMIT_SHA}\` for KeepPeek Storybook demo stories and book screenshots.

- **License:** [Creative Commons Attribution 4.0 International (CC-BY-4.0)](./LICENSE-INTEL-CC-BY-4.0.txt)
- **Upstream \`LICENSE\` SHA-256:** \`${UPSTREAM_LICENSE_SHA256}\`
- **Upstream \`README.md\` SHA-256:** \`${UPSTREAM_README_SHA256}\`
- **Modifications:** Individual keyframes were extracted as JPEG stills and scaled to compact web-ready sizes by \`ui/scripts/prepare-demo-media-fixtures.ts\`.

| Still | Upstream video | Timestamp | Dimensions | Scene |
| ----- | -------------- | --------- | ---------- | ----- |
${rows}

Regenerate these stills from a verified clone of \`data/sample-videos/\`:

\`\`\`sh
bun ui/scripts/prepare-demo-media-fixtures.ts
\`\`\`
`;
}

async function main(): Promise<void> {
	await ensureSampleVideosClone();
	await mkdir(outputDir, { recursive: true });
	await copyFile(join(sampleVideosDir, 'LICENSE'), join(outputDir, 'LICENSE-INTEL-CC-BY-4.0.txt'));
	await writeFile(join(outputDir, 'README.md'), buildAttributionReadme(), 'utf8');

	const allowedFiles = new Set(FRAME_SPECS.map((spec) => spec.sourceVideo));
	const server = await createVideoServer(allowedFiles);
	let browser: Browser | null = null;
	try {
		browser = await launchVideoCapableBrowser();
		const page = await browser.newPage();
		await page.goto(`${server.baseUrl}/index.html`);
		const report: Array<{ file: string; bytes: number; quality: number; dimensions: string }> = [];
		for (const spec of FRAME_SPECS) {
			const extracted = await extractStillBytes(page, spec);
			await writeFile(join(outputDir, spec.outputName), extracted.bytes);
			report.push({
				file: spec.outputName,
				bytes: extracted.bytes.byteLength,
				quality: extracted.quality,
				dimensions: `${spec.width}x${spec.height}`
			});
		}
		console.log(JSON.stringify({ commit: UPSTREAM_COMMIT_SHA, frames: report }, null, 2));
	} finally {
		await browser?.close();
		await server.close();
	}
}

await main();
