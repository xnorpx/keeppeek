import { DEFAULT_AZURE_SPEECH_VOICE, type DemoScenarioDefinition } from '../src/lib/storybook/demo';

export const healthDiagnosisDemo = {
	metadata: {
		storyId: 'demos-camera-health--triage-and-diagnosis',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '2GO-0',
			frameId: '2GY-0',
			scenarioId: 'health.desktop.overview'
		},
		demo: {
			assetId: 'health.desktop.triage-diagnosis',
			title: 'Triage fleet health and diagnose a camera',
			purpose:
				'Show server-authoritative health triage on /system-health, drilling into an offline camera for missing transport evidence, then switching a UDP-dropping camera to TCP.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] When a camera acts up, a red dot isn't enough—you want to know what actually broke. System Health separates network transport, frames, decode, and recording using live server facts. [[beat:open-offline]] Click Back Yard from priority findings, and you see immediately that transport isn't arriving at all. [[beat:open-porch]] Head back and open Porch—it's online over UDP, yet steadily dropping packets. [[beat:test-tcp]] Hit Test TCP right from the suggested steps to switch RTSP transport cleanly without touching any other camera setting. [[beat:finish-health]] Real diagnosis, fixed in one click."
			},
			durationMs: 20_500,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 18_600,
			captions: [
				{ atMs: 0, text: 'System Health separates transport, frames, decode, and recording.' },
				{ atMs: 3_600, text: 'Open Back Yard to see missing transport evidence immediately.' },
				{ atMs: 8_200, text: 'Switch to Porch to inspect live UDP packet-drop counters.' },
				{ atMs: 14_200, text: 'Test TCP changes RTSP transport without altering other settings.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'FLEET HEALTH',
					headline: 'Server-observed transport, decode & disk checks',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 3_600,
					beat: 'open-offline',
					selector: 'a[aria-label="Diagnose Back Yard from findings"]'
				},
				{
					kind: 'click',
					atMs: 8_200,
					beat: 'open-porch',
					offsetMs: 0,
					selector: 'a[aria-label="Back to Health"]'
				},
				{
					kind: 'click',
					atMs: 9_800,
					beat: 'open-porch',
					offsetMs: 1_400,
					selector: 'a[aria-label="Diagnose Porch from findings"]'
				},
				{
					kind: 'focus-camera',
					atMs: 13_600,
					beat: 'test-tcp',
					offsetMs: 0,
					selector: '[data-camera-diagnosis-body] ol li:nth-child(3) button',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 14_300,
					beat: 'test-tcp',
					offsetMs: 600,
					selector: '[data-camera-diagnosis-body] ol li:nth-child(3) button'
				},
				{
					kind: 'focus-camera',
					atMs: 17_600,
					beat: 'finish-health',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				}
			],
			completionSignal: {
				selector: '[data-desktop-camera-diagnosis] [role="status"]',
				state: 'visible'
			}
		}
	},
	previewScenarioId: 'health.desktop.overview',
	storySource: 'visual-harness/stories/DemoHealthDiagnosis.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoHealthDiagnosisStory.svelte',
		'visual-harness/stories/DemoHealthDiagnosis.stories.ts',
		'src/lib/components/DesktopHealthOverview.svelte',
		'src/lib/components/DesktopCameraDiagnosis.svelte',
		'src/lib/components/DesktopPaperRail.svelte',
		'src/lib/health-presentation.ts',
		'e2e/fixtures/diagnosis.ts'
	]
} as const satisfies DemoScenarioDefinition;

