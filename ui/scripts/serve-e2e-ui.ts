import { existsSync, readdirSync, statSync } from 'node:fs';
import { request as httpRequest } from 'node:http';
import path from 'node:path';
import { compileModule } from 'svelte/compiler';

const uiRoot = path.resolve(import.meta.dir, '..');
const repositoryRoot = path.resolve(uiRoot, '..');
const port = Number(process.env.KEEPPEEK_E2E_FRONTEND_PORT ?? '4174');
if (!Number.isInteger(port) || port < 1 || port > 65_535) {
	throw new Error('KEEPPEEK_E2E_FRONTEND_PORT must be an integer from 1 through 65535');
}
const apiTarget = (process.env.KEEPPEEK_API_TARGET ?? 'http://127.0.0.1:4317').replace(/\/+$/, '');
const proxyPrefixes = [
	'/auth/',
	'/guest/',
	'/create',
	'/config/',
	'/delete',
	'/metrics',
	'/mcp',
	'/api'
];

const browserFixtureModules: ReadonlyArray<{ urlPath: string; filePath: string }> = [
	{
		urlPath: '/src/lib/control-client.ts',
		filePath: path.join(uiRoot, 'src/lib/control-client.ts')
	},
	{
		urlPath: '/e2e/fixtures/event-workflow-browser.ts',
		filePath: path.join(uiRoot, 'e2e/fixtures/event-workflow-browser.ts')
	},
	{
		urlPath: '/e2e/fixtures/runtime-profiles-browser.ts',
		filePath: path.join(uiRoot, 'e2e/fixtures/runtime-profiles-browser.ts')
	},
	{
		urlPath: '/e2e/fixtures/state-store-browser.ts',
		filePath: path.join(uiRoot, 'e2e/fixtures/state-store-browser.ts')
	}
];

function newestMtimeMs(targetPath: string): number {
	if (!existsSync(targetPath)) return 0;
	const info = statSync(targetPath);
	if (!info.isDirectory()) return info.mtimeMs;
	let newest = info.mtimeMs;
	for (const entry of readdirSync(targetPath, { withFileTypes: true })) {
		const child = path.join(targetPath, entry.name);
		newest = Math.max(newest, newestMtimeMs(child));
	}
	return newest;
}

async function resolveBuildDirectory(): Promise<string> {
	const configured = process.env.KEEPPEEK_PREBUILT_UI_DIR?.trim();
	if (configured) {
		const resolved = path.resolve(repositoryRoot, configured);
		if (!existsSync(path.join(resolved, 'index.html'))) {
			throw new Error(`KEEPPEEK_PREBUILT_UI_DIR is missing index.html: ${resolved}`);
		}
		return resolved;
	}
	const buildDir = path.join(uiRoot, 'build');
	const indexPath = path.join(buildDir, 'index.html');
	const buildMtime = existsSync(indexPath) ? statSync(indexPath).mtimeMs : 0;
	const sourceMtime = Math.max(
		newestMtimeMs(path.join(uiRoot, 'src')),
		newestMtimeMs(path.join(uiRoot, 'vite.config.ts'))
	);
	if (buildMtime === 0 || sourceMtime > buildMtime) {
		const build = Bun.spawn(['bun', 'run', 'build'], {
			cwd: uiRoot,
			stdin: 'ignore',
			stdout: 'inherit',
			stderr: 'inherit'
		});
		const exitCode = await build.exited;
		if (exitCode !== 0) throw new Error(`bun run build exited with ${exitCode}`);
	}
	return buildDir;
}

async function bundleFixtureModules(): Promise<Map<string, string>> {
	const transpiler = new Bun.Transpiler({ loader: 'ts' });
	const svelteModulePlugin: Bun.BunPlugin = {
		name: 'keeppeek-svelte-module',
		setup(build) {
			build.onLoad({ filter: /\.svelte\.ts$/ }, async ({ path: modulePath }) => {
				const source = await Bun.file(modulePath).text();
				const stripped = transpiler.transformSync(source);
				const compiled = compileModule(stripped, {
					filename: modulePath,
					generate: 'client'
				});
				return { contents: compiled.js.code, loader: 'js' };
			});
		}
	};

	const bundles = new Map<string, string>();
	await Promise.all(
		browserFixtureModules.map(async ({ urlPath, filePath }) => {
			const result = await Bun.build({
				entrypoints: [filePath],
				target: 'browser',
				format: 'esm',
				plugins: [svelteModulePlugin]
			});
			if (!result.success) {
				const details = result.logs.map((entry) => entry.message).join('\n');
				throw new Error(`Failed to bundle ${urlPath}: ${details}`);
			}
			const output = result.outputs[0];
			if (!output) throw new Error(`No bundle output produced for ${urlPath}`);
			bundles.set(urlPath, await output.text());
		})
	);
	return bundles;
}

