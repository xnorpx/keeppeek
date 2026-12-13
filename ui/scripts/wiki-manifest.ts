import { posix } from 'node:path';
import { fromMarkdown } from 'mdast-util-from-markdown';

export const selectedDocs = [
	'access-control',
	'activity-analytics',
	'advanced-event-search',
	'backup-and-restore',
	'camera-controls',
	'cloud-notifications',
	'computer-vision',
	'configuration-management',
	'dahua-cgi',
	'demo-video-publishing',
	'desktop-app',
	'event-forwarder',
	'event-loop-runtime',
	'event-presentation',
	'event-search',
	'event-workflow',
	'evidence-exports',
	'exact-frame-step',
	'external-authentication',
	'external-authentication-operations',
	'external-authentication-performance',
	'external-authentication-verification',
	'groups',
	'hikvision-isapi',
	'home-assistant',
	'homekit-implementation',
	'macos-installation',
	'mcp-debugging',
	'native-event-performance',
	'notifications',
	'onvif-event-verification',
	'onvif-events',
	'performance',
	'pre-recording-contract-proposal',
	'pre-recording-performance',
	'pre-recording-verification',
	'pushover',
	'recording-integrity',
	'recording-policy-audit',
	'reolink-doorbells',
	'reporting-service',
	'runtime-profiles',
	'secrets',
	'state-store',
	'tapo',
	'timelapse',
	'transcoding',
	'usage-reporting',
	'viewer',
	'wiki-publishing',
	'windows-service'
].map((name) => `docs/${name}.md`);

export const limits = {
	pages: 256,
	nodes: 100_000,
	depth: 128,
	sourceBytes: 2 * 1024 * 1024,
	assetBytes: 16 * 1024 * 1024,
	totalBytes: 64 * 1024 * 1024,
	assets: 1024,
	files: 1024,
	manifestBytes: 1024 * 1024,
	pathBytes: 4096
} as const;

export function sourcePath(path: string): string {
	if (
		!path ||
		Buffer.byteLength(path) > limits.pathBytes ||
		[...path].some(
			(character) => character.charCodeAt(0) < 32 || character.charCodeAt(0) === 127
		) ||
		/[\\:?#]/.test(path) ||
		posix.isAbsolute(path)
	) {
		throw new Error(`Unsafe source path: ${path}`);
	}
	const normalized = posix.normalize(path);
	if (
		normalized === '..' ||
		normalized.startsWith('../') ||
		normalized.toLowerCase().split('/').includes('.git')
	) {
		throw new Error(`Source path escapes repository: ${path}`);
	}
	return normalized;
}

export function wikiName(path: string): string {
	const name = `${path.startsWith('docs/') ? 'Engineering-' : ''}${posix.basename(path, '.md').replace(/ /g, '-')}`;
	if (!/^[\p{L}\p{N}][\p{L}\p{N}_-]*$/u.test(name) || /^(home|_sidebar|_footer)$/i.test(name)) {
		throw new Error(`Invalid or reserved Wiki name: ${path}`);
	}
	return name;
}

export function pageNames(paths: readonly string[]): Record<string, string> {
	if (paths.length === 0 || paths.length > limits.pages) {
		throw new Error(`Wiki page count must be between 1 and ${limits.pages}`);
	}
	const names = new Set<string>(['home', '_sidebar', '_footer']);
	const pages: Record<string, string> = {};
	for (const path of paths) {
		const normalized = sourcePath(path);
		const name = wikiName(normalized);
		if (names.has(name.toLowerCase())) throw new Error(`Duplicate Wiki name: ${name}`);
		names.add(name.toLowerCase());
		pages[normalized] = name;
	}
	return pages;
}

export type BookSection = {
	title?: string;
	pages: string[];
};

type SummaryNode = {
	type: string;
	value?: string;
	url?: string;
	identifier?: string;
	children?: SummaryNode[];
};

function headingText(heading: SummaryNode): string {
	const parts: string[] = [];
	const stack = [{ node: heading, depth: 0 }];
	let count = 0;
	while (stack.length) {
		const { node, depth } = stack.pop()!;
		if (++count > limits.nodes || depth > limits.depth) {
			throw new Error('SUMMARY heading exceeds parse bounds');
		}
		if (node.type === 'text' && /\{\{#/.test(node.value ?? '')) {
			throw new Error('Unsupported SUMMARY directive');
		}
		if (!node.children && node.type !== 'html') parts.push(node.value ?? '');
		if (node.children) {
			for (const child of node.children.toReversed()) stack.push({ node: child, depth: depth + 1 });
		}
	}
	return parts.join('').replace(/\s+/g, ' ').trim();
}

export function bookSections(summary: string): BookSection[] {
	if (Buffer.byteLength(summary) > limits.sourceBytes)
		throw new Error('SUMMARY source size exceeds limit');
	const tree = fromMarkdown(summary) as SummaryNode;
	const children = tree.children ?? [];
	const definitions = new Map(
		children
			.filter((node) => node.type === 'definition' && node.identifier && node.url)
			.map((node) => [node.identifier!, node.url!])
	);
	const stack = children.toReversed().map((node) => ({ node, depth: 0 }));
	const sections: BookSection[] = [];
	let current: BookSection = { pages: [] };
	const paths: string[] = [];
	let count = 0;
	while (stack.length) {
		const { node, depth } = stack.pop()!;
		if (++count > limits.nodes || depth > limits.depth)
			throw new Error('SUMMARY exceeds parse bounds');
		if (node.type === 'text' && /\{\{#/.test(node.value ?? ''))
			throw new Error('Unsupported SUMMARY directive');
		if (depth === 0 && node.type === 'heading') {
			const title = headingText(node);
			const isSummaryTitle =
				sections.length === 0 &&
				current.pages.length === 0 &&
				current.title === undefined &&
				title.toLowerCase() === 'summary';
			if (title && !isSummaryTitle) {
				if (current.pages.length > 0) sections.push(current);
				current = { title, pages: [] };
			}
		}
		if (node.type === 'link' || node.type === 'linkReference') {
			const url =
				node.type === 'link'
					? node.url
					: node.identifier
						? definitions.get(node.identifier)
						: undefined;
			if (!url?.endsWith('.md') || url.startsWith('/')) {
				throw new Error(`Unsupported SUMMARY target: ${url}`);
			}
			const relative = sourcePath(decodeURIComponent(url));
			const pagePath = sourcePath(posix.join('book/src', relative));
			current.pages.push(pagePath);
			paths.push(pagePath);
		}
		if (node.children) {
			for (const child of node.children.toReversed()) stack.push({ node: child, depth: depth + 1 });
		}
	}
	if (current.pages.length > 0) sections.push(current);
	pageNames(paths);
	return sections;
}

export function bookPages(summary: string): string[] {
	return bookSections(summary).flatMap((section) => section.pages);
}