export const fleetConfigDemo = {
	metadata: {
		storyId: 'demos-fleet-config--templates-and-bulk-apply',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '1NF-0',
			frameId: '1NP-0',
			scenarioId: 'cameras.desktop.fleet'
		},
		demo: {
			assetId: 'cameras.desktop.fleet-config',
			title: 'Manage camera templates and bulk fleet changes',
			purpose:
				'Show camera selection on /cameras, effective policy inheritance in FleetConfigurationManager, secret-referencing templates, server-owned bulk diff preview, and per-camera activation status.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					'[[beat:intro]] Updating ten cameras one by one gets old fast. [[beat:select-cameras]] Start in Cameras and check off the feeds you want to change together. [[beat:open-fleet]] Open Fleet configuration to see where every setting comes from—shared defaults, templates, or per-camera overrides. [[beat:open-templates]] Templates bundle reusable recording rules with secret references, so raw passwords never sneak into shared config. [[beat:open-bulk]] Now jump to Bulk, target your selected cameras, choose a template to apply, and get ready to check what changes. [[beat:preview-diff]] Ask the server for an exact preview first so you see every changed line and whether any camera will reconnect—[[beat:apply-bulk]] then apply the plan and watch each camera worker activate cleanly. [[beat:finish-fleet]] Fleet-wide changes, zero surprises.'
			},
			durationMs: 23_500,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 21_600,
			captions: [
				{ atMs: 0, text: 'Select the cameras you want to update together.' },
				{ atMs: 4_400, text: 'Inspect shared defaults, templates, and per-camera overrides.' },
				{ atMs: 8_200, text: 'Templates pair recording policies with secret references.' },
				{ atMs: 12_200, text: 'Target selected cameras and preview the exact server diff.' },
				{ atMs: 18_800, text: 'Apply the plan and confirm per-camera worker activation.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'FLEET CONFIGURATION',
					headline: 'Templates, secret references & previewed diffs',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 1_600,
					beat: 'select-cameras',
					offsetMs: 0,
					selector: '[data-fleet-row="front-door"] > div:last-child input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 2_800,
					beat: 'select-cameras',
					offsetMs: 1_000,
					selector: '[data-fleet-row="driveway"] > div:last-child input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 4_400,
					beat: 'open-fleet',
					selector: '[data-demo-action="open-fleet-config"]'
				},
				{
					kind: 'click',
					atMs: 8_200,
					beat: 'open-templates',
					offsetMs: 0,
					selector: '#configuration-tab-templates'
				},
				{
					kind: 'click',
					atMs: 10_000,
					beat: 'open-templates',
					offsetMs: 1_600,
					selector: '#configuration-panel article:first-of-type button:first-of-type'
				},
				{
					kind: 'click',
					atMs: 12_200,
					beat: 'open-bulk',
					offsetMs: 0,
					selector: '#configuration-tab-bulk'
				},
				{
					kind: 'select',
					atMs: 13_400,
					beat: 'open-bulk',
					offsetMs: 1_050,
					selector: '#bulk-target-mode',
					value: 'selected'
				},
				{
					kind: 'select',
					atMs: 14_500,
					beat: 'open-bulk',
					offsetMs: 2_050,
					selector: '#bulk-change-mode',
					value: 'template'
				},
				{
					kind: 'focus-camera',
					atMs: 16_200,
					beat: 'preview-diff',
					offsetMs: 0,
					selector: '#configuration-panel button:has-text("Preview exact changes")',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 16_900,
					beat: 'preview-diff',
					offsetMs: 600,
					selector: '#configuration-panel button:has-text("Preview exact changes")'
				},
				{
					kind: 'focus-camera',
					atMs: 18_400,
					beat: 'apply-bulk',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 19_000,
					beat: 'apply-bulk',
					offsetMs: 550,
					selector:
						'#configuration-panel section[aria-labelledby="configuration-review-heading"] button:last-of-type'
				},
				{
					kind: 'focus-camera',
					atMs: 21_200,
					beat: 'finish-fleet',
					offsetMs: 0,
					selector: '#configuration-activation-heading',
					scale: 1.35,
					durationMs: 440
				},
				{
					kind: 'focus-camera',
					atMs: 22_400,
					beat: 'finish-fleet',
					offsetMs: 1_100,
					scale: 1,
					durationMs: 400
				}
			],
			completionSignal: { selector: '#configuration-activation-heading', state: 'visible' }
		}
	},
	previewScenarioId: 'cameras.desktop.fleet',
	storySource: 'visual-harness/stories/DemoFleetConfig.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoFleetConfigStory.svelte',
		'visual-harness/stories/DemoFleetConfig.stories.ts',
		'src/lib/components/CameraFleetRow.svelte',
		'src/lib/components/FleetConfigurationManager.svelte',
		'src/lib/components/DesktopPaperRail.svelte',
		'src/lib/camera-fleet.ts'
	]
} as const satisfies DemoScenarioDefinition;

