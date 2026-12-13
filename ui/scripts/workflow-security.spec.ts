import { readdirSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'bun:test';

type WorkflowJob = {
	if?: string;
	needs?: string | string[];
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
		expect(azureLoginCount).toBe(4);
	});

	it('restricts every workflow entry job and override gate job to xnorpx on xnorpx/keeppeek', () => {
		for (const fileName of workflowFiles) {
			const source = readFileSync(resolve(workflowsDir, fileName), 'utf8');
			const doc = Bun.YAML.parse(source) as WorkflowDocument;
			const triggers = doc.on && !Array.isArray(doc.on) ? doc.on : {};
			const hasPullRequestTrigger = 'pull_request' in triggers;
			const hasScheduleTrigger = 'schedule' in triggers;
			const hasWorkflowRunTrigger = 'workflow_run' in triggers;

			for (const [jobId, job] of Object.entries(doc.jobs ?? {})) {
				const condition = String(job.if ?? '');
				const isEntryJob = !job.needs;
				const overridesNeeds =
					condition.includes('cancelled()') ||
					condition.includes('always()') ||
					condition.includes('failure()');
				const touchesAzure = (job.steps ?? []).some((step) =>
					step.uses?.startsWith('azure/login@')
				);

				if (isEntryJob || overridesNeeds || touchesAzure) {
					expect(condition, `${fileName}:${jobId} must pin repository`).toContain(
						"github.repository == 'xnorpx/keeppeek'"
					);
					expect(condition, `${fileName}:${jobId} must pin actor`).toContain(
						"github.actor == 'xnorpx'"
					);
					expect(condition, `${fileName}:${jobId} must pin triggering_actor`).toContain(
						"github.triggering_actor == 'xnorpx'"
					);
					if (hasScheduleTrigger && condition.includes("github.event_name == 'schedule'")) {
						expect(
							condition,
							`${fileName}:${jobId} must restrict schedule runs to refs/heads/main`
						).toContain("github.ref == 'refs/heads/main'");
					}
					if (
						hasPullRequestTrigger &&
						!condition.includes("github.event_name == 'push'") &&
						!condition.includes("github.event_name == 'schedule' ||") &&
						!(
							condition.includes("github.event_name == 'schedule'") &&
							!condition.includes('pull_request')
						)
					) {
						expect(condition, `${fileName}:${jobId} must block fork pull requests`).toContain(
							"github.event.pull_request.head.repo.full_name == 'xnorpx/keeppeek'"
						);
					}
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
	});
});
