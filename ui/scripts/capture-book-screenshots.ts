import { mkdir, stat, writeFile } from 'node:fs/promises';
import { basename, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { deflateSync } from 'node:zlib';
import { chromium, type Browser, type Page } from 'playwright';
import { createServer } from 'vite';

const VIEWPORT = { width: 1280, height: 800 } as const;
const MAX_SCREENSHOT_BYTES = 200_000;
const READY_TIMEOUT_MS = 15_000;
const MEDIA_WAIT_TIMEOUT_MS = 8_000;

type ScreenCaptureSpec = {
	readonly fileName: string;
	readonly scenarioId: string;
	readonly demoAssetId: string;
	readonly theme: 'dark' | 'light';
	readonly prepare?: (page: Page) => Promise<void>;
};

const SCREEN_SPECS: readonly ScreenCaptureSpec[] = [
	{
		fileName: '01-live-wall-dark.png',
		scenarioId: 'peek.desktop.layout-editor',
		demoAssetId: 'peek.desktop.layout-editor',
		theme: 'dark',
		prepare: prepareLiveWall
	},
	{
		fileName: '02-live-wall-light.png',
		scenarioId: 'peek.desktop.layout-editor',
		demoAssetId: 'peek.desktop.layout-editor',
		theme: 'light',
		prepare: prepareLiveWall
	},
	{
		fileName: '03-viewer-digital-zoom.png',
		scenarioId: 'peek.desktop.live-wall',
		demoAssetId: 'viewer.desktop.digital-zoom',
		theme: 'dark',
		prepare: async (page) => {
			await page.locator('button[aria-label="Digital zoom in"]').click();
			const viewport = page.locator('[aria-label="Digital zoom viewport"]');
			await viewport.focus();
			await viewport.press('ArrowLeft');
			await viewport.press('ArrowLeft');
			await viewport.press('ArrowDown');
			await waitAnimationFrames(page, 4);
		}
	},
	{
		fileName: '04-keep-timeline-export.png',
		scenarioId: 'keep.desktop.timeline-anatomy',
		demoAssetId: 'keep.desktop.timeline-export',
		theme: 'dark'
	},
	{
		fileName: '05-events-detail-activity.png',
		scenarioId: 'events.desktop.browse',
		demoAssetId: 'events.desktop.search-review',
		theme: 'dark',
		prepare: async (page) => {
			await page.locator('[data-event-card="front-door:evt-person-porch"]').click();
			await page.locator('[data-event-detail]').waitFor({ state: 'visible' });
			await waitAnimationFrames(page, 4);
		}
	},
	{
		fileName: '06-camera-wizard-catalog.png',
		scenarioId: 'cameras.desktop.add-wizard',
		demoAssetId: 'cameras.desktop.catalog-guided-setup',
		theme: 'dark',
		prepare: async (page) => {
			await page.locator('[data-demo-action="use-discovery-match"]').click();
			await waitAnimationFrames(page, 4);
		}
	},
	{
		fileName: '07-camera-controls-ptz.png',
		scenarioId: 'camera.desktop.details-ptz',
		demoAssetId: 'camera.desktop.details-ptz',
		theme: 'dark',
		prepare: async (page) => {
			await page
				.locator('[data-camera-ptz-control="desktop"] button:has-text("Driveway gate")')
				.click();
			await page.waitForTimeout(450);
		}
	},
	{
		fileName: '08-system-health-diagnosis.png',
		scenarioId: 'health.desktop.overview',
		demoAssetId: 'health.desktop.triage-diagnosis',
		theme: 'dark'
	},
	{
		fileName: '09-home-assistant-and-integrations.png',
		scenarioId: 'settings.desktop.integrations',
		demoAssetId: 'home-assistant.desktop.card',
		theme: 'dark',
		prepare: async (page) => {
			await page.locator('button:has-text("Load sources")').click();
			await page.locator('[data-demo-sources-loaded="true"]').waitFor({ state: 'visible' });
			await page.waitForTimeout(350);
		}
	}
] as const;

const repoRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)));
const uiRoot = join(repoRoot, 'ui');
const screensDir = join(repoRoot, 'book', 'src', 'images', 'screens');

