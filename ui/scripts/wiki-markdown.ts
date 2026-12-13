import { posix } from 'node:path';
import { fromMarkdown } from 'mdast-util-from-markdown';
import { limits, sourcePath } from './wiki-manifest';

export const wikiUrl = 'https://github.com/xnorpx/keeppeek/wiki';
export const wikiRawUrl = 'https://raw.githubusercontent.com/wiki/xnorpx/keeppeek';
export const repositoryUrl = 'https://github.com/xnorpx/keeppeek';

type Node = {
	type: string;
	value?: string;
	alt?: string | null;
	url?: string;
	identifier?: string;
	children?: Node[];
	position?: { start: { offset?: number }; end: { offset?: number } };
};

export type Destination = { start: number; end: number; url: string; asset: boolean };
export type VideoBlock = { start: number; end: number };
export type Markdown = {
	source: string;
	destinations: Destination[];
	videos: VideoBlock[];
	anchors: Set<string>;
	title: string;
};

const htmlTagPattern = /<!--[\s\S]*?-->|<\/?[a-z][a-z0-9:-]*(?:[^"'<>]|"[^"]*"|'[^']*')*>/gi;
const htmlAttributePattern = /([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g;

export function encodePath(path: string): string {
	return path
		.split('/')
		.map((part) =>
			encodeURIComponent(part).replace(
				/[!'()*]/g,
				(character) => `%${character.charCodeAt(0).toString(16).toUpperCase()}`
			)
		)
		.join('/');
}

function descendants(root: Node): Node[] {
	const result: Node[] = [];
	const stack = [{ node: root, depth: 0 }];
	while (stack.length) {
		const { node, depth } = stack.pop()!;
		if (result.length >= limits.nodes || depth > limits.depth)
			throw new Error('Markdown exceeds parse bounds');
		result.push(node);
		for (const child of (node.children ?? []).toReversed())
			stack.push({ node: child, depth: depth + 1 });
	}
	return result;
}

function inlineText(node: Node): string {
	return descendants(node)
		.filter((child) => !child.children && child.type !== 'html')
		.map((child) => child.value ?? child.alt ?? '')
		.join('');
}

function destinationRange(raw: string, node: Node): [number, number] {
	if (node.type === 'link' && raw.startsWith('<')) return [1, raw.length - 1];
	let start: number;
	if (node.type === 'definition') {
		const prefix = /^\s{0,3}\[(?:\\.|[^\]\\])+\]:\s*/.exec(raw);
		if (!prefix) throw new Error('Unsupported reference definition');
		start = prefix[0].length;
	} else {
		const last = node.children?.at(-1)?.position?.end.offset;
		const labelEnd =
			last === undefined
				? closingLabel(raw)
				: raw.indexOf(']', last - node.position!.start.offset!);
		const prefix = /^\]\(\s*/.exec(raw.slice(labelEnd));
		if (!prefix) throw new Error('Unsupported inline destination');
		start = labelEnd + prefix[0].length;
	}
	if (raw[start] === '<') return [start + 1, raw.indexOf('>', start + 1)];
	let depth = 0;
	let end = start;
	for (; end < raw.length; end++) {
		if (raw[end] === '\\') end++;
		else if (raw[end] === '(') depth++;
		else if (raw[end] === ')' && depth > 0) depth--;
		else if (raw[end] === ')' || /\s/.test(raw[end])) break;
	}
	return [start, end];
}

function closingLabel(raw: string): number {
	let depth = 0;
	for (let index = raw.indexOf('['); index < raw.length; index++) {
		if (raw[index] === '\\') index++;
		else if (raw[index] === '[') depth++;
		else if (raw[index] === ']' && --depth === 0) return index;
	}
	throw new Error('Unsupported Markdown label');
}

function htmlDestinations(raw: string, offset: number): Destination[] {
	const destinations: Destination[] = [];
	// ponytail: Tokenize attributes only inside parser-identified HTML; reject multi-target assets.
	for (const tag of raw.matchAll(htmlTagPattern)) {
		if (tag[0].startsWith('<!--') || tag[0].startsWith('</')) continue;
		for (const attribute of tag[0].matchAll(htmlAttributePattern)) {
			const name = attribute[1].toLowerCase();
			if (name === 'srcset') throw new Error('Unsupported HTML srcset asset');
			if (!['href', 'src', 'poster'].includes(name)) continue;
			const url = attribute[2] ?? attribute[3] ?? attribute[4];
			if (url === undefined || (name !== 'href' && url.trim() === '')) {
				throw new Error(`Missing HTML ${name} target`);
			}
			const prefix = /^[^=]+=\s*["']?/.exec(attribute[0])!;
			const start = offset + tag.index! + attribute.index! + prefix[0].length;
			destinations.push({
				start,
				end: start + url.length,
				url,
				asset: name !== 'href'
			});
		}
	}
	return destinations;
}

function collectHtmlVideos(
	raw: string,
	offset: number,
	openStart: number | undefined,
	videos: VideoBlock[]
): number | undefined {
	for (const tag of raw.matchAll(htmlTagPattern)) {
		const text = tag[0];
		if (text.startsWith('<!--')) continue;
		if (/^<video(?=[\s/>])/i.test(text)) {
			if (openStart !== undefined) throw new Error('Nested HTML video block is unsupported');
			if (text.endsWith('/>')) {
				videos.push({ start: offset + tag.index!, end: offset + tag.index! + text.length });
			} else {
				openStart = offset + tag.index!;
			}
		} else if (/^<\/video\s*>$/i.test(text)) {
			if (openStart === undefined) throw new Error('Unexpected closing HTML video tag');
			videos.push({ start: openStart, end: offset + tag.index! + text.length });
			openStart = undefined;
		}
	}
	return openStart;
}

function tagAttributes(tag: string): Map<string, string> {
	const attributes = new Map<string, string>();
	const body = tag.replace(/^<[a-z][a-z0-9:-]*/i, '').replace(/\/?\s*>$/, '');
	for (const attribute of body.matchAll(htmlAttributePattern)) {
		const value = attribute[2] ?? attribute[3] ?? attribute[4];
		if (value !== undefined) attributes.set(attribute[1].toLowerCase(), value);
	}
	return attributes;
}

function markdownDestination(url: string): string {
	return /[\s()]/.test(url) ? `<${url}>` : url;
}

function videoLabel(
	html: string,
	openingAttributes: ReadonlyMap<string, string>,
	mp4: string
): string {
	const explicit = (openingAttributes.get('aria-label') ?? openingAttributes.get('title') ?? '')
		.replace(/\s+/g, ' ')
		.trim();
	if (explicit) return explicit;
	const fallback = html
		.replace(/<!--[\s\S]*?-->/g, ' ')
		.replace(/<[^>]+>/g, ' ')
		.replace(/\s+/g, ' ')
		.trim()
		.replace(/^(?:download|watch)(?:\s+the)?\s+/i, '')
		.replace(/\.+$/, '')
		.trim();
	if (fallback) return fallback;
	const path = mp4.split(/[?#]/, 1)[0];
	const stem = posix.basename(path).replace(/\.[^.]+$/, '');
	return stem || 'video walkthrough';
}

function renderVideoMarkdown(html: string): string {
	let openingAttributes = new Map<string, string>();
	let videoSrc = '';
	let firstSource = '';
	let mp4Source = '';
	let vtt = '';
	for (const tag of html.matchAll(htmlTagPattern)) {
		const text = tag[0];
		if (text.startsWith('<!--') || text.startsWith('</')) continue;
		const nameMatch = /^<([a-z][a-z0-9:-]*)/i.exec(text);
		if (!nameMatch) continue;
		const name = nameMatch[1].toLowerCase();
		const attributes = tagAttributes(text);
		if (name === 'video') {
			openingAttributes = attributes;
			videoSrc = attributes.get('src')?.trim() ?? '';
		} else if (name === 'source') {
			const src = attributes.get('src')?.trim() ?? '';
			if (!src) continue;
			firstSource ||= src;
			const type = attributes.get('type')?.toLowerCase() ?? '';
			if (!mp4Source && (type.includes('mp4') || /\.mp4(?:[?#]|$)/i.test(src))) {
				mp4Source = src;
			}
		} else if (name === 'track' && !vtt) {
			vtt = attributes.get('src')?.trim() ?? '';
		}
	}
	const mp4 = mp4Source || firstSource || videoSrc;
	if (!mp4) throw new Error('Missing HTML video source target');
	const mp4Destination = markdownDestination(mp4);
	const links = vtt
		? `[Watch narrated video (MP4)](${mp4Destination}) · [English captions (VTT)](${markdownDestination(vtt)})`
		: `[Watch narrated video (MP4)](${mp4Destination})`;
	const poster = openingAttributes.get('poster')?.trim() ?? '';
	if (poster) {
		const label = videoLabel(html, openingAttributes, mp4).replace(/[[\]\\]/g, '\\$&');
		return `[![Watch: ${label}](${markdownDestination(poster)})](${mp4Destination})\n\n${links}`;
	}
	return `> **Video walkthrough:** ${links}`;
}

export function parseMarkdown(source: string): Markdown {
	if (Buffer.byteLength(source) > limits.sourceBytes)
		throw new Error('Markdown source size exceeds limit');
	const nodes = descendants(fromMarkdown(source));
	const imageReferences = new Set(
		nodes.filter((node) => node.type === 'imageReference').map((node) => node.identifier)
	);
	const destinations: Destination[] = [];
	const videos: VideoBlock[] = [];
	const anchors = new Set<string>();
	const slugs = new Set<string>();
	const slugCounts = new Map<string, number>();
	let openVideoStart: number | undefined;
	let title = '';
	for (const node of nodes) {
		const start = node.position?.start.offset ?? 0;
		const end = node.position?.end.offset ?? 0;
		const raw = source.slice(start, end);
		if (node.type === 'code' || node.type === 'inlineCode') continue;
		if (node.type === 'text' && /\{\{#/.test(node.value ?? ''))
			throw new Error('Unsupported mdBook include/directive');
		if (node.type === 'heading') {
			const text = inlineText(node);
			title ||= text;
			const slug = text
				.toLowerCase()
				.replace(/[^\p{L}\p{N}\p{M}_\-\s]/gu, '')
				.replace(/\s/g, '-');
			let unique = slug;
			let index = slugCounts.get(slug) ?? 0;
			while (slugs.has(unique)) unique = `${slug}-${++index}`;
			slugCounts.set(slug, index);
			slugs.add(unique);
			anchors.add(unique);
		}
		if (node.type === 'html') {
			if (/\{\{#/.test(raw)) throw new Error('Unsupported mdBook directive');
			destinations.push(...htmlDestinations(raw, start));
			openVideoStart = collectHtmlVideos(raw, start, openVideoStart, videos);
			for (const id of raw.matchAll(/\b(?:id|name)=["']([^"']+)["']/g)) anchors.add(id[1]);
		}
		if (node.url !== undefined && ['link', 'image', 'definition'].includes(node.type)) {
			const [localStart, localEnd] = destinationRange(raw, node);
			if (localEnd < localStart) throw new Error('Invalid destination source range');
			destinations.push({
				start: start + localStart,
				end: start + localEnd,
				url: node.url,
				asset:
					node.type === 'image' ||
					(node.type === 'definition' && imageReferences.has(node.identifier))
			});
		}
	}
	if (openVideoStart !== undefined) throw new Error('Unclosed HTML video block');
	return { source, destinations, videos, anchors, title };
}

export function localTarget(
	source: string,
	url: string
): { path: string; suffix: string; fragment: string } | undefined {
	const repositoryTarget =
		/^https:\/\/github\.com\/xnorpx\/keeppeek\/(?:blob|tree)\/main\/(.*)$/.exec(url);
	if (repositoryTarget) {
		source = 'README.md';
		url = repositoryTarget[1];
	}
	if (/^(https?:|mailto:|tel:|ftp:)/i.test(url) || url.startsWith('//')) return;
	if (/^[a-z][a-z0-9+.-]*:/i.test(url)) throw new Error(`Unsupported URL scheme: ${url}`);
	const separator = url.search(/[?#]/);
	const path = separator < 0 ? url : url.slice(0, separator);
	const suffix = separator < 0 ? '' : url.slice(separator);
	const decoded = decodeURIComponent(path);
	if (decoded.startsWith('/') || decoded.includes('\\'))
		throw new Error(`Unsafe local URL: ${url}`);
	return {
		path: path ? sourcePath(posix.join(posix.dirname(source), decoded)) : source,
		suffix,
		fragment: decodeURIComponent(url.includes('#') ? url.slice(url.indexOf('#') + 1) : '')
	};
}

type Edit = { start: number; end: number; text: string };

function applyEdits(source: string, rangeStart: number, rangeEnd: number, edits: Edit[]): string {
	const slices: string[] = [];
	let previous = rangeEnd;
	for (const edit of edits.toSorted((a, b) => b.start - a.start || b.end - a.end)) {
		if (edit.start < rangeStart || edit.end > previous) {
			throw new Error('Overlapping Markdown destinations');
		}
		slices.push(source.slice(edit.end, previous));
		slices.push(edit.text);
		previous = edit.start;
	}
	slices.push(source.slice(rangeStart, previous));
	return slices.reverse().join('');
}

export function rewriteMarkdown(
	markdown: Markdown,
	replacements: ReadonlyMap<Destination, string>
): string {
	const videos = markdown.videos.toSorted((a, b) => a.start - b.start);
	const destinations = markdown.destinations.toSorted((a, b) => a.start - b.start);
	const innerEdits = videos.map((): Edit[] => []);
	const outerEdits: Edit[] = [];
	let videoIndex = 0;
	for (const destination of destinations) {
		while (videoIndex < videos.length && videos[videoIndex].end <= destination.start) {
			videoIndex++;
		}
		const text =
			replacements.get(destination) ?? markdown.source.slice(destination.start, destination.end);
		const video = videos[videoIndex];
		if (video && destination.end > video.start) {
			if (destination.start < video.start || destination.end > video.end) {
				throw new Error('Overlapping Markdown video and destination');
			}
			innerEdits[videoIndex].push({ start: destination.start, end: destination.end, text });
		} else {
			outerEdits.push({ start: destination.start, end: destination.end, text });
		}
	}
	for (let index = 0; index < videos.length; index++) {
		const video = videos[index];
		const resolvedHtml = applyEdits(markdown.source, video.start, video.end, innerEdits[index]);
		outerEdits.push({
			start: video.start,
			end: video.end,
			text: renderVideoMarkdown(resolvedHtml)
		});
	}
	return applyEdits(markdown.source, 0, markdown.source.length, outerEdits);
}