export const configZipDemo = {
	metadata: {
		storyId: 'demos-config-zip--export-stage-and-reject',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '39R-0',
			frameId: 'ANO-0',
			scenarioId: 'settings.desktop.appearance-system-logs'
		},
		demo: {
			assetId: 'settings.desktop.config-zip',
			title: 'Export, stage, and validate a configuration ZIP',
			purpose:
				'Show Settings Backup and restore exporting a two-file checksummed configuration ZIP, gating local apply behind explicit confirmation, staging until restart, and rejecting a modified archive without touching live files.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					'[[beat:intro]] Moving KeepPeek to a new box—or saving a safety snapshot—should take one click. [[beat:export-zip]] Export ZIP packs your config and secrets into a single checksummed archive while your cameras keep recording untouched. [[beat:attach-valid]] When you restore a backup, Apply stays locked until you confirm you want to swap files on restart. [[beat:confirm-apply]] Check the box, [[beat:stage-apply]] click Apply, and KeepPeek verifies every checksum before staging the files cleanly. [[beat:restart-apply]] Only when you hit Restart does the new setup take over. [[beat:attach-tampered]] And watch what happens if someone alters a single byte inside a backup—[[beat:reject-tampered]] KeepPeek catches the checksum mismatch right away and refuses to touch your live config.'
			},
			durationMs: 21_500,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 19_800,
			captions: [
				{ atMs: 0, text: 'Export config.toml and secrets.toml without interrupting recording.' },
				{ atMs: 4_800, text: 'Apply stays gated until replacement on restart is confirmed.' },
				{ atMs: 9_600, text: 'Valid archives verify checksums and stage safely for restart.' },
				{ atMs: 15_200, text: 'Tampered archives are rejected before touching live files.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'BACKUP & RESTORE',
					headline: 'Checksummed ZIPs · Safe staged restart',
					durationMs: 3_400
				},
				{
					kind: 'click',
					atMs: 2_200,
					beat: 'export-zip',
					selector: '#backups button:has-text("Export ZIP")'
				},
				{
					kind: 'click',
					atMs: 4_800,
					beat: 'attach-valid',
					selector: '[data-demo-action="attach-valid-zip"]'
				},
				{
					kind: 'focus-camera',
					atMs: 7_400,
					beat: 'confirm-apply',
					offsetMs: 0,
					selector: '#backups',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 8_100,
					beat: 'confirm-apply',
					offsetMs: 600,
					selector: '#backups input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 9_600,
					beat: 'stage-apply',
					selector: '#backups button:has-text("Apply configuration")'
				},
				{
					kind: 'click',
					atMs: 12_800,
					beat: 'restart-apply',
					selector: '#backups button:has-text("Restart to apply")'
				},
				{
					kind: 'focus-camera',
					atMs: 14_600,
					beat: 'attach-tampered',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 15_200,
					beat: 'attach-tampered',
					offsetMs: 550,
					selector: '[data-demo-action="attach-invalid-zip"]'
				},
				{
					kind: 'click',
					atMs: 17_200,
					beat: 'reject-tampered',
					offsetMs: 0,
					selector: '#backups input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 18_400,
					beat: 'reject-tampered',
					offsetMs: 950,
					selector: '#backups button:has-text("Apply configuration")'
				}
			],
			completionSignal: { selector: '#backups [role="alert"]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.appearance-system-logs',
	storySource: 'visual-harness/stories/DemoConfigZip.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoConfigZipStory.svelte',
		'visual-harness/stories/DemoConfigZip.stories.ts',
		'src/lib/components/BackupRestoreSection.svelte',
		'src/lib/components/DesktopPaperRail.svelte',
		'src/lib/backup-http-client.ts'
	]
} as const satisfies DemoScenarioDefinition;

