import { expect, test, type Page } from '@playwright/test';
import { readFile } from 'node:fs/promises';
import { gunzipSync } from 'node:zlib';
import { create } from '@bufbuild/protobuf';
import {
	ReportingAuditEventKind,
	ReportingAuditMode,
	ReportingAuditResultSchema,
	ReportingGrantResultSchema,
	ReportingResultSchema,
	ReportingStatusResultSchema,
	type ReportingCommand
} from '../src/lib/proto/webrtc_pb';
import { mockControlPeer } from './fixtures/control-peer';
import { reportingRequestHandler, reportingService } from './reporting-service';

type MockOptions = {
	generations?: string[];
	configured?: boolean;
	failGrantStatus?: number;
	dropFirstFinalize?: boolean;
};

type FixtureService = ReturnType<typeof reportingService>;

const serviceOrigin = 'https://reporting.invalid';
const privateCanaries = ['private-canary-secret', '192.168.2.44', 'camera-secret'];
const defaultRuntimeConfiguration = {
	host: '0.0.0.0',
	port: 3000,
	camera_count: 0,
	storage: {
		medium_term_path: '/recordings',
		long_term_path: '/recordings',
		recording_catalog_path: '/recordings/recordings.db',
		event_thumbnail_path: '/recordings/.event-thumbnails',
		event_thumbnail_max_mb: 1024,
		short_term_secs: 120,
		medium_term_secs: 1800,
		flush_interval_secs: 60,
		write_buffer_bytes: 8192,
		long_term_max_gb: 0
	},
	recording_estimate: {
		estimated_bitrate_bps: 0,
		bytes_per_day: 0,
		known_streams: 0,
		unknown_streams: 0,
		estimated_retention_days: null
	}
};

function auditEventName(event: ReportingAuditEventKind): string {
	switch (event) {
		case ReportingAuditEventKind.START:
			return 'start';
		case ReportingAuditEventKind.CANCEL:
			return 'cancel';
		case ReportingAuditEventKind.LOCAL_DOWNLOAD:
			return 'local_download';
		case ReportingAuditEventKind.COMPLETE:
			return 'complete';
		case ReportingAuditEventKind.FAILED:
			return 'failed';
		default:
			return 'unspecified';
	}
}

function auditModeName(mode: ReportingAuditMode): string | undefined {
	switch (mode) {
		case ReportingAuditMode.LOGS_ONLY:
			return 'logs_only';
		case ReportingAuditMode.SCREEN:
			return 'screen';
		default:
			return undefined;
	}
}

async function routeReportingService(
	page: Page,
	service: FixtureService,
	dropFirstFinalize: boolean,
	serviceRequests: string[]
) {
	let droppedFinalize = false;
	await page.route(`${serviceOrigin}/**`, async (route) => {
		const request = route.request();
		const url = new URL(request.url());
		serviceRequests.push(`${request.method()} ${url.pathname}`);
		const handler = reportingRequestHandler(service, new URL(page.url()).origin);
		const headers = new Headers(request.headers());
		if (dropFirstFinalize && url.pathname.endsWith('/finalize') && !droppedFinalize) {
			droppedFinalize = true;
			await handler(new Request(request.url(), { method: 'POST', headers }));
			await route.abort('failed');
			return;
		}
		const body = request.postDataBuffer();
		const init: RequestInit = { method: request.method(), headers };
		if (body && request.method() !== 'GET' && request.method() !== 'HEAD') {
			init.body = new Uint8Array(body);
		}
		const response = await handler(new Request(request.url(), init));
		let responseBody = Buffer.from(await response.arrayBuffer());
		if (
			url.pathname.endsWith('/finalize') ||
			(request.method() === 'GET' && /^\/v1\/reports\/[^/]+$/.test(url.pathname))
		) {
			const parsed = JSON.parse(responseBody.toString('utf8')) as {
				state: string;
				issueUrl?: string;
			};
			if (parsed.state === 'complete' && parsed.issueUrl) {
				parsed.issueUrl = 'https://github.com/xnorpx/keeppeek/issues/4242';
				responseBody = Buffer.from(JSON.stringify(parsed));
			}
		}
		await route.fulfill({
			status: response.status,
			headers: Object.fromEntries(response.headers.entries()),
			body: responseBody
		});
	});
}