async function prepareLiveWall(page: Page): Promise<void> {
	await page.locator('[aria-label="Layout presets"] button:has-text("1+3")').click();
	await page.locator('[data-peek-layout-editor] header button:has-text("Done")').click();
	await page.locator('button[aria-label="Wall display settings"]').click();
	await page.locator('div[aria-label="Wall display settings"] label:has-text("Hairline")').click();
	await page
		.locator('div[aria-label="Wall display settings"] label:has-text("Cover (cropped)")')
		.click();
	await page.locator('button[aria-label="Save display settings"]').click();
	await page.keyboard.press('Escape');
	await waitAnimationFrames(page, 4);
}

async function waitAnimationFrames(page: Page, count: number): Promise<void> {
	await page.evaluate(async (frames) => {
		for (let i = 0; i < frames; i += 1) {
			await new Promise<void>((resolveFrame) => requestAnimationFrame(() => resolveFrame()));
		}
	}, count);
}

async function waitForVisibleMedia(page: Page): Promise<void> {
	await page.evaluate(async (timeoutMs) => {
		const deadline = performance.now() + timeoutMs;
		const collectElements = <T extends Element>(
			root: Document | ShadowRoot,
			selector: string
		): T[] => {
			const results: T[] = [...root.querySelectorAll<T>(selector)];
			for (const element of root.querySelectorAll<HTMLElement>('*')) {
				if (element.shadowRoot) {
					results.push(...collectElements<T>(element.shadowRoot, selector));
				}
			}
			return results;
		};

		const images = collectElements<HTMLImageElement>(document, 'img');
		await Promise.all(
			images.map(async (image) => {
				if (image.complete && image.naturalWidth > 0) return;
				await new Promise<void>((resolveImage) => {
					const timer = setTimeout(resolveImage, Math.max(250, deadline - performance.now()));
					image.addEventListener(
						'load',
						() => {
							clearTimeout(timer);
							resolveImage();
						},
						{ once: true }
					);
					image.addEventListener(
						'error',
						() => {
							clearTimeout(timer);
							resolveImage();
						},
						{ once: true }
					);
				});
			})
		);

		const videos = collectElements<HTMLVideoElement>(document, 'video');
		for (const video of videos) {
			while (video.readyState < 2 && performance.now() < deadline) {
				await new Promise<void>((resolveTick) => setTimeout(resolveTick, 50));
			}
		}
	}, MEDIA_WAIT_TIMEOUT_MS);
}

async function launchBrowser(): Promise<Browser> {
	const attempts: Array<Parameters<typeof chromium.launch>[0]> = [
		{ headless: true },
		{ channel: 'chrome', headless: true },
		{ channel: 'msedge', headless: true }
	];
	const errors: string[] = [];
	for (const options of attempts) {
		try {
			return await chromium.launch(options);
		} catch (error) {
			errors.push(error instanceof Error ? error.message : String(error));
		}
	}
	throw new Error(`Unable to launch a Chromium browser:\n${errors.join('\n')}`);
}

const CRC32_TABLE = (() => {
	const table = new Uint32Array(256);
	for (let n = 0; n < 256; n += 1) {
		let value = n;
		for (let bit = 0; bit < 8; bit += 1) {
			value = (value & 1) !== 0 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
		}
		table[n] = value >>> 0;
	}
	return table;
})();

function makePngChunk(type: string, data: Uint8Array): Buffer {
	const chunk = Buffer.alloc(12 + data.length);
	chunk.writeUInt32BE(data.length, 0);
	chunk.write(type, 4, 4, 'ascii');
	chunk.set(data, 8);
	let crc = 0xffffffff;
	for (let offset = 4; offset < 8 + data.length; offset += 1) {
		crc = CRC32_TABLE[(crc ^ chunk[offset]!) & 0xff]! ^ (crc >>> 8);
	}
	chunk.writeUInt32BE((crc ^ 0xffffffff) >>> 0, 8 + data.length);
	return chunk;
}

