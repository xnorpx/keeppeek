import { afterEach, describe, expect, it } from 'bun:test';
import path from 'node:path';
import { resolveCargoTargetRoot, resolveReleaseRoot } from './release-target';

describe('release-target', () => {
	const originalTargetDir = process.env.CARGO_TARGET_DIR;

	afterEach(() => {
		if (originalTargetDir === undefined) {
			delete process.env.CARGO_TARGET_DIR;
		} else {
			process.env.CARGO_TARGET_DIR = originalTargetDir;
		}
	});

	it('falls back to repository target/release when CARGO_TARGET_DIR is unset or blank', () => {
		const repoRoot = path.resolve('/repo/keeppeek');
		delete process.env.CARGO_TARGET_DIR;
		expect(resolveCargoTargetRoot(repoRoot)).toBe(path.join(repoRoot, 'target'));
		expect(resolveReleaseRoot(repoRoot)).toBe(path.join(repoRoot, 'target', 'release'));

		process.env.CARGO_TARGET_DIR = '   ';
		expect(resolveReleaseRoot(repoRoot)).toBe(path.join(repoRoot, 'target', 'release'));
	});

	it('resolves relative and absolute CARGO_TARGET_DIR values cleanly', () => {
		const repoRoot = path.resolve('/repo/keeppeek');
		process.env.CARGO_TARGET_DIR = 'custom-target';
		expect(resolveCargoTargetRoot(repoRoot)).toBe(path.resolve(repoRoot, 'custom-target'));
		expect(resolveReleaseRoot(repoRoot)).toBe(
			path.join(path.resolve(repoRoot, 'custom-target'), 'release')
		);

		const absoluteTarget = path.resolve('/tmp/kp-target-qa2-perf');
		process.env.CARGO_TARGET_DIR = `  ${absoluteTarget}  `;
		expect(resolveCargoTargetRoot(repoRoot)).toBe(absoluteTarget);
		expect(resolveReleaseRoot(repoRoot)).toBe(path.join(absoluteTarget, 'release'));
	});
});