async function installReportingFixture(page: Page, options: MockOptions = {}) {
	const generations = [...(options.generations ?? ['recorder-gen-1', 'recorder-gen-1'])];
	const service = reportingService(() => Date.now(), privateCanaries);
	const serviceRequests: string[] = [];
	const recorderReportingRequests: string[] = [];
	const auditPayloads: Array<Record<string, unknown>> = [];
	let snapshotCalls = 0;

	await routeReportingService(page, service, Boolean(options.dropFirstFinalize), serviceRequests);
	await mockControlPeer(page, {
		accessRole: 'administrator',
		runtimeConfiguration: defaultRuntimeConfiguration,
		metricsSnapshot: 'keeppeek_server_info{host="keeppeek-private.local"} 1\n',
		logSnapshot: () => {
			const call = snapshotCalls++;
			const generation = generations[Math.min(call, generations.length - 1)];
			const beforeEntry = {
				sequence: 1n,
				timestampMs: BigInt(Date.UTC(2026, 7, 12, 12, 0, 0)),
				level: 'info',
				target: 'keeppeek::server',
				message: 'server-before-window-marker'
			};
			const insideEntry = {
				sequence: 2n,
				timestampMs: BigInt(Date.UTC(2026, 7, 12, 12, 0, 1)),
				level: 'warn',
				target: 'keeppeek::server',
				message: 'server-inside-window-marker token=camera-secret 192.168.2.44'
			};
			const entries = call === 0 ? [beforeEntry] : [beforeEntry, insideEntry];
			return {
				entries,
				oldestSequence: 1n,
				newestSequence: entries.at(-1)?.sequence ?? 1n,
				truncated: false,
				generation,
				activeStreams: 0n
			};
		},
		onReportingCommand: (command: ReportingCommand) => {
			if (command.action.case === 'getStatus') {
				recorderReportingRequests.push('ReportingCommand.getStatus');
				return create(ReportingResultSchema, {
					result: {
						case: 'status',
						value: create(
							ReportingStatusResultSchema,
							options.configured
								? { configured: true, origin: serviceOrigin, retentionDays: 14 }
								: { configured: false }
						)
					}
				});
			}
			if (command.action.case === 'createGrant') {
				recorderReportingRequests.push('ReportingCommand.createGrant');
				if (options.failGrantStatus) {
					return { error: 'service unavailable' };
				}
				const req = command.action.value;
				const diagnostics = req.manifest?.artifacts?.diagnostics;
				const screen = req.manifest?.artifacts?.screen;
				const created = service.create(
					service.recorderKey,
					req.idempotencyKey,
					{
						version: req.manifest?.version ?? 1,
						title: req.manifest?.title ?? '',
						description: req.manifest?.description ?? '',
						reproduction: req.manifest?.reproduction ?? '',
						expected: req.manifest?.expected ?? '',
						actual: req.manifest?.actual ?? '',
						evidenceWarnings: req.manifest?.evidenceWarnings ?? [],
						artifacts: {
							diagnostics: {
								type: diagnostics?.mimeType ?? 'application/gzip',
								bytes: Number(diagnostics?.bytes ?? 0n)
							},
							...(screen ? { screen: { type: screen.mimeType, bytes: Number(screen.bytes) } } : {})
						}
					},
					14
				);
				return create(ReportingResultSchema, {
					result: {
						case: 'grant',
						value: create(ReportingGrantResultSchema, {
							id: created.id,
							grant: created.grant,
							expires: BigInt(created.expires)
						})
					}
				});
			}
			if (command.action.case === 'recordAudit') {
				recorderReportingRequests.push('ReportingCommand.recordAudit');
				const audit = command.action.value;
				const mode = auditModeName(audit.mode);
				auditPayloads.push({
					event: auditEventName(audit.event),
					...(mode ? { mode } : {}),
					...(audit.reportId !== undefined ? { report_id: audit.reportId } : {})
				});
				return create(ReportingResultSchema, {
					result: { case: 'audit', value: create(ReportingAuditResultSchema) }
				});
			}
			return { error: 'unexpected reporting action' };
		}
	});
	return { service, serviceRequests, recorderReportingRequests, auditPayloads };
}