type ColorBox = {
	colors: Array<[number, number, number, number]>;
	minR: number;
	maxR: number;
	minG: number;
	maxG: number;
	minB: number;
	maxB: number;
	count: number;
};

function createColorBox(colors: Array<[number, number, number, number]>): ColorBox {
	let minR = 255;
	let maxR = 0;
	let minG = 255;
	let maxG = 0;
	let minB = 255;
	let maxB = 0;
	let count = 0;
	for (const [r, g, b, weight] of colors) {
		if (r < minR) minR = r;
		if (r > maxR) maxR = r;
		if (g < minG) minG = g;
		if (g > maxG) maxG = g;
		if (b < minB) minB = b;
		if (b > maxB) maxB = b;
		count += weight;
	}
	return { colors, minR, maxR, minG, maxG, minB, maxB, count };
}

function buildMedianCutPalette(rgba: Uint8Array, maxColors: number): Uint8Array {
	const histogram = new Map<number, number>();
	for (let offset = 0; offset < rgba.length; offset += 4) {
		const key =
			((rgba[offset]! >> 2) << 12) | ((rgba[offset + 1]! >> 2) << 6) | (rgba[offset + 2]! >> 2);
		histogram.set(key, (histogram.get(key) ?? 0) + 1);
	}
	const colors: Array<[number, number, number, number]> = [];
	for (const [key, count] of histogram) {
		colors.push([((key >> 12) & 63) << 2, ((key >> 6) & 63) << 2, (key & 63) << 2, count]);
	}
	const boxes: ColorBox[] = [createColorBox(colors)];
	while (boxes.length < maxColors) {
		let bestIndex = -1;
		let bestScore = -1;
		for (let i = 0; i < boxes.length; i += 1) {
			const box = boxes[i]!;
			if (box.colors.length < 2) continue;
			const span = Math.max(box.maxR - box.minR, box.maxG - box.minG, box.maxB - box.minB);
			const score = span * Math.sqrt(box.count);
			if (score > bestScore) {
				bestScore = score;
				bestIndex = i;
			}
		}
		if (bestIndex < 0) break;
		const box = boxes.splice(bestIndex, 1)[0]!;
		const rSpan = box.maxR - box.minR;
		const gSpan = box.maxG - box.minG;
		const bSpan = box.maxB - box.minB;
		const channel = rSpan >= gSpan && rSpan >= bSpan ? 0 : gSpan >= bSpan ? 1 : 2;
		box.colors.sort((left, right) => left[channel] - right[channel]);
		const half = box.count / 2;
		let running = 0;
		let split = 1;
		for (let i = 0; i < box.colors.length - 1; i += 1) {
			running += box.colors[i]![3];
			split = i + 1;
			if (running >= half) break;
		}
		boxes.push(createColorBox(box.colors.slice(0, split)), createColorBox(box.colors.slice(split)));
	}
	const palette = new Uint8Array(boxes.length * 3);
	for (let i = 0; i < boxes.length; i += 1) {
		const box = boxes[i]!;
		let sumR = 0;
		let sumG = 0;
		let sumB = 0;
		for (const [r, g, b, count] of box.colors) {
			sumR += r * count;
			sumG += g * count;
			sumB += b * count;
		}
		palette[i * 3] = Math.round(sumR / box.count);
		palette[i * 3 + 1] = Math.round(sumG / box.count);
		palette[i * 3 + 2] = Math.round(sumB / box.count);
	}
	return palette;
}