export const recordingMaintenanceDemo = {
	metadata: {
		storyId: 'demos-recording-maintenance--delete-and-reconcile',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '233-0',
			frameId: '23D-0',
			scenarioId: 'settings.desktop.storage-retention'
		},
		demo: {
			assetId: 'recordings.desktop.maintenance',
			title: 'Preview recording deletion and reconcile catalog drift',
			purpose:
				'Show plan-then-confirm whole-recording deletion with durable Queued to Staged to Deleted ledger states, followed by bounded catalog reconciliation and playback-index rebuild.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					'[[beat:intro]] Deleting footage should never be a blind guess. [[beat:pick-stream]] Pick your camera, stream, and UTC window, [[beat:preview-delete]] then preview the exact whole recordings that match—total bytes, bookmarks, and related exports included. [[beat:type-delete]] Nothing is removed until you type DELETE 2 explicitly [[beat:confirm-delete]] and confirm, moving the job cleanly from Queued to Staged to Deleted. [[beat:open-reconcile]] And if a power cut ever leaves your database out of sync with disk, switch to Reconciliation and inspect the catalog without changing a single media file. [[beat:filter-mismatch]] Filter straight to playback-index mismatches, [[beat:rebuild-index]] click Rebuild index, [[beat:confirm-rebuild]] and repair timeline metadata while your MP4 files stay completely untouched.'
			},
			durationMs: 24_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 22_200,
			captions: [
				{ atMs: 0, text: 'Select camera, stream, and UTC range, then preview deletion.' },
				{ atMs: 3_000, text: 'Inspect exact whole recordings and confirm with DELETE 2.' },
				{ atMs: 8_200, text: 'Track durable deletion from Queued to Staged to Deleted.' },
				{ atMs: 12_400, text: 'Inspect catalog drift against disk without touching video.' },
				{ atMs: 16_400, text: 'Filter index mismatches and rebuild playback metadata safely.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'RECORDING MAINTENANCE',
					headline: 'Previewed deletion ledger & safe index repair',
					durationMs: 3_400
				},
				{
					kind: 'select',
					atMs: 1_800,
					beat: 'pick-stream',
					selector: '[data-demo-action="select-stream"]',
					value: 'main'
				},
				{
					kind: 'click',
					atMs: 3_200,
					beat: 'preview-delete',
					selector: '[data-demo-action="preview-deletion"]'
				},
				{
					kind: 'type',
					atMs: 6_200,
					beat: 'type-delete',
					selector: '[data-demo-action="confirm-delete-input"]',
					value: 'DELETE 2',
					charDelayMs: 55
				},
				{
					kind: 'click',
					atMs: 8_200,
					beat: 'confirm-delete',
					selector: '[data-demo-action="confirm-delete"]'
				},
				{
					kind: 'click',
					atMs: 12_400,
					beat: 'open-reconcile',
					offsetMs: 0,
					selector: '[data-demo-action="tab-reconciliation"]'
				},
				{
					kind: 'click',
					atMs: 13_800,
					beat: 'open-reconcile',
					offsetMs: 1_200,
					selector: '[aria-label="Catalog reconciliation"] button:has-text("Inspect catalog")'
				},
				{
					kind: 'focus-camera',
					atMs: 15_800,
					beat: 'filter-mismatch',
					offsetMs: 0,
					selector: '[aria-label="Catalog reconciliation"] select',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'select',
					atMs: 16_500,
					beat: 'filter-mismatch',
					offsetMs: 600,
					selector: '[aria-label="Catalog reconciliation"] select',
					// Proto enum value 12 selects playback-index mismatch findings.
					value: '12'
				},
				{
					kind: 'focus-camera',
					atMs: 18_400,
					beat: 'rebuild-index',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 19_000,
					beat: 'rebuild-index',
					offsetMs: 550,
					selector: '[aria-label="Catalog reconciliation"] button:has-text("Rebuild index")'
				},
				{
					kind: 'click',
					atMs: 20_600,
					beat: 'confirm-rebuild',
					selector: 'dialog[aria-labelledby="reconcile-title"] button:has-text("Rebuild index")'
				}
			],
			completionSignal: { selector: '[data-demo-maintenance-complete="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.storage-retention',
	storySource: 'visual-harness/stories/DemoRecordingMaintenance.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoRecordingMaintenanceStory.svelte',
		'visual-harness/stories/DemoRecordingMaintenance.stories.ts',
		'src/lib/components/RecordingReconciliation.svelte',
		'src/lib/components/DesktopPaperRail.svelte',
		'src/lib/control-client-maintenance.ts'
	]
} as const satisfies DemoScenarioDefinition;

export const opsDemoScenarios: readonly DemoScenarioDefinition[] = [
	healthDiagnosisDemo,
	fleetConfigDemo,
	configZipDemo,
	recordingMaintenanceDemo
];