async function fillReportFields(page: Page) {
	const dialog = page.getByRole('dialog');
	await dialog.getByLabel('Issue title').fill('Playback stalled on clip');
	await dialog.getByLabel('Problem description').fill('Clip stopped at 192.168.2.44.');
	await dialog.getByLabel('Steps to reproduce').fill('Open Keep and press play.');
	await dialog.getByLabel('Expected behavior').fill('Playback advances smoothly.');
	await dialog.getByLabel('Actual behavior').fill('Playback stays paused.');
}

test('makes zero reporting requests when idle across settings and logs', async ({ page }) => {
	const { serviceRequests, recorderReportingRequests } = await installReportingFixture(page, {
		configured: true
	});
	await page.goto('/settings');
	await page.getByRole('link', { name: 'View logs' }).click();
	await expect(page).toHaveURL(/\/settings\/logs$/);
	expect(recorderReportingRequests).toEqual([]);
	expect(serviceRequests).toEqual([]);
});

test('submits one confirmed report with same-generation server logs and retries idempotently', async ({
	page
}) => {
	const { service, serviceRequests, auditPayloads } = await installReportingFixture(page, {
		configured: true,
		generations: ['recorder-gen-same', 'recorder-gen-same'],
		dropFirstFinalize: true
	});
	await page.goto('/settings');
	await page.getByRole('button', { name: 'Report a bug' }).click();
	const dialog = page.getByRole('dialog');
	await dialog.getByRole('button', { name: 'Collect logs only' }).click();
	await page.evaluate(() => console.info('browser-inside-window-marker'));
	await page
		.getByRole('complementary', { name: 'Bug report in progress' })
		.getByRole('button', { name: 'Stop', exact: true })
		.click();
	await expect(dialog).toHaveAccessibleName('Review bug report');
	await expect(dialog.getByText('1 browser and 1 server log entries')).toBeVisible();

	await fillReportFields(page);
	await dialog.getByRole('button', { name: 'Review submission' }).click();
	await expect(dialog.getByText('Clip stopped at [REDACTED_IP].', { exact: true })).toBeVisible();
	expect(serviceRequests).toEqual([]);

	await dialog.getByRole('button', { name: 'Confirm and submit' }).click();
	await expect(dialog.getByRole('button', { name: 'Retry submission' })).toBeVisible();
	await dialog.getByRole('button', { name: 'Retry submission' }).click();
	await expect(dialog.getByRole('link', { name: 'Open the created GitHub issue' })).toHaveAttribute(
		'href',
		'https://github.com/xnorpx/keeppeek/issues/4242'
	);
	await dialog.getByRole('button', { name: 'Done', exact: true }).click();
	await expect(dialog).not.toBeVisible();

	expect(service.createdIssues()).toHaveLength(1);
	expect(service.createdIssues()[0]).not.toContain('192.168.2.44');
	expect(service.createdIssues()[0]).not.toContain('camera-secret');
	const auditText = JSON.stringify(auditPayloads);
	const auditEvents = auditPayloads.map((entry) => entry.event);
	expect(auditEvents).toContain('start');
	expect(auditEvents).toContain('complete');
	expect(auditEvents).not.toContain('cancel');
	expect(auditText).not.toContain('Playback stalled on clip');
	expect(auditText).not.toContain('192.168.2.44');
});