// Encode an indexed PNG when lossless RGBA exceeds the repository size budget.
// ponytail: Zero external PNG optimizer binaries needed; upgrade to oxipng/pngquant if installed.
function encodeIndexedPng(
	rgba: Uint8Array,
	width: number,
	height: number,
	maxColors: number
): Buffer {
	const palette = buildMedianCutPalette(rgba, maxColors);
	const paletteCount = palette.length / 3;
	const lookup = new Map<number, number>();
	const scanlines = Buffer.alloc((width + 1) * height);

	for (let y = 0; y < height; y += 1) {
		const rowOffset = y * (width + 1);
		scanlines[rowOffset] = 0;
		for (let x = 0; x < width; x += 1) {
			const pixelOffset = (y * width + x) * 4;
			const r = rgba[pixelOffset]!;
			const g = rgba[pixelOffset + 1]!;
			const b = rgba[pixelOffset + 2]!;
			const bucketKey = ((r >> 2) << 12) | ((g >> 2) << 6) | (b >> 2);
			let colorIndex = lookup.get(bucketKey);
			if (colorIndex === undefined) {
				let bestIndex = 0;
				let bestDist = Number.POSITIVE_INFINITY;
				for (let p = 0; p < paletteCount; p += 1) {
					const dr = r - palette[p * 3]!;
					const dg = g - palette[p * 3 + 1]!;
					const db = b - palette[p * 3 + 2]!;
					const dist = dr * dr * 2 + dg * dg * 4 + db * db;
					if (dist < bestDist) {
						bestDist = dist;
						bestIndex = p;
					}
				}
				colorIndex = bestIndex;
				lookup.set(bucketKey, colorIndex);
			}
			scanlines[rowOffset + 1 + x] = colorIndex;
		}
	}

	const signature = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
	const ihdr = Buffer.alloc(13);
	ihdr.writeUInt32BE(width, 0);
	ihdr.writeUInt32BE(height, 4);
	ihdr[8] = 8;
	ihdr[9] = 3;
	ihdr[10] = 0;
	ihdr[11] = 0;
	ihdr[12] = 0;
	const compressed = deflateSync(scanlines, { level: 9 });
	return Buffer.concat([
		signature,
		makePngChunk('IHDR', ihdr),
		makePngChunk('PLTE', palette),
		makePngChunk('IDAT', compressed),
		makePngChunk('IEND', Buffer.alloc(0))
	]);
}

async function optimizePngUnderBudget(
	browser: Browser,
	rawPng: Buffer,
	outputPath: string
): Promise<{ bytes: number; indexedColors: number | null }> {
	if (rawPng.byteLength <= MAX_SCREENSHOT_BYTES) {
		await writeFile(outputPath, rawPng);
		return { bytes: rawPng.byteLength, indexedColors: null };
	}

	const decoderPage = await browser.newPage({ viewport: VIEWPORT });
	try {
		const dataUrl = `data:image/png;base64,${rawPng.toString('base64')}`;
		const pixels = await decoderPage.evaluate(async (source) => {
			const image = new Image();
			await new Promise<void>((resolveImage, rejectImage) => {
				image.onload = () => resolveImage();
				image.onerror = () => rejectImage(new Error('Unable to decode captured PNG'));
				image.src = source;
			});
			const canvas = document.createElement('canvas');
			canvas.width = image.naturalWidth;
			canvas.height = image.naturalHeight;
			const context = canvas.getContext('2d', { willReadFrequently: true });
			if (!context) throw new Error('Canvas 2D context is unavailable');
			context.drawImage(image, 0, 0);
			return {
				width: canvas.width,
				height: canvas.height,
				rgba: Array.from(context.getImageData(0, 0, canvas.width, canvas.height).data)
			};
		}, dataUrl);

		const rgba = new Uint8Array(pixels.rgba);
		for (const colorCount of [256, 192, 128, 96]) {
			const candidate = encodeIndexedPng(rgba, pixels.width, pixels.height, colorCount);
			if (candidate.byteLength <= MAX_SCREENSHOT_BYTES) {
				await writeFile(outputPath, candidate);
				return { bytes: candidate.byteLength, indexedColors: colorCount };
			}
		}
		throw new Error(
			`${basename(outputPath)} exceeded ${MAX_SCREENSHOT_BYTES} bytes even at 96 indexed colors`
		);
	} finally {
		await decoderPage.close();
	}
}

