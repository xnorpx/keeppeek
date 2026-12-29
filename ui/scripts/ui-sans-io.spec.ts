import { readdirSync, readFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'bun:test';

const uiRoot = resolve(fileURLToPath(new URL('..', import.meta.url)));
const srcRoot = resolve(uiRoot, 'src');

// Pre-existing integration/CLI specs under ui/src that spawn external tools. Do not add new entries.
const legacyChildProcessSpecs = [
	'src/lib/performance-runner.spec.ts',
	'src/lib/server/storybook/demo-video.spec.ts'
].sort();

function collectSpecFiles(dir: string, out: string[] = []): string[] {
	for (const entry of readdirSync(dir, { withFileTypes: true })) {
		const fullPath = resolve(dir, entry.name);
		if (entry.isDirectory()) {
			collectSpecFiles(fullPath, out);
		} else if (entry.isFile() && /\.(?:spec|test)\.[jt]s$/.test(entry.name)) {
			out.push(fullPath);
		}
	}
	return out;
}

function toRelPath(absPath: string): string {
	return relative(uiRoot, absPath).replaceAll('\\', '/');
}

const specFiles = collectSpecFiles(srcRoot).sort();

describe('UI PR-gate Sans-IO spec boundaries', () => {
	it('never imports @playwright/test in ui/src unit specs', () => {
		expect(specFiles.length).toBeGreaterThan(100);
		const offenders: string[] = [];
		const playwrightImport = /(?:from|import\s*\(|require\s*\()\s*['"]@playwright\/test['"]/;
		for (const file of specFiles) {
			const source = readFileSync(file, 'utf8');
			if (playwrightImport.test(source)) {
				offenders.push(toRelPath(file));
			}
		}
		expect(offenders).toEqual([]);
	});

	it('forbids new child-process spawning in ui/src unit specs', () => {
		const spawningFiles: string[] = [];
		const childProcessPattern =
			/(?:from|import\s*\(|require\s*\()\s*['"](?:node:)?child_process['"]|\bBun\.spawn(?:Sync)?\b/;
		for (const file of specFiles) {
			const source = readFileSync(file, 'utf8');
			if (childProcessPattern.test(source)) {
				spawningFiles.push(toRelPath(file));
			}
		}
		expect(spawningFiles.sort()).toEqual(legacyChildProcessSpecs);
	});

	it('forbids real setTimeout or Bun.sleep waits of 50ms or more without fake timers', () => {
		const offenders: string[] = [];
		const setTimeoutDelayPattern = /\bsetTimeout\s*\([\s\S]{0,200}?,\s*([\d_]+)\s*\)/g;
		const bunSleepPattern = /\bBun\.sleep\s*\(\s*([\d_]+)\s*\)/g;
		for (const file of specFiles) {
			const source = readFileSync(file, 'utf8');
			if (source.includes('useFakeTimers')) continue;
			for (const match of source.matchAll(setTimeoutDelayPattern)) {
				const delayMs = Number(match[1]!.replaceAll('_', ''));
				if (Number.isFinite(delayMs) && delayMs >= 50) {
					offenders.push(`${toRelPath(file)} (${delayMs}ms)`);
				}
			}
			for (const match of source.matchAll(bunSleepPattern)) {
				const delayMs = Number(match[1]!.replaceAll('_', ''));
				if (Number.isFinite(delayMs) && delayMs >= 50) {
					offenders.push(`${toRelPath(file)} (Bun.sleep ${delayMs}ms)`);
				}
			}
		}
		expect(offenders).toEqual([]);
	});
});