function isProxyPath(pathname: string): boolean {
	return proxyPrefixes.some((prefix) => pathname.startsWith(prefix));
}

async function proxyRequest(request: Request, url: URL): Promise<Response> {
	const target = new URL(apiTarget);
	const headers: Record<string, string> = {};
	request.headers.forEach((value, key) => {
		if (key.toLowerCase() !== 'connection') headers[key] = value;
	});
	const hasBody = request.method !== 'GET' && request.method !== 'HEAD';
	const body = hasBody ? Buffer.from(await request.arrayBuffer()) : undefined;
	if (body) headers['content-length'] = String(body.byteLength);

	return new Promise<Response>((resolveResponse) => {
		const upstream = httpRequest(
			{
				hostname: target.hostname,
				port: target.port || (target.protocol === 'https:' ? 443 : 80),
				method: request.method,
				path: `${url.pathname}${url.search}`,
				headers
			},
			(response) => {
				const chunks: Buffer[] = [];
				response.on('data', (chunk: Buffer) => chunks.push(chunk));
				response.on('end', () => {
					const responseHeaders = new Headers();
					for (const [key, value] of Object.entries(response.headers)) {
						if (value === undefined || key.toLowerCase() === 'transfer-encoding') continue;
						if (Array.isArray(value)) {
							for (const item of value) responseHeaders.append(key, item);
						} else {
							responseHeaders.set(key, value);
						}
					}
					resolveResponse(
						new Response(Buffer.concat(chunks), {
							status: response.statusCode ?? 502,
							statusText: response.statusMessage ?? '',
							headers: responseHeaders
						})
					);
				});
			}
		);
		upstream.on('error', () => {
			resolveResponse(new Response('Bad Gateway', { status: 502 }));
		});
		if (body) upstream.write(body);
		upstream.end();
	});
}

function resolveStaticAsset(buildDir: string, pathname: string): string | null {
	let decoded: string;
	try {
		decoded = decodeURIComponent(pathname);
	} catch {
		return null;
	}
	const relative = decoded.replace(/^\/+/, '');
	const candidate = path.resolve(buildDir, relative || 'index.html');
	const normalizedRoot = buildDir.endsWith(path.sep) ? buildDir : `${buildDir}${path.sep}`;
	if (candidate !== buildDir && !candidate.startsWith(normalizedRoot)) return null;
	if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
	return null;
}

const [buildDir, fixtureBundles] = await Promise.all([
	resolveBuildDirectory(),
	bundleFixtureModules()
]);
const indexHtmlPath = path.join(buildDir, 'index.html');

const server = Bun.serve({
	hostname: '127.0.0.1',
	port,
	async fetch(request) {
		const url = new URL(request.url);
		const bundled = fixtureBundles.get(url.pathname);
		if (bundled !== undefined) {
			return new Response(bundled, {
				headers: { 'content-type': 'text/javascript; charset=utf-8' }
			});
		}
		if (isProxyPath(url.pathname)) {
			return proxyRequest(request, url);
		}
		const asset = resolveStaticAsset(buildDir, url.pathname);
		if (asset) return new Response(Bun.file(asset));
		if (url.pathname.startsWith('/_app/')) return new Response('Not Found', { status: 404 });
		return new Response(Bun.file(indexHtmlPath), {
			headers: { 'content-type': 'text/html; charset=utf-8' }
		});
	}
});

console.log(`Prebuilt E2E UI server listening on ${server.url.origin} (API -> ${apiTarget})`);

const stop = (): void => {
	void server.stop(true);
	process.exit(0);
};
process.once('SIGINT', stop);
process.once('SIGTERM', stop);
