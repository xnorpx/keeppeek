import path from 'node:path';

export function resolveCargoTargetRoot(repositoryRoot: string): string {
	const configured = process.env.CARGO_TARGET_DIR?.trim();
	return configured
		? path.resolve(repositoryRoot, configured)
		: path.join(repositoryRoot, 'target');
}

export function resolveReleaseRoot(repositoryRoot: string): string {
	return path.join(resolveCargoTargetRoot(repositoryRoot), 'release');
}
