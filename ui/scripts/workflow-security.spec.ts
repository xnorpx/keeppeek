import { readdirSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'bun:test';

type WorkflowJob = {
	if?: string;
	needs?: string | string[];
	'runs-on'?: string | string[];
	'continue-on-error'?: boolean | string;
	strategy?: {
		matrix?: Record<string, unknown>;
	};
	environment?: string | { name?: string };
	env?: Record<string, string>;
	steps?: Array<{
		name?: string;
		uses?: string;
		with?: Record<string, string>;
		env?: Record<string, string>;
		run?: string;
	}>;
};

type WorkflowDocument = {
	on?: Record<string, unknown> | string[];
	jobs?: Record<string, WorkflowJob>;
};

const repoRoot = resolve(fileURLToPath(new URL('../..', import.meta.url)));
const workflowsDir = resolve(repoRoot, '.github/workflows');
const workflowFiles = readdirSync(workflowsDir)
	.filter((fileName) => fileName.endsWith('.yml'))
	.sort();

const forbiddenPlaintextVars = [
	'vars.AZURE_CLIENT_ID',
	'vars.AZURE_TENANT_ID',
	'vars.AZURE_SUBSCRIPTION_ID',
	'vars.AZURE_SPEECH_RESOURCE_ID',
	'vars.ARTIFACT_SIGNING_ENDPOINT',
	'vars.ARTIFACT_SIGNING_ACCOUNT',
	'vars.ARTIFACT_SIGNING_PROFILE'
] as const;

const dependabotPullRequestJobs = new Set([
	'check-public-demo-cameras.yml:check-sources',
	'ci.yml:changes',
	'ci.yml:fmt',
	'ci.yml:godzilla',
	'ci.yml:rust-compatibility-gate',
	'ci.yml:ui-gate',
	'ci.yml:quality-report',
	'codeql.yml:analyze',
	'security.yml:dependency-review',
	'visual-regression.yml:storybook'
]);

function assertDependabotPullRequestGate(jobKey: string, condition: string) {
	expect(condition, `${jobKey} must limit dependabot to pull_request events`).toContain(
		"github.event_name == 'pull_request'"
	);
	expect(condition, `${jobKey} must allow dependabot[bot] as actor`).toContain(
		"github.actor == 'dependabot[bot]'"
	);
	expect(
		condition,
		`${jobKey} must limit dependabot triggering_actor to dependabot[bot] or xnorpx`
	).toContain(
		"(github.triggering_actor == 'dependabot[bot]' || github.triggering_actor == 'xnorpx')"
	);
	expect(condition, `${jobKey} must require dependabot[bot] as pull request author`).toContain(
		"github.event.pull_request.user.login == 'dependabot[bot]'"
	);
	expect(condition, `${jobKey} must block fork pull requests`).toContain(
		"github.event.pull_request.head.repo.full_name == 'xnorpx/keeppeek'"
	);
}

function assertEntryOrOverrideGate(
	jobKey: string,
	condition: string,
	options: {
		allowsDependabot: boolean;
		hasPullRequestTrigger: boolean;
		hasScheduleTrigger: boolean;
	}
) {
	expect(condition, `${jobKey} must pin repository`).toContain(
		"github.repository == 'xnorpx/keeppeek'"
	);
	expect(condition, `${jobKey} must pin actor`).toContain("github.actor == 'xnorpx'");
	expect(condition, `${jobKey} must pin triggering_actor`).toContain(
		"github.triggering_actor == 'xnorpx'"
	);
	const allowedActors = options.allowsDependabot ? ['xnorpx', 'dependabot[bot]'] : ['xnorpx'];
	for (const [, actor] of condition.matchAll(/github\.(?:triggering_)?actor\s*==\s*'([^']+)'/g)) {
		expect(allowedActors, `${jobKey} must not grant access to ${actor}`).toContain(actor);
	}
	if (options.hasScheduleTrigger && condition.includes("github.event_name == 'schedule'")) {
		expect(condition, `${jobKey} must restrict schedule runs to refs/heads/main`).toContain(
			"github.ref == 'refs/heads/main'"
		);
	}
	if (
		options.hasPullRequestTrigger &&
		!condition.includes("github.event_name == 'push'") &&
		!condition.includes("github.event_name == 'schedule' ||") &&
		!(condition.includes("github.event_name == 'schedule'") && !condition.includes('pull_request'))
	) {
		expect(condition, `${jobKey} must block fork pull requests`).toContain(
			"github.event.pull_request.head.repo.full_name == 'xnorpx/keeppeek'"
		);
	}
}

