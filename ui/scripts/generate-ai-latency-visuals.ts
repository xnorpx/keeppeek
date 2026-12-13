import { execFile } from 'node:child_process';
import { mkdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { chromium, type Browser, type Page } from 'playwright';

const execFileAsync = promisify(execFile);

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const UI_ROOT = resolve(SCRIPT_DIR, '..');
const REPO_ROOT = resolve(UI_ROOT, '..');
const OUTPUT_DIR = resolve(REPO_ROOT, 'book/src/images/external-analysis');

const CANVAS_WIDTH_PX = 1120;
const PNG_TARGET_WIDTH_PX = 1600;
const SVG_SIZE_BYTES_MAX = 30_000;
const PNG_SIZE_BYTES_MAX = 250_000;
const FFMPEG_TIMEOUT_MS = 15_000;
const OVERLAP_TOLERANCE_PX = 1.5;

const SANS_FONT =
	"'Archivo', -apple-system, BlinkMacSystemFont, 'Segoe UI', Inter, Helvetica, Arial, sans-serif";
const MONO_FONT =
	"'IBM Plex Mono', ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace";

const LICENSING_FOOTER_TEXT =
	"Python detector is reference example code only (AGPL-3.0-only); Ultralytics YOLO carries upstream AGPL-3.0 / Enterprise licensing; KeepPeek's public API (api/) is MIT-licensed.";

const PALETTE = {
	ground: '#0b0f17',
	card: '#131926',
	cardRaised: '#182133',
	cardSubtle: '#101624',
	border: '#243047',
	borderStrong: '#33415c',
	textPrimary: '#f8fafc',
	textBody: '#cbd5e1',
	textMuted: '#a6b6cc',
	blue: '#38bdf8',
	blueText: '#7dd3fc',
	blueFill: '#0e2438',
	blueBorder: '#1f5e8a',
	green: '#22c55e',
	greenText: '#4ade80',
	greenFill: '#0d261a',
	greenBorder: '#1e6b3f',
	amber: '#f59e0b',
	amberText: '#fbbf24',
	amberFill: '#291d0c',
	amberBorder: '#855312',
	orange: '#fb923c',
	orangeText: '#fdba74',
	purple: '#a855f7',
	purpleText: '#d8b4fe',
	purpleFill: '#211334',
	purpleBorder: '#6834a6',
	red: '#ef4444',
	redText: '#fca5a5',
	redFill: '#2a1216',
	redBorder: '#8c2a30'
} as const;

type DiagramSpec = {
	slug: string;
	heightPx: number;
	title: string;
	description: string;
	body: string;
};

type TextCollision = {
	first: string;
	second: string;
	overlapPx: number;
};

type FontEntry = {
	family: string;
	weight: number;
	relativePath: string;
};

const FONT_ENTRIES: readonly FontEntry[] = [
	{
		family: 'Archivo',
		weight: 400,
		relativePath: 'node_modules/@fontsource/archivo/files/archivo-latin-400-normal.woff2'
	},
	{
		family: 'Archivo',
		weight: 500,
		relativePath: 'node_modules/@fontsource/archivo/files/archivo-latin-500-normal.woff2'
	},
	{
		family: 'Archivo',
		weight: 600,
		relativePath: 'node_modules/@fontsource/archivo/files/archivo-latin-600-normal.woff2'
	},
	{
		family: 'Archivo',
		weight: 700,
		relativePath: 'node_modules/@fontsource/archivo/files/archivo-latin-700-normal.woff2'
	},
	{
		family: 'IBM Plex Mono',
		weight: 400,
		relativePath:
			'node_modules/@fontsource/ibm-plex-mono/files/ibm-plex-mono-latin-400-normal.woff2'
	},
	{
		family: 'IBM Plex Mono',
		weight: 500,
		relativePath:
			'node_modules/@fontsource/ibm-plex-mono/files/ibm-plex-mono-latin-500-normal.woff2'
	},
	{
		family: 'IBM Plex Mono',
		weight: 600,
		relativePath:
			'node_modules/@fontsource/ibm-plex-mono/files/ibm-plex-mono-latin-600-normal.woff2'
	},
	{
		family: 'IBM Plex Mono',
		weight: 700,
		relativePath:
			'node_modules/@fontsource/ibm-plex-mono/files/ibm-plex-mono-latin-700-normal.woff2'
	}
];

function escapeXml(value: string): string {
	return value
		.replaceAll('&', '&amp;')
		.replaceAll('<', '&lt;')
		.replaceAll('>', '&gt;')
		.replaceAll('"', '&quot;')
		.replaceAll("'", '&apos;');
}

function pill(options: {
	x: number;
	y: number;
	width: number;
	height?: number;
	label: string;
	fill: string;
	stroke: string;
	textColor: string;
	fontSize?: number;
}): string {
	const height = options.height ?? 24;
	const fontSize = options.fontSize ?? 11;
	const centerX = options.x + options.width / 2;
	const baselineY = options.y + height / 2 + fontSize * 0.35;
	return [
		`<rect x="${options.x}" y="${options.y}" width="${options.width}" height="${height}" rx="${height / 2}" fill="${options.fill}" stroke="${options.stroke}" stroke-width="1"/>`,
		`<text x="${centerX}" y="${baselineY}" fill="${options.textColor}" font-family="${MONO_FONT}" font-size="${fontSize}" font-weight="600" text-anchor="middle" letter-spacing="0.4">${escapeXml(options.label)}</text>`
	].join('\n');
}

function topAccentBar(x: number, y: number, width: number, color: string): string {
	return `<rect x="${x + 14}" y="${y}" width="${width - 28}" height="3" rx="1.5" fill="${color}"/>`;
}

function leftAccentBar(x: number, y: number, height: number, color: string): string {
	return `<rect x="${x}" y="${y + 14}" width="3.5" height="${height - 28}" rx="1.75" fill="${color}"/>`;
}

function checkIcon(cx: number, cy: number, color: string): string {
	return [
		`<circle cx="${cx}" cy="${cy}" r="7" fill="${PALETTE.greenFill}" stroke="${color}" stroke-width="1.3"/>`,
		`<path d="M${cx - 3.3} ${cy + 0.2} L${cx - 0.8} ${cy + 2.7} L${cx + 3.5} ${cy - 2.3}" fill="none" stroke="${color}" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>`
	].join('\n');
}

function crossIcon(cx: number, cy: number, color: string): string {
	return [
		`<circle cx="${cx}" cy="${cy}" r="7" fill="${PALETTE.redFill}" stroke="${color}" stroke-width="1.3"/>`,
		`<path d="M${cx - 2.7} ${cy - 2.7} L${cx + 2.7} ${cy + 2.7} M${cx + 2.7} ${cy - 2.7} L${cx - 2.7} ${cy + 2.7}" fill="none" stroke="${color}" stroke-width="1.5" stroke-linecap="round"/>`
	].join('\n');
}

function storageIcon(x: number, y: number): string {
	return [
		`<ellipse cx="${x + 10}" cy="${y + 4}" rx="9" ry="3.5" fill="${PALETTE.greenFill}" stroke="${PALETTE.green}" stroke-width="1.3"/>`,
		`<path d="M${x + 1} ${y + 4} V${y + 15} A9 3.5 0 0 0 ${x + 19} ${y + 15} V${y + 4}" fill="none" stroke="${PALETTE.green}" stroke-width="1.3"/>`,
		`<path d="M${x + 1} ${y + 9.5} A9 3.5 0 0 0 ${x + 19} ${y + 9.5}" fill="none" stroke="${PALETTE.green}" stroke-width="1.1"/>`
	].join('\n');
}

function gridWallIcon(x: number, y: number): string {
	return [
		`<rect x="${x}" y="${y}" width="8" height="7" rx="1.5" fill="${PALETTE.greenFill}" stroke="${PALETTE.green}" stroke-width="1.2"/>`,
		`<rect x="${x + 11}" y="${y}" width="8" height="7" rx="1.5" fill="${PALETTE.greenFill}" stroke="${PALETTE.green}" stroke-width="1.2"/>`,
		`<rect x="${x}" y="${y + 10}" width="8" height="7" rx="1.5" fill="${PALETTE.greenFill}" stroke="${PALETTE.green}" stroke-width="1.2"/>`,
		`<rect x="${x + 11}" y="${y + 10}" width="8" height="7" rx="1.5" fill="${PALETTE.greenFill}" stroke="${PALETTE.green}" stroke-width="1.2"/>`
	].join('\n');
}

function diagramHeader(options: {
	eyebrow: string;
	eyebrowWidth: number;
	eyebrowFill: string;
	eyebrowStroke: string;
	eyebrowText: string;
	title: string;
	subtitle: string;
	legend?: string;
}): string {
	return [
		pill({
			x: 32,
			y: 22,
			width: options.eyebrowWidth,
			height: 22,
			label: options.eyebrow,
			fill: options.eyebrowFill,
			stroke: options.eyebrowStroke,
			textColor: options.eyebrowText,
			fontSize: 10.5
		}),
		options.legend ?? '',
		`<text x="32" y="75" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="25" font-weight="700" letter-spacing="-0.3">${escapeXml(options.title)}</text>`,
		`<text x="32" y="99" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="14" font-weight="400">${escapeXml(options.subtitle)}</text>`
	].join('\n');
}

function wrapSvgDocument(spec: DiagramSpec): string {
	// Keep the canvas flat without a noisy background pattern so 1600px PNG output stays compact.
	const defs = [
		'<defs>',
		`<marker id="arrow-green" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M1 1.5 L8.5 5 L1 8.5 Z" fill="${PALETTE.green}"/></marker>`,
		`<marker id="arrow-blue" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M1 1.5 L8.5 5 L1 8.5 Z" fill="${PALETTE.blue}"/></marker>`,
		`<marker id="arrow-amber" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M1 1.5 L8.5 5 L1 8.5 Z" fill="${PALETTE.amber}"/></marker>`,
		`<marker id="arrow-purple" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M1 1.5 L8.5 5 L1 8.5 Z" fill="${PALETTE.purple}"/></marker>`,
		`<marker id="arrow-red" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M1 1.5 L8.5 5 L1 8.5 Z" fill="${PALETTE.red}"/></marker>`,
		'</defs>'
	].join('\n');

	return [
		`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${CANVAS_WIDTH_PX} ${spec.heightPx}" role="img" aria-labelledby="diagram-title diagram-desc">`,
		`<title id="diagram-title">${escapeXml(spec.title)}</title>`,
		`<desc id="diagram-desc">${escapeXml(spec.description)}</desc>`,
		defs,
		`<rect width="${CANVAS_WIDTH_PX}" height="${spec.heightPx}" rx="16" fill="${PALETTE.ground}"/>`,
		`<rect x="0.5" y="0.5" width="${CANVAS_WIDTH_PX - 1}" height="${spec.heightPx - 1}" rx="15.5" fill="none" stroke="${PALETTE.border}" stroke-width="1"/>`,
		spec.body,
		'</svg>',
		''
	].join('\n');
}

function buildIsolationLeftNodes(): string {
	return [
		`<rect x="32" y="218" width="160" height="196" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.borderStrong}" stroke-width="1.2"/>`,
		topAccentBar(32, 218, 160, PALETTE.green),
		`<rect x="50" y="238" width="32" height="22" rx="4" fill="${PALETTE.greenFill}" stroke="${PALETTE.green}" stroke-width="1.4"/>`,
		`<circle cx="66" cy="249" r="5.5" fill="none" stroke="${PALETTE.greenText}" stroke-width="1.6"/>`,
		`<path d="M82 245 L92 240 L92 258 L82 253 Z" fill="${PALETTE.greenFill}" stroke="${PALETTE.green}" stroke-width="1.3"/>`,
		`<text x="50" y="284" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="16" font-weight="700">IP Camera</text>`,
		`<text x="50" y="306" fill="${PALETTE.textBody}" font-family="${MONO_FONT}" font-size="12" font-weight="500">H.264 / H.265</text>`,
		`<line x1="50" y1="322" x2="174" y2="322" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="50" y="344" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Main + Sub streams</text>`,
		`<text x="50" y="366" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">RTSP / Reolink</text>`,
		`<text x="50" y="388" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="11">Encoded packets in</text>`,

		`<path d="M192 316 L220 316" fill="none" stroke="${PALETTE.green}" stroke-width="2.5" marker-end="url(#arrow-green)"/>`,

		`<rect x="226" y="160" width="224" height="312" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.greenBorder}" stroke-width="1.5"/>`,
		topAccentBar(226, 160, 224, PALETTE.green),
		pill({
			x: 244,
			y: 178,
			width: 188,
			height: 22,
			label: 'KEEPPEEK CORE (RUST)',
			fill: PALETTE.greenFill,
			stroke: PALETTE.greenBorder,
			textColor: PALETTE.greenText,
			fontSize: 10.5
		}),
		`<text x="244" y="223" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="15.5" font-weight="700">Zero-Copy Media Router</text>`,
		`<text x="244" y="245" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Forwards raw camera packets</text>`,
		`<text x="244" y="263" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">without touching pixel buffers.</text>`,

		`<rect x="244" y="284" width="188" height="44" rx="8" fill="${PALETTE.greenFill}" stroke="${PALETTE.greenBorder}" stroke-width="1"/>`,
		`<text x="258" y="303" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="13" font-weight="700">0% video decode</text>`,
		`<text x="258" y="320" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="11.5">No FFmpeg inside server</text>`,

		`<rect x="244" y="338" width="188" height="44" rx="8" fill="${PALETTE.greenFill}" stroke="${PALETTE.greenBorder}" stroke-width="1"/>`,
		`<text x="258" y="357" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="13" font-weight="700">0% re-encode</text>`,
		`<text x="258" y="374" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="11.5">Original GOP &amp; timestamps</text>`,

		`<line x1="244" y1="402" x2="432" y2="402" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="244" y="422" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Independent output queues:</text>`,
		`<text x="244" y="442" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="11.5">Top: Critical recording</text>`,
		`<text x="244" y="460" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="11.5">Bottom: Optional AI fanout</text>`,

		`<path d="M450 210 L492 210" fill="none" stroke="${PALETTE.green}" stroke-width="2.8" marker-end="url(#arrow-green)"/>`,
		`<path d="M450 416 L492 416" fill="none" stroke="${PALETTE.blue}" stroke-width="2.5" stroke-dasharray="6 4" marker-end="url(#arrow-blue)"/>`
	].join('\n');
}

function buildIsolationTopLane(): string {
	return [
		`<rect x="498" y="120" width="590" height="176" rx="12" fill="#0d1e17" stroke="${PALETTE.green}" stroke-width="1.5"/>`,
		pill({
			x: 516,
			y: 134,
			width: 244,
			height: 22,
			label: 'CRITICAL PATH — ALWAYS ISOLATED',
			fill: PALETTE.greenFill,
			stroke: PALETTE.greenBorder,
			textColor: PALETTE.greenText,
			fontSize: 10.5
		}),
		`<text x="1070" y="149" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600" text-anchor="end">ENCODED PASSTHROUGH</text>`,

		`<rect x="516" y="168" width="270" height="66" rx="10" fill="${PALETTE.card}" stroke="${PALETTE.greenBorder}" stroke-width="1.2"/>`,
		storageIcon(752, 180),
		`<text x="532" y="192" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="15" font-weight="700">Fragmented MP4 Storage</text>`,
		`<text x="532" y="212" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Direct-to-disk fMP4 segments</text>`,
		`<text x="532" y="227" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5">Original camera stream intact</text>`,

		`<rect x="802" y="168" width="268" height="66" rx="10" fill="${PALETTE.card}" stroke="${PALETTE.greenBorder}" stroke-width="1.2"/>`,
		gridWallIcon(1036, 181),
		`<text x="818" y="192" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="15" font-weight="700">Live WebRTC Wall</text>`,
		`<text x="818" y="212" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Low-latency browser &amp; HA view</text>`,
		`<text x="818" y="227" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5">Zero transcoding overhead</text>`,

		`<rect x="516" y="246" width="554" height="36" rx="8" fill="${PALETTE.greenFill}" stroke="${PALETTE.green}" stroke-width="1.4"/>`,
		checkIcon(564, 264, PALETTE.greenText),
		`<text x="582" y="269" fill="${PALETTE.greenText}" font-family="${SANS_FONT}" font-size="13.5" font-weight="700">+0 ms added to recording or live view — even if AI is slow or crashes</text>`,

		`<line x1="498" y1="312" x2="1088" y2="312" stroke="${PALETTE.borderStrong}" stroke-width="1.2" stroke-dasharray="6 5"/>`,
		pill({
			x: 630,
			y: 300,
			width: 326,
			height: 24,
			label: 'PROCESS & FAULT ISOLATION BOUNDARY',
			fill: PALETTE.ground,
			stroke: PALETTE.borderStrong,
			textColor: PALETTE.textBody,
			fontSize: 10.5
		})
	].join('\n');
}

function buildIsolationBottomLane(): string {
	return [
		`<rect x="498" y="330" width="590" height="200" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.borderStrong}" stroke-width="1.2"/>`,
		pill({
			x: 516,
			y: 344,
			width: 242,
			height: 22,
			label: 'OPTIONAL PATH — EXTERNAL AI',
			fill: PALETTE.blueFill,
			stroke: PALETTE.blueBorder,
			textColor: PALETTE.blueText,
			fontSize: 10.5
		}),
		`<text x="1070" y="359" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="11" text-anchor="end">examples/object_detection_service</text>`,

		`<rect x="516" y="378" width="172" height="104" rx="10" fill="${PALETTE.cardRaised}" stroke="${PALETTE.blueBorder}" stroke-width="1.2"/>`,
		topAccentBar(516, 378, 172, PALETTE.blue),
		`<text x="530" y="402" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600">1. WEBRTC STREAM</text>`,
		`<text x="530" y="423" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="13.5" font-weight="700">Encoded Sub-Stream</text>`,
		`<text x="530" y="443" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">H.264 / H.265 video</text>`,
		`<text x="530" y="461" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5">640×360 RTP / data</text>`,

		`<path d="M688 430 L706 430" fill="none" stroke="${PALETTE.amber}" stroke-width="2.2" marker-end="url(#arrow-amber)"/>`,

		`<rect x="712" y="378" width="178" height="104" rx="10" fill="${PALETTE.cardRaised}" stroke="${PALETTE.amberBorder}" stroke-width="1.2"/>`,
		topAccentBar(712, 378, 178, PALETTE.amber),
		`<text x="726" y="402" fill="${PALETTE.amberText}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600">2. PYTHON AI SERVICE</text>`,
		`<text x="726" y="423" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="13.5" font-weight="700">Decode + YOLO</text>`,
		`<text x="726" y="443" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Keyframes via ffmpeg</text>`,
		`<text x="726" y="461" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5">yolo11n.pt on CPU/GPU</text>`,

		`<path d="M890 430 L908 430" fill="none" stroke="${PALETTE.purple}" stroke-width="2.2" marker-end="url(#arrow-purple)"/>`,

		`<rect x="914" y="378" width="156" height="104" rx="10" fill="${PALETTE.cardRaised}" stroke="${PALETTE.purpleBorder}" stroke-width="1.2"/>`,
		topAccentBar(914, 378, 156, PALETTE.purple),
		`<text x="928" y="402" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600">3. ATOMIC PUBLISH</text>`,
		`<text x="928" y="423" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="13.5" font-weight="700">Protobuf API v1</text>`,
		`<text x="928" y="443" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">SQLite Events</text>`,
		`<text x="928" y="461" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5">Live UI + MQTT fanout</text>`,

		`<rect x="516" y="492" width="554" height="26" rx="6" fill="${PALETTE.cardSubtle}" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="793" y="509" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12" text-anchor="middle">AI crash or lag never touches KeepPeek: staged uploads expire cleanly and reconnect resumes.</text>`
	].join('\n');
}

function buildIsolationComparisonAndFooter(): string {
	return [
		`<rect x="32" y="548" width="516" height="122" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.redBorder}" stroke-width="1.2"/>`,
		leftAccentBar(32, 548, 122, PALETTE.red),
		pill({
			x: 52,
			y: 562,
			width: 170,
			height: 22,
			label: 'AVOIDED ARCHITECTURE',
			fill: PALETTE.redFill,
			stroke: PALETTE.redBorder,
			textColor: PALETTE.redText,
			fontSize: 10
		}),
		`<text x="234" y="578" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="15" font-weight="700">Snapshot Polling (Avoided)</text>`,
		crossIcon(59, 606, PALETTE.redText),
		`<text x="75" y="610" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Forces NVR to decode video or hammer camera HTTP endpoints for JPEGs.</text>`,
		crossIcon(59, 632, PALETTE.redText),
		`<text x="75" y="636" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Spikes server CPU/RAM and competes directly with recording disk I/O.</text>`,
		`<text x="52" y="658" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="11">Tightly coupled failure mode</text>`,

		`<rect x="572" y="548" width="516" height="122" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.greenBorder}" stroke-width="1.2"/>`,
		leftAccentBar(572, 548, 122, PALETTE.green),
		pill({
			x: 592,
			y: 562,
			width: 144,
			height: 22,
			label: 'KEEPPEEK DESIGN',
			fill: PALETTE.greenFill,
			stroke: PALETTE.greenBorder,
			textColor: PALETTE.greenText,
			fontSize: 10
		}),
		`<text x="748" y="578" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="15" font-weight="700">KeepPeek Encoded Forwarding</text>`,
		checkIcon(599, 606, PALETTE.greenText),
		`<text x="615" y="610" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Forwards raw H.264/H.265 sub-stream over WebRTC with zero server decode.</text>`,
		checkIcon(599, 632, PALETTE.greenText),
		`<text x="615" y="636" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Run AI locally or on a dedicated GPU host without touching KeepPeek core.</text>`,
		`<text x="592" y="658" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="11">Decoupled compute, storage, and alerts</text>`,

		`<rect x="32" y="684" width="1056" height="34" rx="8" fill="${PALETTE.cardSubtle}" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="48" y="705" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="11.5"><tspan fill="${PALETTE.textPrimary}" font-weight="700">Licensing: </tspan>${escapeXml(LICENSING_FOOTER_TEXT)}</text>`
	].join('\n');
}

function buildDiagramOne(): DiagramSpec {
	const legend = [
		`<circle cx="712" cy="33" r="4.5" fill="${PALETTE.green}"/>`,
		`<text x="723" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Critical recording</text>`,
		`<circle cx="844" cy="33" r="4.5" fill="${PALETTE.blue}"/>`,
		`<text x="855" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">WebRTC AI</text>`,
		`<circle cx="942" cy="33" r="4.5" fill="${PALETTE.amber}"/>`,
		`<text x="953" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Inference</text>`,
		`<circle cx="1024" cy="33" r="4.5" fill="${PALETTE.purple}"/>`,
		`<text x="1035" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Events</text>`
	].join('\n');

	const body = [
		diagramHeader({
			eyebrow: 'ARCHITECTURE & FAULT ISOLATION',
			eyebrowWidth: 234,
			eyebrowFill: PALETTE.greenFill,
			eyebrowStroke: PALETTE.greenBorder,
			eyebrowText: PALETTE.greenText,
			title: 'Zero Recording Impact: How External AI Stays Isolated from KeepPeek',
			subtitle:
				'Two decoupled paths leave KeepPeek Rust core: critical recording and live view never wait on external inference.',
			legend
		}),
		buildIsolationLeftNodes(),
		buildIsolationTopLane(),
		buildIsolationBottomLane(),
		buildIsolationComparisonAndFooter()
	].join('\n');

	return {
		slug: '01-recording-vs-ai-isolation',
		heightPx: 734,
		title: 'Zero Recording Impact: How External AI Stays Isolated from KeepPeek',
		description:
			'Architecture diagram showing KeepPeek recording and live view isolated on a zero-decode critical path while external Python AI consumes encoded WebRTC video out of process.',
		body
	};
}

function buildWaterfallGrid(): string {
	const ticks = [0, 250, 500, 750, 1000, 1250, 1500];
	const chartLeft = 354;
	const pxPerMs = 516 / 1500;
	const gridLines = ticks.map((ms) => {
		const x = Math.round(chartLeft + ms * pxPerMs);
		const label = ms === 0 ? '0 ms' : ms >= 1000 ? `${ms / 1000} s` : `${ms} ms`;
		return [
			`<line x1="${x}" y1="142" x2="${x}" y2="594" stroke="${PALETTE.border}" stroke-width="1" stroke-dasharray="${ms === 0 ? 'none' : '3 4'}"/>`,
			`<text x="${x}" y="135" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5" text-anchor="middle">${label}</text>`
		].join('\n');
	});

	return [
		`<rect x="32" y="114" width="1056" height="486" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.borderStrong}" stroke-width="1.2"/>`,
		`<text x="48" y="135" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600">PIPELINE HOP</text>`,
		`<text x="1070" y="135" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600" text-anchor="end">TYPICAL LAN / BUDGET</text>`,
		`<line x1="32" y1="142" x2="1088" y2="142" stroke="${PALETTE.border}" stroke-width="1"/>`,
		...gridLines
	].join('\n');
}

function buildWaterfallHopsOneTwo(): string {
	return [
		`<line x1="32" y1="224" x2="1088" y2="224" stroke="${PALETTE.border}" stroke-width="1"/>`,
		pill({
			x: 48,
			y: 155,
			width: 48,
			height: 20,
			label: 'HOP 1',
			fill: PALETTE.blueFill,
			stroke: PALETTE.blueBorder,
			textColor: PALETTE.blueText,
			fontSize: 9.5
		}),
		`<text x="104" y="169" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="14" font-weight="700">Camera Keyframe Wait (GOP)</text>`,
		`<text x="48" y="191" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Example decodes keyframes only.</text>`,
		`<text x="48" y="210" fill="${PALETTE.blueText}" font-family="${SANS_FONT}" font-size="11.2" font-weight="600">Tip: Set 1 s keyframe interval for snappiest alerts</text>`,

		`<rect x="354" y="156" width="172" height="26" rx="5" fill="${PALETTE.blue}"/>`,
		`<text x="440" y="173" fill="${PALETTE.ground}" font-family="${MONO_FONT}" font-size="10.5" font-weight="700" text-anchor="middle">~500 ms avg (1 s GOP)</text>`,
		`<rect x="526" y="156" width="172" height="26" rx="5" fill="${PALETTE.blueFill}" stroke="${PALETTE.blue}" stroke-width="1.2" stroke-dasharray="4 3"/>`,
		`<text x="612" y="173" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600" text-anchor="middle">~1,000 ms avg (2 s GOP)</text>`,
		`<line x1="698" y1="169" x2="862" y2="169" stroke="${PALETTE.blue}" stroke-width="1.4" stroke-dasharray="3 3" marker-end="url(#arrow-blue)"/>`,
		`<text x="780" y="203" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5" text-anchor="middle">worst-case 2,000 ms at 2 s GOP</text>`,
		`<text x="1070" y="171" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="13" font-weight="700" text-anchor="end">0–2,000 ms</text>`,
		`<text x="1070" y="190" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="11" text-anchor="end">avg ~500 ms (1 s GOP)</text>`,

		`<line x1="32" y1="278" x2="1088" y2="278" stroke="${PALETTE.border}" stroke-width="1"/>`,
		pill({
			x: 48,
			y: 238,
			width: 48,
			height: 20,
			label: 'HOP 2',
			fill: PALETTE.blueFill,
			stroke: PALETTE.blueBorder,
			textColor: PALETTE.blueText,
			fontSize: 9.5
		}),
		`<text x="104" y="252" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="14" font-weight="700">WebRTC Stream RTT</text>`,
		`<text x="48" y="269" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="11.5">Camera → KeepPeek → Python (0% server decode)</text>`,

		`<line x1="526" y1="182" x2="526" y2="241" stroke="${PALETTE.blueBorder}" stroke-width="1.2" stroke-dasharray="2 2"/>`,
		`<rect x="526" y="241" width="12" height="22" rx="3" fill="${PALETTE.blue}"/>`,
		`<text x="548" y="256" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">~2–15 ms LAN encoded passthrough</text>`,
		`<text x="1070" y="252" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="13" font-weight="700" text-anchor="end">~2–15 ms</text>`,
		`<text x="1070" y="269" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5" text-anchor="end">LAN wire RTT</text>`
	].join('\n');
}

function buildWaterfallHopsThreeFour(): string {
	return [
		`<line x1="32" y1="354" x2="1088" y2="354" stroke="${PALETTE.border}" stroke-width="1"/>`,
		pill({
			x: 48,
			y: 292,
			width: 48,
			height: 20,
			label: 'HOP 3',
			fill: PALETTE.amberFill,
			stroke: PALETTE.amberBorder,
			textColor: PALETTE.amberText,
			fontSize: 9.5
		}),
		`<text x="104" y="306" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="14" font-weight="700">Local Keyframe Decode</text>`,
		`<text x="48" y="325" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">External ffmpeg subprocess on AI host</text>`,
		`<text x="48" y="343" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="11">Why --stream sub wins (~3× faster)</text>`,

		`<line x1="532" y1="263" x2="532" y2="292" stroke="${PALETTE.greenBorder}" stroke-width="1.2" stroke-dasharray="2 2"/>`,
		`<rect x="532" y="292" width="16" height="20" rx="3" fill="${PALETTE.green}"/>`,
		`<text x="558" y="306" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">640×360 sub-stream: ~10–35 ms</text>`,
		`<rect x="532" y="320" width="36" height="20" rx="3" fill="${PALETTE.amberFill}" stroke="${PALETTE.amber}" stroke-width="1.2"/>`,
		`<text x="578" y="334" fill="${PALETTE.textBody}" font-family="${MONO_FONT}" font-size="11.5">4K main stream: ~40–90 ms</text>`,
		`<text x="1070" y="308" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="13" font-weight="700" text-anchor="end">~10–35 ms</text>`,
		`<text x="1070" y="334" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="11" text-anchor="end">vs ~40–90 ms (4K)</text>`,

		`<line x1="32" y1="458" x2="1088" y2="458" stroke="${PALETTE.border}" stroke-width="1"/>`,
		pill({
			x: 48,
			y: 368,
			width: 48,
			height: 20,
			label: 'HOP 4',
			fill: PALETTE.amberFill,
			stroke: PALETTE.amberBorder,
			textColor: PALETTE.amberText,
			fontSize: 9.5
		}),
		`<text x="104" y="382" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="14" font-weight="700">Model Inference (yolo11n.pt)</text>`,
		`<text x="48" y="402" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Side-by-side by AI host hardware</text>`,
		`<text x="48" y="421" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5">Bars aligned at sub decode end</text>`,

		`<line x1="546" y1="312" x2="546" y2="448" stroke="${PALETTE.amberBorder}" stroke-width="1.2" stroke-dasharray="3 3"/>`,
		`<rect x="546" y="368" width="18" height="21" rx="3" fill="${PALETTE.green}"/>`,
		`<text x="572" y="383" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">GPU / Apple Silicon: ~10–30 ms</text>`,
		`<rect x="546" y="396" width="68" height="21" rx="3" fill="${PALETTE.amber}"/>`,
		`<text x="622" y="411" fill="${PALETTE.amberText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">Modern CPU: ~60–180 ms</text>`,
		`<rect x="546" y="424" width="204" height="21" rx="3" fill="${PALETTE.orange}"/>`,
		`<text x="758" y="439" fill="${PALETTE.orangeText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">Edge / Pi: ~250–600 ms</text>`,

		`<text x="1070" y="383" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="12" font-weight="700" text-anchor="end">~10–30 ms</text>`,
		`<text x="1070" y="411" fill="${PALETTE.amberText}" font-family="${MONO_FONT}" font-size="12" font-weight="700" text-anchor="end">~60–180 ms</text>`,
		`<text x="1070" y="439" fill="${PALETTE.orangeText}" font-family="${MONO_FONT}" font-size="12" font-weight="700" text-anchor="end">~250–600 ms</text>`
	].join('\n');
}

function buildWaterfallHopsFiveSix(): string {
	return [
		`<line x1="32" y1="534" x2="1088" y2="534" stroke="${PALETTE.border}" stroke-width="1"/>`,
		pill({
			x: 48,
			y: 472,
			width: 48,
			height: 20,
			label: 'HOP 5',
			fill: PALETTE.purpleFill,
			stroke: PALETTE.purpleBorder,
			textColor: PALETTE.purpleText,
			fontSize: 9.5
		}),
		`<text x="104" y="486" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="14" font-weight="700">Publish RTT + Atomic Commit</text>`,
		`<text x="48" y="505" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Start → Chunk → Commit (SQLite + fsync)</text>`,
		`<text x="48" y="523" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5">Exported via Prometheus /metrics →</text>`,

		`<line x1="564" y1="389" x2="564" y2="473" stroke="${PALETTE.purpleBorder}" stroke-width="1.2" stroke-dasharray="2 2"/>`,
		`<rect x="564" y="473" width="14" height="22" rx="3" fill="${PALETTE.purple}"/>`,
		`<text x="588" y="488" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">~5–25 ms LAN</text>`,
		pill({
			x: 692,
			y: 473,
			width: 172,
			height: 22,
			label: 'CI p95 ≤ 2,000 ms',
			fill: PALETTE.purpleFill,
			stroke: PALETTE.purpleBorder,
			textColor: PALETTE.purpleText,
			fontSize: 10.5
		}),
		`<text x="588" y="522" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="9.5">keeppeek_external_analysis_event_publication_commit_latency_milliseconds</text>`,
		`<text x="1070" y="486" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="13" font-weight="700" text-anchor="end">~5–25 ms</text>`,
		`<text x="1070" y="504" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="10.5" text-anchor="end">CI ceiling ≤ 2,000 ms</text>`,

		pill({
			x: 48,
			y: 548,
			width: 48,
			height: 20,
			label: 'HOP 6',
			fill: PALETTE.purpleFill,
			stroke: PALETTE.purpleBorder,
			textColor: PALETTE.purpleText,
			fontSize: 9.5
		}),
		`<text x="104" y="562" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="14" font-weight="700">Live UI / Push / MQTT Fanout</text>`,
		`<text x="48" y="583" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Event router delivers to subscribed viewers</text>`,

		`<line x1="578" y1="495" x2="578" y2="549" stroke="${PALETTE.purpleBorder}" stroke-width="1.2" stroke-dasharray="2 2"/>`,
		`<rect x="578" y="549" width="12" height="22" rx="3" fill="${PALETTE.purpleText}"/>`,
		`<text x="600" y="564" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">~5–20 ms LAN</text>`,
		pill({
			x: 704,
			y: 549,
			width: 172,
			height: 22,
			label: 'CI p95 ≤ 2,500 ms',
			fill: PALETTE.purpleFill,
			stroke: PALETTE.purpleBorder,
			textColor: PALETTE.purpleText,
			fontSize: 10.5
		}),
		`<text x="1070" y="562" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="13" font-weight="700" text-anchor="end">~5–20 ms</text>`,
		`<text x="1070" y="583" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="10.5" text-anchor="end">CI ceiling ≤ 2,500 ms</text>`
	].join('\n');
}

function buildWaterfallSummaryAndFooter(): string {
	return [
		`<rect x="32" y="614" width="340" height="88" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.blueBorder}" stroke-width="1.2"/>`,
		topAccentBar(32, 614, 340, PALETTE.blue),
		`<text x="50" y="637" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="9.5" font-weight="600">FAST PATH (1 s GOP + SUB + GPU / APPLE SILICON)</text>`,
		`<text x="50" y="669" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="24" font-weight="700">~0.6 s median</text>`,
		`<text x="50" y="691" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Keyframe wait is ~80% of total alert time.</text>`,

		`<rect x="390" y="614" width="340" height="88" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.amberBorder}" stroke-width="1.2"/>`,
		topAccentBar(390, 614, 340, PALETTE.amber),
		`<text x="408" y="637" fill="${PALETTE.amberText}" font-family="${MONO_FONT}" font-size="9.5" font-weight="600">CPU PATH (2 s GOP + SUB + MODERN CPU)</text>`,
		`<text x="408" y="669" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="24" font-weight="700">~1.2 s median</text>`,
		`<text x="408" y="691" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">No GPU needed; sub-stream keeps CPU light.</text>`,

		`<rect x="748" y="614" width="340" height="88" rx="12" fill="#0d1e17" stroke="${PALETTE.green}" stroke-width="1.4"/>`,
		topAccentBar(748, 614, 340, PALETTE.green),
		`<text x="766" y="637" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="9.5" font-weight="600">KEEPPEEK RECORDING &amp; LIVE WALL IMPACT</text>`,
		`<text x="766" y="669" fill="${PALETTE.greenText}" font-family="${SANS_FONT}" font-size="24" font-weight="700">0 ms added</text>`,
		`<text x="766" y="691" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Zero server video decode on the core path.</text>`,

		`<rect x="32" y="716" width="1056" height="54" rx="8" fill="${PALETTE.cardSubtle}" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="48" y="737" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="11.5"><tspan fill="${PALETTE.textPrimary}" font-weight="700">Methodology: </tspan>Bars show illustrative typical LAN ranges (hardware-dependent). CI-enforced conformance ceilings: commit p95 ≤ 2,000 ms, fanout p95 ≤ 2,500 ms, RSS delta p95 ≤ 128 MiB.</text>`,
		`<text x="48" y="758" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="11.5"><tspan fill="${PALETTE.textPrimary}" font-weight="700">Licensing: </tspan>${escapeXml(LICENSING_FOOTER_TEXT)}</text>`
	].join('\n');
}

function buildDiagramTwo(): DiagramSpec {
	const legend = [
		`<circle cx="716" cy="33" r="4.5" fill="${PALETTE.blue}"/>`,
		`<text x="727" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Camera / WebRTC</text>`,
		`<circle cx="852" cy="33" r="4.5" fill="${PALETTE.amber}"/>`,
		`<text x="863" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Decode / YOLO</text>`,
		`<circle cx="972" cy="33" r="4.5" fill="${PALETTE.purple}"/>`,
		`<text x="983" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Commit / UI</text>`
	].join('\n');

	const body = [
		diagramHeader({
			eyebrow: 'END-TO-END LATENCY & RTT WATERFALL',
			eyebrowWidth: 256,
			eyebrowFill: PALETTE.amberFill,
			eyebrowStroke: PALETTE.amberBorder,
			eyebrowText: PALETTE.amberText,
			title: 'Where Every Millisecond Goes: Python AI Detection Latency & RTT',
			subtitle:
				'Hop-by-hop timeline from physical motion in front of a camera to live event alert in KeepPeek UI.',
			legend
		}),
		buildWaterfallGrid(),
		buildWaterfallHopsOneTwo(),
		buildWaterfallHopsThreeFour(),
		buildWaterfallHopsFiveSix(),
		buildWaterfallSummaryAndFooter()
	].join('\n');

	return {
		slug: '02-ai-latency-waterfall',
		heightPx: 786,
		title: 'Where Every Millisecond Goes: Python AI Detection Latency & RTT',
		description:
			'Horizontal waterfall showing camera GOP wait, WebRTC RTT, local ffmpeg decode, YOLO inference across hardware tiers, atomic protobuf commit, and live UI/MQTT fanout.',
		body
	};
}

function buildBackpressureLeftPanel(): string {
	return [
		`<rect x="32" y="116" width="468" height="466" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.redBorder}" stroke-width="1.4"/>`,
		topAccentBar(32, 116, 468, PALETTE.red),
		pill({
			x: 50,
			y: 132,
			width: 146,
			height: 22,
			label: 'UNBOUNDED QUEUE',
			fill: PALETTE.redFill,
			stroke: PALETTE.redBorder,
			textColor: PALETTE.redText,
			fontSize: 10.5
		}),
		`<text x="208" y="148" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="16" font-weight="700">FIFO Backlog Snowballs</text>`,

		`<rect x="50" y="168" width="432" height="148" rx="10" fill="${PALETTE.cardSubtle}" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="64" y="189" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12.5">Inference slower than camera FPS → backlog grows unbounded:</text>`,

		`<rect x="64" y="206" width="54" height="44" rx="6" fill="${PALETTE.redFill}" stroke="${PALETTE.red}" stroke-width="1.2" stroke-dasharray="3 2"/>`,
		`<text x="91" y="226" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="11.5" font-weight="700" text-anchor="middle">F42</text>`,
		`<text x="91" y="242" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="9.5" text-anchor="middle">stuck</text>`,

		`<rect x="124" y="206" width="42" height="44" rx="6" fill="${PALETTE.redFill}" stroke="${PALETTE.redBorder}" stroke-width="1"/>`,
		`<text x="145" y="232" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="11" text-anchor="middle">...</text>`,
		`<rect x="172" y="206" width="44" height="44" rx="6" fill="${PALETTE.redFill}" stroke="${PALETTE.redBorder}" stroke-width="1"/>`,
		`<text x="194" y="232" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="11" text-anchor="middle">F04</text>`,
		`<rect x="222" y="206" width="44" height="44" rx="6" fill="${PALETTE.redFill}" stroke="${PALETTE.redBorder}" stroke-width="1"/>`,
		`<text x="244" y="232" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="11" text-anchor="middle">F03</text>`,
		`<rect x="272" y="206" width="44" height="44" rx="6" fill="${PALETTE.redFill}" stroke="${PALETTE.redBorder}" stroke-width="1"/>`,
		`<text x="294" y="232" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="11" text-anchor="middle">F02</text>`,

		`<rect x="322" y="206" width="54" height="44" rx="6" fill="${PALETTE.redFill}" stroke="${PALETTE.red}" stroke-width="1.4"/>`,
		`<text x="349" y="226" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="700" text-anchor="middle">F01</text>`,
		`<text x="349" y="242" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="9.5" text-anchor="middle">-34 s</text>`,

		`<path d="M376 228 L394 228" fill="none" stroke="${PALETTE.red}" stroke-width="2" marker-end="url(#arrow-red)"/>`,

		`<rect x="400" y="206" width="68" height="44" rx="6" fill="${PALETTE.cardRaised}" stroke="${PALETTE.redBorder}" stroke-width="1.2"/>`,
		`<text x="434" y="225" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="11.5" font-weight="700" text-anchor="middle">Model</text>`,
		`<text x="434" y="241" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="9.5" text-anchor="middle">on F01</text>`,

		`<text x="64" y="274" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">Queue depth: 42 → 120 → OOM</text>`,
		`<text x="64" y="296" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Newest motion (F42) waits behind dozens of stale frames.</text>`,

		`<rect x="50" y="330" width="432" height="126" rx="10" fill="${PALETTE.cardSubtle}" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="64" y="350" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600">LATENCY &amp; RAM OVER TIME</text>`,
		`<path d="M74 432 L74 426 L154 416 L244 398 L334 378 L428 358 L428 432 Z" fill="${PALETTE.red}" opacity="0.1"/>`,
		`<line x1="74" y1="432" x2="462" y2="432" stroke="${PALETTE.borderStrong}" stroke-width="1"/>`,
		`<line x1="74" y1="364" x2="74" y2="432" stroke="${PALETTE.borderStrong}" stroke-width="1"/>`,
		`<path d="M74 426 L154 416 L244 398 L334 378 L428 358" fill="none" stroke="${PALETTE.red}" stroke-width="2.6"/>`,
		`<path d="M74 429 L164 421 L264 407 L354 391 L428 372" fill="none" stroke="${PALETTE.orange}" stroke-width="2" stroke-dasharray="5 4"/>`,
		`<circle cx="428" cy="358" r="4" fill="${PALETTE.red}"/>`,
		`<text x="190" y="370" fill="${PALETTE.redText}" font-family="${MONO_FONT}" font-size="11" font-weight="700">Latency: 30+ s late</text>`,
		`<text x="278" y="421" fill="${PALETTE.orangeText}" font-family="${MONO_FONT}" font-size="10.5">RAM climbs until crash</text>`,
		`<text x="462" y="447" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10" text-anchor="end">Time →</text>`,

		`<rect x="50" y="468" width="432" height="98" rx="10" fill="${PALETTE.redFill}" stroke="${PALETTE.redBorder}" stroke-width="1"/>`,
		crossIcon(71, 488, PALETTE.redText),
		`<text x="86" y="492" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="12.5">Detections arrive 30+ seconds after motion ends.</text>`,
		crossIcon(71, 514, PALETTE.redText),
		`<text x="86" y="518" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="12.5">Unbounded decoded frames exhaust RAM and crash.</text>`,
		crossIcon(71, 540, PALETTE.redText),
		`<text x="86" y="544" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="12.5">Stale alerts keep firing long after the driveway clears.</text>`
	].join('\n');
}

function buildBackpressureRightPipeline(): string {
	return [
		`<rect x="518" y="116" width="570" height="466" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.green}" stroke-width="1.4"/>`,
		topAccentBar(518, 116, 570, PALETTE.green),
		pill({
			x: 536,
			y: 132,
			width: 174,
			height: 22,
			label: 'KEEPPEEK EXAMPLE',
			fill: PALETTE.greenFill,
			stroke: PALETTE.greenBorder,
			textColor: PALETTE.greenText,
			fontSize: 10.5
		}),
		`<text x="722" y="148" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="16" font-weight="700">Bounded Drop-Oldest Pipeline</text>`,

		`<rect x="536" y="168" width="534" height="148" rx="10" fill="${PALETTE.cardSubtle}" stroke="${PALETTE.border}" stroke-width="1"/>`,

		`<rect x="548" y="180" width="160" height="72" rx="8" fill="${PALETTE.cardRaised}" stroke="${PALETTE.blueBorder}" stroke-width="1.2"/>`,
		`<text x="560" y="199" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="10.5" font-weight="700">1. ENCODED QUEUE</text>`,
		`<text x="560" y="216" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">4 frames / 8 MiB</text>`,
		`<rect x="560" y="226" width="30" height="16" rx="3" fill="${PALETTE.blueFill}" stroke="${PALETTE.blueBorder}" stroke-width="1"/>`,
		`<text x="575" y="238" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="9" text-anchor="middle">K2</text>`,
		`<rect x="594" y="226" width="30" height="16" rx="3" fill="${PALETTE.blueFill}" stroke="${PALETTE.blueBorder}" stroke-width="1"/>`,
		`<text x="609" y="238" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="9" text-anchor="middle">K3</text>`,
		`<rect x="628" y="226" width="30" height="16" rx="3" fill="${PALETTE.blueFill}" stroke="${PALETTE.blueBorder}" stroke-width="1"/>`,
		`<text x="643" y="238" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="9" text-anchor="middle">K4</text>`,
		`<rect x="662" y="226" width="34" height="16" rx="3" fill="${PALETTE.blue}"/>`,
		`<text x="679" y="238" fill="${PALETTE.ground}" font-family="${MONO_FONT}" font-size="9" font-weight="700" text-anchor="middle">NEW</text>`,

		`<path d="M628 252 L628 272" fill="none" stroke="${PALETTE.blue}" stroke-width="1.5" stroke-dasharray="3 2" marker-end="url(#arrow-blue)"/>`,
		`<text x="628" y="290" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="10" text-anchor="middle">K1 shed (oldest)</text>`,

		`<path d="M708 216 L728 216" fill="none" stroke="${PALETTE.amber}" stroke-width="2" marker-end="url(#arrow-amber)"/>`,

		`<rect x="734" y="180" width="154" height="72" rx="8" fill="${PALETTE.cardRaised}" stroke="${PALETTE.amberBorder}" stroke-width="1.2"/>`,
		`<text x="746" y="199" fill="${PALETTE.amberText}" font-family="${MONO_FONT}" font-size="10.5" font-weight="700">2. DECODED QUEUE</text>`,
		`<text x="746" y="216" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">1 frame / 24 MiB</text>`,
		`<rect x="746" y="226" width="130" height="16" rx="3" fill="${PALETTE.green}"/>`,
		`<text x="811" y="238" fill="${PALETTE.ground}" font-family="${MONO_FONT}" font-size="9.5" font-weight="700" text-anchor="middle">FRESHEST KEYFRAME</text>`,

		`<path d="M811 252 L811 272" fill="none" stroke="${PALETTE.amber}" stroke-width="1.5" stroke-dasharray="3 2" marker-end="url(#arrow-amber)"/>`,
		`<text x="811" y="290" fill="${PALETTE.amberText}" font-family="${MONO_FONT}" font-size="10" text-anchor="middle">Previous frame dropped</text>`,

		`<path d="M888 216 L908 216" fill="none" stroke="${PALETTE.purple}" stroke-width="2" marker-end="url(#arrow-purple)"/>`,

		`<rect x="914" y="180" width="144" height="72" rx="8" fill="${PALETTE.cardRaised}" stroke="${PALETTE.purpleBorder}" stroke-width="1.2"/>`,
		`<text x="926" y="199" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="10.5" font-weight="700">3. PUBLISH QUEUE</text>`,
		`<text x="926" y="216" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="11.5" font-weight="600">16 events / 16 KiB</text>`,
		`<rect x="926" y="226" width="120" height="16" rx="3" fill="${PALETTE.purpleFill}" stroke="${PALETTE.purpleBorder}" stroke-width="1"/>`,
		`<text x="986" y="238" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="9.5" font-weight="600" text-anchor="middle">5 s class cooldown</text>`,
		`<path d="M986 252 L986 272" fill="none" stroke="${PALETTE.purple}" stroke-width="1.5" stroke-dasharray="3 2" marker-end="url(#arrow-purple)"/>`,
		`<text x="986" y="290" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="10" text-anchor="middle">Duplicates suppressed</text>`,

		`<text x="803" y="308" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="11.5" text-anchor="middle">BoundedLatestQueue.put_latest evicts the oldest queued work before adding a new item.</text>`
	].join('\n');
}

function buildBackpressureRightChartAndSummary(): string {
	return [
		`<rect x="536" y="330" width="534" height="126" rx="10" fill="${PALETTE.cardSubtle}" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="550" y="350" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600">LATENCY &amp; RAM OVER TIME</text>`,
		`<path d="M560 432 L560 423 L640 422 L720 424 L800 422 L880 423 L960 422 L1044 423 L1044 432 Z" fill="${PALETTE.green}" opacity="0.14"/>`,
		`<line x1="560" y1="432" x2="1050" y2="432" stroke="${PALETTE.borderStrong}" stroke-width="1"/>`,
		`<line x1="560" y1="364" x2="560" y2="432" stroke="${PALETTE.borderStrong}" stroke-width="1"/>`,
		`<line x1="560" y1="374" x2="1050" y2="374" stroke="${PALETTE.blueBorder}" stroke-width="1" stroke-dasharray="4 4"/>`,
		`<text x="1046" y="368" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="10" text-anchor="end">Hard memory ceiling (capped queues)</text>`,
		`<path d="M560 400 L640 399 L720 401 L800 399 L880 400 L960 399 L1044 400" fill="none" stroke="${PALETTE.blue}" stroke-width="2" stroke-dasharray="5 4"/>`,
		`<path d="M560 423 L640 422 L720 424 L800 422 L880 423 L960 422 L1044 423" fill="none" stroke="${PALETTE.green}" stroke-width="2.8"/>`,
		`<circle cx="1044" cy="423" r="4" fill="${PALETTE.green}"/>`,
		`<text x="572" y="391" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="10.5">Bounded RAM (flat ceiling)</text>`,
		`<text x="572" y="416" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="11" font-weight="700">Flat alert latency (~0.6–1.2 s)</text>`,
		`<text x="1050" y="447" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10" text-anchor="end">Time →</text>`,

		`<rect x="536" y="468" width="534" height="98" rx="10" fill="${PALETTE.greenFill}" stroke="${PALETTE.greenBorder}" stroke-width="1"/>`,
		checkIcon(557, 488, PALETTE.greenText),
		`<text x="572" y="492" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="12.5">Inference always runs on the newest keyframe — latency stays flat.</text>`,
		checkIcon(557, 514, PALETTE.greenText),
		`<text x="572" y="518" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="12.5">Strict item and byte caps prevent memory leaks under slow inference.</text>`,
		checkIcon(557, 540, PALETTE.greenText),
		`<text x="572" y="544" fill="${PALETTE.textPrimary}" font-family="${SANS_FONT}" font-size="12.5">Session loss flushes all 3 queues; KeepPeek recording sees zero impact.</text>`
	].join('\n');
}

function buildBackpressureConstantsStrip(): string {
	return [
		`<rect x="32" y="598" width="1056" height="98" rx="12" fill="${PALETTE.card}" stroke="${PALETTE.borderStrong}" stroke-width="1.2"/>`,
		`<text x="50" y="619" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10.5" font-weight="600">VERIFIED BOUNDS IN examples/object_detection_service/detection_pipeline.py &amp; object_detection_service.py</text>`,
		`<line x1="50" y1="628" x2="1070" y2="628" stroke="${PALETTE.border}" stroke-width="1"/>`,

		`<text x="50" y="649" fill="${PALETTE.blueText}" font-family="${MONO_FONT}" font-size="11" font-weight="700">ENCODED QUEUE</text>`,
		`<text x="50" y="669" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="13" font-weight="600">4 frames / 8 MiB</text>`,
		`<text x="50" y="685" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10">≤ 256 fragments per frame</text>`,

		`<line x1="294" y1="635" x2="294" y2="686" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="314" y="649" fill="${PALETTE.amberText}" font-family="${MONO_FONT}" font-size="11" font-weight="700">DECODED / INFERENCE</text>`,
		`<text x="314" y="669" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="13" font-weight="600">1 frame / 24 MiB</text>`,
		`<text x="314" y="685" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10">drop-oldest eviction policy</text>`,

		`<line x1="564" y1="635" x2="564" y2="686" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="584" y="649" fill="${PALETTE.purpleText}" font-family="${MONO_FONT}" font-size="11" font-weight="700">PUBLICATION QUEUE</text>`,
		`<text x="584" y="669" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="13" font-weight="600">16 events / 16 KiB</text>`,
		`<text x="584" y="685" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10">highest confidence per class</text>`,

		`<line x1="836" y1="635" x2="836" y2="686" stroke="${PALETTE.border}" stroke-width="1"/>`,
		`<text x="856" y="649" fill="${PALETTE.greenText}" font-family="${MONO_FONT}" font-size="11" font-weight="700">RATE &amp; COOLDOWN</text>`,
		`<text x="856" y="669" fill="${PALETTE.textPrimary}" font-family="${MONO_FONT}" font-size="13" font-weight="600">1 FPS · 5 s / class</text>`,
		`<text x="856" y="685" fill="${PALETTE.textMuted}" font-family="${MONO_FONT}" font-size="10">0 ms KeepPeek recording impact</text>`
	].join('\n');
}

function buildDiagramThree(): DiagramSpec {
	const legend = [
		`<circle cx="774" cy="33" r="4.5" fill="${PALETTE.red}"/>`,
		`<text x="785" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Unbounded backlog</text>`,
		`<circle cx="928" cy="33" r="4.5" fill="${PALETTE.green}"/>`,
		`<text x="939" y="37" fill="${PALETTE.textBody}" font-family="${SANS_FONT}" font-size="12">Bounded drop-oldest</text>`
	].join('\n');

	const body = [
		diagramHeader({
			eyebrow: 'BACKPRESSURE & MEMORY SAFETY',
			eyebrowWidth: 224,
			eyebrowFill: PALETTE.blueFill,
			eyebrowStroke: PALETTE.blueBorder,
			eyebrowText: PALETTE.blueText,
			title: 'Why Latency Never Snowballs: Bounded Queues & Stale-Frame Shedding',
			subtitle:
				'When inference falls behind, KeepPeek drops the oldest queued frame so alerts stay fresh and RAM stays capped.',
			legend
		}),
		buildBackpressureLeftPanel(),
		buildBackpressureRightPipeline(),
		buildBackpressureRightChartAndSummary(),
		buildBackpressureConstantsStrip()
	].join('\n');

	return {
		slug: '03-bounded-queue-backpressure',
		heightPx: 716,
		title: 'Why Latency Never Snowballs: Bounded Queues & Stale-Frame Shedding',
		description:
			'Side-by-side comparison of an unbounded FIFO backlog versus KeepPeek bounded drop-oldest queues with verified frame, byte, and cooldown limits.',
		body
	};
}

async function buildFontFaceCss(): Promise<string> {
	const rules = await Promise.all(
		FONT_ENTRIES.map(async (entry) => {
			const filePath = resolve(UI_ROOT, entry.relativePath);
			const bytes = await readFile(filePath);
			const base64 = bytes.toString('base64');
			return `@font-face { font-family: '${entry.family}'; font-style: normal; font-weight: ${entry.weight}; src: url('data:font/woff2;base64,${base64}') format('woff2'); }`;
		})
	);
	return rules.join('\n');
}

async function auditSvgLayout(
	page: Page,
	expectedWidthPx: number,
	expectedHeightPx: number
): Promise<{ collisions: TextCollision[]; clipped: string[] }> {
	return page.evaluate(
		({ maxWidth, maxHeight, tolerance }) => {
			const nodes = Array.from(document.querySelectorAll('svg text'));
			const boxes = nodes.map((node) => {
				const rect = node.getBoundingClientRect();
				return {
					label: (node.textContent ?? '').trim().slice(0, 48),
					left: rect.left,
					right: rect.right,
					top: rect.top,
					bottom: rect.bottom
				};
			});

			const clipped: string[] = [];
			for (const box of boxes) {
				if (box.left < 4 || box.top < 4 || box.right > maxWidth - 4 || box.bottom > maxHeight - 4) {
					clipped.push(
						`${box.label} (${Math.round(box.left)},${Math.round(box.top)}-${Math.round(box.right)},${Math.round(box.bottom)})`
					);
				}
			}

			const collisions: TextCollision[] = [];
			for (let firstIndex = 0; firstIndex < boxes.length; firstIndex += 1) {
				const first = boxes[firstIndex];
				for (let secondIndex = firstIndex + 1; secondIndex < boxes.length; secondIndex += 1) {
					const second = boxes[secondIndex];
					const overlapX = Math.min(first.right, second.right) - Math.max(first.left, second.left);
					const overlapY = Math.min(first.bottom, second.bottom) - Math.max(first.top, second.top);
					if (overlapX > tolerance && overlapY > tolerance) {
						collisions.push({
							first: first.label,
							second: second.label,
							overlapPx: Math.round(Math.min(overlapX, overlapY) * 10) / 10
						});
					}
				}
			}

			return { collisions, clipped };
		},
		{ maxWidth: expectedWidthPx, maxHeight: expectedHeightPx, tolerance: OVERLAP_TOLERANCE_PX }
	);
}

async function optimizePngWithPalette(rawPngPath: string, outputPngPath: string): Promise<void> {
	// Quantize flat vector graphics to an undithered 256-color palette so 1600px PNGs stay under 250 KB.
	await execFileAsync(
		'ffmpeg',
		[
			'-hide_banner',
			'-loglevel',
			'error',
			'-y',
			'-i',
			rawPngPath,
			'-vf',
			'split[s0][s1];[s0]palettegen=max_colors=256:stats_mode=single[p];[s1][p]paletteuse=dither=none',
			outputPngPath
		],
		{ timeout: FFMPEG_TIMEOUT_MS }
	);
}

async function renderDiagram(
	browser: Browser,
	fontCss: string,
	spec: DiagramSpec
): Promise<{ slug: string; svgBytes: number; pngBytes: number; pngHeightPx: number }> {
	const svgContent = wrapSvgDocument(spec);
	const svgBytes = Buffer.byteLength(svgContent, 'utf8');
	if (svgBytes > SVG_SIZE_BYTES_MAX) {
		throw new Error(`${spec.slug}.svg exceeds ${SVG_SIZE_BYTES_MAX} bytes (${svgBytes} bytes)`);
	}

	const svgPath = resolve(OUTPUT_DIR, `${spec.slug}.svg`);
	const pngPath = resolve(OUTPUT_DIR, `${spec.slug}.png`);
	const rawPngPath = resolve(OUTPUT_DIR, `.${spec.slug}.raw.png`);
	await writeFile(svgPath, svgContent, 'utf8');

	const pngHeightPx = Math.round((PNG_TARGET_WIDTH_PX * spec.heightPx) / CANVAS_WIDTH_PX);
	const page = await browser.newPage({
		viewport: { width: PNG_TARGET_WIDTH_PX, height: pngHeightPx },
		deviceScaleFactor: 1
	});

	try {
		const html = [
			'<!doctype html>',
			'<html><head><meta charset="utf-8"><style>',
			fontCss,
			'html, body { margin: 0; padding: 0; background: #0b0f17; overflow: hidden; }',
			`svg { display: block; width: ${PNG_TARGET_WIDTH_PX}px; height: ${pngHeightPx}px; }`,
			'</style></head><body>',
			svgContent,
			'</body></html>'
		].join('\n');

		await page.setContent(html, { waitUntil: 'load' });
		await page.evaluate(async () => {
			await document.fonts.ready;
		});

		const audit = await auditSvgLayout(page, PNG_TARGET_WIDTH_PX, pngHeightPx);
		if (audit.clipped.length > 0 || audit.collisions.length > 0) {
			throw new Error(
				`${spec.slug} failed layout audit: clipped=${JSON.stringify(audit.clipped)} collisions=${JSON.stringify(audit.collisions)}`
			);
		}

		await page.screenshot({ path: rawPngPath, type: 'png' });
		await optimizePngWithPalette(rawPngPath, pngPath);
		const pngInfo = await stat(pngPath);
		if (pngInfo.size > PNG_SIZE_BYTES_MAX) {
			throw new Error(
				`${spec.slug}.png exceeds ${PNG_SIZE_BYTES_MAX} bytes (${pngInfo.size} bytes)`
			);
		}

		return { slug: spec.slug, svgBytes, pngBytes: pngInfo.size, pngHeightPx };
	} finally {
		await rm(rawPngPath, { force: true });
		await page.close();
	}
}

async function main(): Promise<void> {
	await mkdir(OUTPUT_DIR, { recursive: true });
	const fontCss = await buildFontFaceCss();
	const diagrams: readonly DiagramSpec[] = [
		buildDiagramOne(),
		buildDiagramTwo(),
		buildDiagramThree()
	];

	const browser = await chromium.launch({ headless: true });
	try {
		for (const spec of diagrams) {
			const result = await renderDiagram(browser, fontCss, spec);
			console.log(
				`Generated ${result.slug}: SVG ${(result.svgBytes / 1024).toFixed(1)} KiB, PNG ${(result.pngBytes / 1024).toFixed(1)} KiB (${PNG_TARGET_WIDTH_PX}x${result.pngHeightPx})`
			);
		}
	} finally {
		await browser.close();
	}
}

await main();