test('discloses recorder restart across log generation change and keeps local downloads when remote fails', async ({
	page
}) => {
	const { auditPayloads } = await installReportingFixture(page, {
		configured: true,
		generations: ['recorder-gen-1', 'recorder-gen-2'],
		failGrantStatus: 502
	});
	await page.goto('/settings');
	await page.getByRole('button', { name: 'Report a bug' }).click();
	const dialog = page.getByRole('dialog');
	await dialog.getByRole('button', { name: 'Collect logs only' }).click();
	await page.evaluate(() => console.info('restart-window-browser-marker'));
	await page
		.getByRole('complementary', { name: 'Bug report in progress' })
		.getByRole('button', { name: 'Stop', exact: true })
		.click();
	await expect(dialog).toHaveAccessibleName('Review bug report');
	await expect(dialog.getByText('The recorder restarted during the report.')).toBeVisible();
	await expect(dialog.getByText('1 browser and 0 server log entries')).toBeVisible();

	await fillReportFields(page);
	await dialog.getByRole('button', { name: 'Review submission' }).click();
	await dialog.getByRole('button', { name: 'Confirm and submit' }).click();
	await expect(dialog.getByRole('button', { name: 'Retry submission' })).toBeVisible();

	const downloadPromise = page.waitForEvent('download');
	await dialog.getByRole('button', { name: 'Download report diagnostics' }).click();
	const downloadedPath = await (await downloadPromise).path();
	if (!downloadedPath) throw new Error('Expected local fallback diagnostics package');
	const bundle = gunzipSync(await readFile(downloadedPath)).toString('utf8');
	expect(bundle).toContain('server-log-generation-changed');
	expect(bundle).toContain('restart-window-browser-marker');
	expect(bundle).not.toContain('server-inside-window-marker');
	expect(auditPayloads.map((entry) => entry.event)).toContain('failed');
	expect(auditPayloads.map((entry) => entry.event)).toContain('local_download');
});

test('falls back to logs-only on display permission denial without calling getUserMedia', async ({
	page
}) => {
	await page.addInitScript(() => {
		const win = window as unknown as {
			__getUserMediaCalled?: boolean;
			__displayConstraints?: unknown;
		};
		win.__getUserMediaCalled = false;
		Object.defineProperty(navigator, 'mediaDevices', {
			configurable: true,
			value: {
				getDisplayMedia: async (constraints: unknown) => {
					win.__displayConstraints = constraints;
					throw new DOMException('Permission denied', 'NotAllowedError');
				},
				getUserMedia: async () => {
					win.__getUserMediaCalled = true;
					throw new Error('getUserMedia must never be called');
				}
			}
		});
	});
	await installReportingFixture(page, { configured: false });
	await page.goto('/settings');
	await page.getByRole('button', { name: 'Report a bug' }).click();
	await page.getByRole('dialog').getByRole('button', { name: 'Record screen' }).click();
	const indicator = page.getByRole('complementary', { name: 'Bug report in progress' });
	await expect(indicator).toContainText('Screen unavailable. Collecting logs.');
	const captureCheck = await page.evaluate(() => {
		const win = window as unknown as {
			__getUserMediaCalled?: boolean;
			__displayConstraints?: unknown;
		};
		return {
			getUserMediaCalled: win.__getUserMediaCalled,
			displayConstraints: win.__displayConstraints
		};
	});
	expect(captureCheck.getUserMediaCalled).toBe(false);
	expect(captureCheck.displayConstraints).toEqual({ video: true, audio: false });
	await indicator.getByRole('button', { name: 'Stop', exact: true }).click();
	await expect(page.getByRole('dialog')).toHaveAccessibleName('Review bug report');
});

test('degrades honestly when CompressionStream and MediaRecorder are unavailable', async ({
	page
}) => {
	await page.addInitScript(() => {
		Object.defineProperty(window, 'MediaRecorder', { configurable: true, value: undefined });
	});
	await installReportingFixture(page, { configured: false });
	await page.goto('/settings');
	const reportButton = page.getByRole('button', { name: 'Report a bug' });
	await expect(reportButton).toBeVisible();
	await page.evaluate(() => {
		Object.defineProperty(window, 'CompressionStream', { configurable: true, value: undefined });
	});
	await reportButton.click();
	const dialog = page.getByRole('dialog');
	await expect(dialog.getByRole('button', { name: 'Record screen' })).toBeDisabled();
	await dialog.getByRole('button', { name: 'Collect logs only' }).click();
	await page
		.getByRole('complementary', { name: 'Bug report in progress' })
		.getByRole('button', { name: 'Stop', exact: true })
		.click();
	await expect(dialog).toHaveAccessibleName('Review bug report');
	await expect(dialog.getByText('The diagnostics package could not be prepared.')).toBeVisible();
	await expect(dialog.getByRole('button', { name: 'Download report diagnostics' })).toHaveCount(0);
});