describe('GitHub Actions security and secret masking boundaries', () => {
	it('never reads Azure Service Principal, Tenant, Subscription, or Signing IDs from unmasked vars.*', () => {
		expect(workflowFiles.length).toBeGreaterThanOrEqual(12);
		for (const fileName of workflowFiles) {
			const source = readFileSync(resolve(workflowsDir, fileName), 'utf8');
			for (const forbidden of forbiddenPlaintextVars) {
				expect(
					source,
					`${fileName} must store ${forbidden} in secrets.*, never vars.*`
				).not.toContain(forbidden);
			}
		}
	});

	it('isolates every azure/login step to a named environment with masked secrets and zero debug dumps', () => {
		let azureLoginCount = 0;
		for (const fileName of workflowFiles) {
			const source = readFileSync(resolve(workflowsDir, fileName), 'utf8');
			const doc = Bun.YAML.parse(source) as WorkflowDocument;
			for (const [jobId, job] of Object.entries(doc.jobs ?? {})) {
				const steps = job.steps ?? [];
				const loginStep = steps.find((step) => step.uses?.startsWith('azure/login@'));
				if (!loginStep) continue;
				azureLoginCount += 1;
				expect(
					job.environment,
					`${fileName}:${jobId} must run inside a protected environment`
				).toBeDefined();
				expect(loginStep.with?.['client-id']).toBe('${{ secrets.AZURE_CLIENT_ID }}');
				expect(loginStep.with?.['tenant-id']).toBe('${{ secrets.AZURE_TENANT_ID }}');
				expect(loginStep.with?.['subscription-id']).toBe('${{ secrets.AZURE_SUBSCRIPTION_ID }}');
				expect(job.env?.AZURE_CORE_OUTPUT).toBe('none');
				for (const step of steps) {
					const script = step.run ?? '';
					expect(script, `${fileName}:${jobId} must never enable shell xtrace`).not.toMatch(
						/\bset\s+-[a-z]*x/
					);
					expect(script, `${fileName}:${jobId} must never dump az account details`).not.toContain(
						'az account show'
					);
				}
			}
		}
		expect(azureLoginCount).toBe(3);
	});

	it('restricts every workflow entry job and override gate job to xnorpx or same-repo dependabot PRs', () => {
		const seenDependabotJobs = new Set<string>();

		for (const fileName of workflowFiles) {
			const source = readFileSync(resolve(workflowsDir, fileName), 'utf8');
			const doc = Bun.YAML.parse(source) as WorkflowDocument;
			const triggers = doc.on && !Array.isArray(doc.on) ? doc.on : {};
			const hasPullRequestTrigger = 'pull_request' in triggers;
			const hasScheduleTrigger = 'schedule' in triggers;
			const hasWorkflowRunTrigger = 'workflow_run' in triggers;

			for (const [jobId, job] of Object.entries(doc.jobs ?? {})) {
				const jobKey = `${fileName}:${jobId}`;
				const condition = String(job.if ?? '');
				const isEntryJob = !job.needs;
				const overridesNeeds =
					condition.includes('cancelled()') ||
					condition.includes('always()') ||
					condition.includes('failure()');
				const touchesAzure = (job.steps ?? []).some((step) =>
					step.uses?.startsWith('azure/login@')
				);
				const allowsDependabot = dependabotPullRequestJobs.has(jobKey);

				if (allowsDependabot) {
					seenDependabotJobs.add(jobKey);
					expect(hasPullRequestTrigger, `${jobKey} must belong to a pull_request workflow`).toBe(
						true
					);
					expect(
						job.environment,
						`${jobKey} must never use a protected environment`
					).toBeUndefined();
					expect(touchesAzure, `${jobKey} must never log in to Azure`).toBe(false);
					assertDependabotPullRequestGate(jobKey, condition);
				} else {
					expect(condition, `${jobKey} must not grant dependabot[bot] access`).not.toContain(
						'dependabot[bot]'
					);
				}

				if (isEntryJob || overridesNeeds || touchesAzure) {
					assertEntryOrOverrideGate(jobKey, condition, {
						allowsDependabot,
						hasPullRequestTrigger,
						hasScheduleTrigger
					});
				}
			}

			if (hasWorkflowRunTrigger) {
				expect(source, `${fileName} must validate workflow_run head_repository`).toContain(
					"github.event.workflow_run.head_repository.full_name == 'xnorpx/keeppeek'"
				);
				expect(source, `${fileName} must validate workflow_run actor`).toContain(
					"github.event.workflow_run.actor.login == 'xnorpx'"
				);
			}
		}

		expect([...seenDependabotJobs].sort()).toEqual([...dependabotPullRequestJobs].sort());
	});

	it('avoids write API calls and PR cache exports on read-only dependabot pull_request runs', () => {
		const codeql = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'codeql.yml'), 'utf8')
		) as WorkflowDocument;
		const analyzeStep = codeql.jobs?.analyze?.steps?.find((step) =>
			step.uses?.startsWith('github/codeql-action/analyze@')
		);
		expect(analyzeStep?.with?.upload).toBe(
			"${{ github.actor == 'dependabot[bot]' && 'never' || 'always' }}"
		);

		const security = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'security.yml'), 'utf8')
		) as WorkflowDocument;
		const reviewStep = security.jobs?.['dependency-review']?.steps?.find((step) =>
			step.uses?.startsWith('actions/dependency-review-action@')
		);
		expect(reviewStep?.with?.['comment-summary-in-pr']).toBe(
			"${{ github.actor == 'dependabot[bot]' && 'never' || 'always' }}"
		);

		const ci = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'ci.yml'), 'utf8')
		) as WorkflowDocument;
		const qualityScript = ci.jobs?.['quality-report']?.steps?.find((step) =>
			step.uses?.startsWith('actions/github-script@')
		)?.with?.script;
		expect(qualityScript).toContain("context.actor === 'dependabot[bot]'");

		const dockerBuildStep = ci.jobs?.container?.steps?.find((step) =>
			step.uses?.startsWith('docker/build-push-action@')
		);
		expect(dockerBuildStep?.with?.['cache-to']).toBe(
			"${{ github.event_name == 'push' && github.ref == 'refs/heads/main' && 'type=gha,mode=max' || '' }}"
		);
	});

	it('limits each workflow to at most one macOS hosted runner job', () => {
		const isMacosLabel = (value: unknown) =>
			typeof value === 'string' && value.toLowerCase().startsWith('macos-');

		const countMacosRunners = (job: WorkflowJob): number => {
			const runsOn = job['runs-on'];
			const matrix = job.strategy?.matrix ?? {};
			const axisEntries = Object.entries(matrix).filter(
				([key, val]) => key !== 'include' && key !== 'exclude' && Array.isArray(val)
			) as Array<[string, unknown[]]>;
			const includeEntries = Array.isArray(matrix.include)
				? (matrix.include as Array<Record<string, unknown>>)
				: [];

			if (typeof runsOn === 'string' && isMacosLabel(runsOn)) {
				const axisProduct = axisEntries.reduce((product, [, vals]) => product * vals.length, 1);
				return axisEntries.length > 0 ? axisProduct : Math.max(1, includeEntries.length);
			}
			const matrixKey =
				typeof runsOn === 'string'
					? /^\$\{\{\s*matrix\.([a-zA-Z0-9_-]+)\s*\}\}$/.exec(runsOn)?.[1]
					: undefined;
			if (!matrixKey) return 0;

			let count = 0;
			const targetAxis = axisEntries.find(([key]) => key === matrixKey);
			if (targetAxis) {
				const macValues = targetAxis[1].filter(isMacosLabel).length;
				const otherProduct = axisEntries
					.filter(([key]) => key !== matrixKey)
					.reduce((product, [, vals]) => product * vals.length, 1);
				count += macValues * otherProduct;
			}
			count += includeEntries.filter((entry) => isMacosLabel(entry[matrixKey])).length;
			return count;
		};

		for (const fileName of workflowFiles) {
			const source = readFileSync(resolve(workflowsDir, fileName), 'utf8');
			const doc = Bun.YAML.parse(source) as WorkflowDocument;
			const totalMacos = Object.values(doc.jobs ?? {}).reduce(
				(sum, job) => sum + countMacosRunners(job),
				0
			);
			expect(
				totalMacos,
				`${fileName} must schedule at most 1 macOS runner job`
			).toBeLessThanOrEqual(1);
		}
	});

	it('keeps PR required Linux and Windows gates independent of post-merge macOS runners', () => {
		const toNeeds = (job?: WorkflowJob) =>
			Array.isArray(job?.needs) ? job.needs : job?.needs ? [job.needs] : [];

		const ci = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'ci.yml'), 'utf8')
		) as WorkflowDocument;
		expect(ci.jobs?.macos).toBeUndefined();
		expect(ci.jobs?.['windows-release-build']).toBeUndefined();
		expect(ci.jobs?.['windows-signing']).toBeUndefined();
		expect(ci.jobs?.['rust-test-windows-main']?.if).toBe("github.event_name == 'push'");
		const gate = ci.jobs?.['rust-compatibility-gate'];
		expect(toNeeds(gate)).not.toContain('macos');
		expect(gate?.strategy?.matrix?.os).toEqual(['ubuntu-latest', 'windows-latest']);
		expect(ci.jobs?.['ui-unit-bun']).toBeUndefined();
		const mainReleaseGateNeeds = toNeeds(ci.jobs?.['main-release-gate']);
		expect(mainReleaseGateNeeds).not.toContain('macos');
		expect(mainReleaseGateNeeds).not.toContain('windows-signing');
		expect(mainReleaseGateNeeds).toContain('rust-test-windows-main');

		const mainWorkflow = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'main.yml'), 'utf8')
		) as WorkflowDocument;
		expect(mainWorkflow.jobs?.['macos-ui-e2e']).toBeUndefined();
		expect(toNeeds(mainWorkflow.jobs?.['main-gate'])).not.toContain('macos-ui-e2e');

		const macosCiWorkflow = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'macos-ci.yml'), 'utf8')
		) as WorkflowDocument;
		expect(macosCiWorkflow.jobs?.macos?.['runs-on']).toBe('macos-latest');
		expect(String(macosCiWorkflow.jobs?.macos?.if ?? '')).toContain(
			"github.event.schedule == '17 6 * * *'"
		);

		const releaseWorkflow = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'release.yml'), 'utf8')
		) as WorkflowDocument;
		expect(releaseWorkflow.jobs?.build).toBeUndefined();
		for (const jobId of ['build-linux', 'build-windows'] as const) {
			const include = (releaseWorkflow.jobs?.[jobId]?.strategy?.matrix?.include ?? []) as Array<
				Record<string, unknown>
			>;
			expect(include.length).toBeGreaterThan(0);
			expect(
				include.some((entry) => entry.platform === 'macos-aarch64' || entry.os === 'macos-latest')
			).toBe(false);
		}
		expect(toNeeds(releaseWorkflow.jobs?.['windows-signing'])).toContain('build-windows');
		expect(toNeeds(releaseWorkflow.jobs?.['windows-signing'])).not.toContain('build-macos');
		expect(toNeeds(releaseWorkflow.jobs?.['publish-linux-manifests'])).toContain('build-linux');
		expect(toNeeds(releaseWorkflow.jobs?.['publish-linux-manifests'])).not.toContain('build-macos');
		expect(toNeeds(releaseWorkflow.jobs?.['publish-linux-manifests'])).not.toContain(
			'windows-signing'
		);
		expect(toNeeds(releaseWorkflow.jobs?.['publish-windows-manifests'])).toContain(
			'windows-signing'
		);
		expect(toNeeds(releaseWorkflow.jobs?.['publish-windows-manifests'])).not.toContain(
			'build-macos'
		);
		expect(releaseWorkflow.jobs?.['build-macos']?.['runs-on']).toBe('macos-latest');
		expect(releaseWorkflow.jobs?.['build-macos']?.['continue-on-error']).toBe(true);
		const macosManifestJob = releaseWorkflow.jobs?.['publish-macos-manifest'];
		expect(macosManifestJob?.['continue-on-error']).toBe(true);
		expect(toNeeds(macosManifestJob)).toContain('build-macos');
		expect(String(macosManifestJob?.if ?? '')).toContain(
			"needs.build-macos.outputs.uploaded == 'true'"
		);
		const verifyStep = releaseWorkflow.jobs?.['create-release']?.steps?.find(
			(step) => step.name === 'Verify release commit passed CI and Main on main'
		);
		expect(verifyStep?.if).toBe("env.RELEASE_REF_TYPE == 'tag'");
		expect(verifyStep?.run ?? '').toContain('workflows/ci.yml/runs');
		expect(verifyStep?.run ?? '').toContain('workflows/main.yml/runs');
		for (const [jobId, job] of Object.entries(releaseWorkflow.jobs ?? {})) {
			for (const step of job.steps ?? []) {
				if (step.uses?.startsWith('Swatinem/rust-cache@')) {
					expect(
						String((step as { if?: string }).if ?? ''),
						`release.yml:${jobId} must gate rust-cache to branch builds`
					).toContain("env.RELEASE_REF_TYPE == 'branch'");
				}
			}
		}
	});

	it('builds only shipped release binaries without tests in release.yml and passes --repo without checkout', () => {
		const releaseWorkflow = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'release.yml'), 'utf8')
		) as WorkflowDocument;
		const forbiddenTestCommands =
			/\b(?:cargo\s+test|cargo\s+nextest|bun\s+test|vitest|playwright|pytest)\b/;

		for (const [jobId, job] of Object.entries(releaseWorkflow.jobs ?? {})) {
			const steps = job.steps ?? [];
			const hasCheckout = steps.some((step) => step.uses?.startsWith('actions/checkout@'));
			for (const step of steps) {
				const script = step.run ?? '';
				expect(script, `release.yml:${jobId} must not run tests during release builds`).not.toMatch(
					forbiddenTestCommands
				);
				for (const line of script.split('\n')) {
					if (/\bcargo\s+build\b/.test(line)) {
						expect(line, `release.yml:${jobId} must build with --release`).toContain('--release');
					}
				}
				if (!hasCheckout && script.includes('gh release ')) {
					const releaseCommands = script
						.replace(/\\\n\s*/g, ' ')
						.split('\n')
						.filter((line) => /\bgh\s+release\s+(?:download|upload)\b/.test(line));
					expect(releaseCommands.length).toBeGreaterThan(0);
					for (const command of releaseCommands) {
						expect(
							command,
							`release.yml:${jobId} calls gh release without checkout and must pass --repo "$GITHUB_REPOSITORY"`
						).toContain('--repo "$GITHUB_REPOSITORY"');
					}
				}
			}
		}
	});

	it('restricts realtime and duplicate cross-platform jobs to post-merge push runs gated by main-release-gate', () => {
		const ci = Bun.YAML.parse(
			readFileSync(resolve(workflowsDir, 'ci.yml'), 'utf8')
		) as WorkflowDocument;
		const jobs = ci.jobs ?? {};
		const toNeeds = (job?: WorkflowJob) =>
			Array.isArray(job?.needs) ? job.needs : job?.needs ? [job.needs] : [];

		const mainGateNeeds = new Set(toNeeds(jobs['main-release-gate']));
		const uiGateNeeds = new Set(toNeeds(jobs['ui-gate']));
		const rustGateNeeds = new Set(toNeeds(jobs['rust-compatibility-gate']));
		const qualityReportNeeds = new Set(toNeeds(jobs['quality-report']));

		expect(mainGateNeeds.has('ui-gate')).toBe(true);
		expect(mainGateNeeds.has('rust-compatibility-gate')).toBe(true);

		const postMergeOnlyJobs = [
			'rust-test-realtime',
			'ui-e2e-build',
			'ui-authentication-e2e-build',
			'ui-e2e',
			'ui-playback-performance',
			'home-assistant-container',
			'external-analysis-conformance',
			'object-detection-integration',
			'container',
			'fake-cameras-container',
			'ui-windows-build',
			'object-detection-example-windows'
		] as const;

		for (const jobId of postMergeOnlyJobs) {
			const job = jobs[jobId];
			expect(job, `ci.yml:${jobId} must exist`).toBeDefined();
			expect(job?.if, `ci.yml:${jobId} must run only on push`).toBe("github.event_name == 'push'");
			const gatedByMainRelease =
				mainGateNeeds.has(jobId) || uiGateNeeds.has(jobId) || rustGateNeeds.has(jobId);
			expect(
				gatedByMainRelease,
				`ci.yml:${jobId} must gate main-release-gate directly or via ui-gate / rust-compatibility-gate`
			).toBe(true);
			expect(
				qualityReportNeeds.has(jobId),
				`ci.yml:${jobId} must not delay PR quality-report`
			).toBe(false);
		}
	});
});