async function captureScreen(
	browser: Browser,
	baseUrl: string,
	spec: ScreenCaptureSpec
): Promise<{ fileName: string; bytes: number; indexedColors: number | null }> {
	const page = await browser.newPage({ viewport: VIEWPORT, colorScheme: spec.theme });
	const errors: string[] = [];
	page.on('pageerror', (error) => errors.push(error.message));
	page.on('console', (message) => {
		if (message.type() === 'error') errors.push(message.text());
	});

	try {
		const previewUrl = new URL('local-preview.html', baseUrl);
		previewUrl.searchParams.set('scenario', spec.scenarioId);
		previewUrl.searchParams.set('demo', 'true');
		previewUrl.searchParams.set('demoAsset', spec.demoAssetId);
		await page.goto(previewUrl.href);
		await page
			.locator('html[data-demo-ready="true"]')
			.waitFor({ state: 'attached', timeout: READY_TIMEOUT_MS });
		if (spec.prepare) await spec.prepare(page);

		await page.evaluate((theme) => {
			document.documentElement.classList.toggle('dark', theme === 'dark');
			document.documentElement.dataset.theme = theme;
			if (document.activeElement instanceof HTMLElement) {
				document.activeElement.blur();
			}
		}, spec.theme);
		await page.evaluate(() => document.fonts.ready);
		await waitForVisibleMedia(page);
		await waitAnimationFrames(page, 4);

		const frame = page.locator('[data-paper-scenario]').first();
		await frame.waitFor({ state: 'visible', timeout: READY_TIMEOUT_MS });
		const bounds = await frame.boundingBox();
		if (
			!bounds ||
			Math.round(bounds.width) !== VIEWPORT.width ||
			Math.round(bounds.height) !== VIEWPORT.height
		) {
			throw new Error(
				`${spec.fileName} rendered ${bounds?.width ?? 0}x${bounds?.height ?? 0}; expected ${VIEWPORT.width}x${VIEWPORT.height}`
			);
		}
		if (errors.length > 0) {
			throw new Error(`${spec.fileName} emitted browser errors:\n${errors.join('\n')}`);
		}

		const rawPng = await frame.screenshot({ type: 'png', animations: 'disabled' });
		const outputPath = join(screensDir, spec.fileName);
		const saved = await optimizePngUnderBudget(browser, rawPng, outputPath);
		const diskInfo = await stat(outputPath);
		if (diskInfo.size !== saved.bytes || diskInfo.size > MAX_SCREENSHOT_BYTES) {
			throw new Error(`Saved file size check failed for ${spec.fileName}`);
		}
		return { fileName: spec.fileName, bytes: saved.bytes, indexedColors: saved.indexedColors };
	} finally {
		await page.close();
	}
}

async function main(): Promise<void> {
	const requested = new Set(process.argv.slice(2));
	const selectedSpecs =
		requested.size === 0
			? SCREEN_SPECS
			: SCREEN_SPECS.filter((spec) => requested.has(spec.fileName));
	if (selectedSpecs.length === 0) {
		throw new Error(`No matching screenshot specs for: ${[...requested].join(', ')}`);
	}
	await mkdir(screensDir, { recursive: true });
	const server = await createServer({
		configFile: join(uiRoot, 'visual-harness', 'vite.local.config.ts'),
		logLevel: 'error',
		server: { host: '127.0.0.1', port: 0, strictPort: false }
	});
	let browser: Browser | null = null;
	try {
		await server.listen();
		const baseUrl = server.resolvedUrls?.local[0];
		if (!baseUrl) throw new Error('Visual preview server did not publish a local URL');
		browser = await launchBrowser();
		const results = [];
		for (const spec of selectedSpecs) {
			results.push(await captureScreen(browser, baseUrl, spec));
		}
		console.log(JSON.stringify({ viewport: VIEWPORT, screens: results }, null, 2));
	} finally {
		await browser?.close();
		await server.close();
	}
}

await main();
