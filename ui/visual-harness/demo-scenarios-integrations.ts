import { DEFAULT_AZURE_SPEECH_VOICE, type DemoScenarioDefinition } from '../src/lib/storybook/demo';

export const notificationsMqttDemo = {
	metadata: {
		storyId: 'demos-notifications-mqtt--rules-push-and-mqtt',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: 'cf3b1cd7',
			boardId: '2YM-0',
			frameId: '2YW-0',
			scenarioId: 'settings.desktop.notifications'
		},
		demo: {
			assetId: 'settings.desktop.notifications-mqtt',
			title: 'Configure notification rules, mobile push, and MQTT 5',
			purpose:
				'Show active notification rules with Pushover delivery and suppression history, optional Keeppeek Service mobile push signaling, and MQTT 5 forwarder health and testing.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Alerts shouldn't slow down recording, and they shouldn't spam your phone either. [[beat:open-inbox]] Every user gets their own inbox for unread alerts, [[beat:open-history]] while History logs every alert we sent or held back during a cooldown. [[beat:expand-receipt]] Open any entry to check the exact Pushover receipt and see why duplicates stayed quiet. [[beat:switch-cloud]] Want mobile push without exposing your server? [[beat:enable-push]] Turn on Keeppeek Service signaling—it sends only a tiny signed wake-up ping with zero footage or event details. [[beat:save-push]] Save your cloud settings first, [[beat:test-push]] then fire a test ping to confirm your server's connected. [[beat:switch-mqtt]] And if you run home automation, [[beat:edit-mqtt]] open the MQTT 5 broker editor [[beat:test-mqtt]] to check your broker connection and queue health live. [[beat:wrap-mqtt]] Clean alerts, zero guesswork."
			},
			durationMs: 24_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 22_400,
			captions: [
				{ atMs: 0, text: 'Rules run independently from camera ingest.' },
				{ atMs: 2_600, text: 'Review unread alerts in your personal Inbox.' },
				{ atMs: 5_200, text: 'Inspect delivered and cooldown-suppressed receipts in History.' },
				{ atMs: 10_600, text: 'Enable optional privacy-preserving mobile push signaling.' },
				{ atMs: 14_600, text: 'Send a test ping to verify connection to Keeppeek Service.' },
				{ atMs: 17_200, text: 'Verify MQTT 5 broker connection and outbox health.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'NOTIFICATIONS & MQTT',
					headline: 'Cooldowns, private push & broker health',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 2_600,
					beat: 'open-inbox',
					selector: '#notifications button[role="tab"]:has-text("Inbox")'
				},
				{
					kind: 'click',
					atMs: 5_200,
					beat: 'open-history',
					selector: '#notifications button[role="tab"]:has-text("History")'
				},
				{
					kind: 'click',
					atMs: 6_800,
					beat: 'expand-receipt',
					selector: '#notifications details:first-of-type summary'
				},
				{
					kind: 'focus-camera',
					atMs: 7_600,
					beat: 'expand-receipt',
					offsetMs: 750,
					selector: '#notifications details:first-of-type',
					scale: 1.4,
					durationMs: 460
				},
				{
					kind: 'focus-camera',
					atMs: 10_000,
					beat: 'switch-cloud',
					offsetMs: 0,
					scale: 1,
					durationMs: 420
				},
				{
					kind: 'click',
					atMs: 10_600,
					beat: 'switch-cloud',
					offsetMs: 500,
					selector: '[data-demo-action="tab-cloud"]'
				},
				{
					kind: 'click',
					atMs: 12_200,
					beat: 'enable-push',
					selector: 'label:has-text("Enable Keeppeek Service signaling") input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 13_400,
					beat: 'save-push',
					selector: 'button:has-text("Save cloud settings")'
				},
				{
					kind: 'click',
					atMs: 14_800,
					beat: 'test-push',
					selector: 'button:has-text("Send test signal")'
				},
				{
					kind: 'click',
					atMs: 17_200,
					beat: 'switch-mqtt',
					selector: '[data-demo-action="tab-mqtt"]'
				},
				{
					kind: 'click',
					atMs: 18_600,
					beat: 'edit-mqtt',
					selector: '[data-mqtt-integration] button:has-text("Edit broker")'
				},
				{
					kind: 'focus-camera',
					atMs: 19_600,
					beat: 'test-mqtt',
					offsetMs: 0,
					selector: '[data-mqtt-editor] button:has-text("Test connection")',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 20_300,
					beat: 'test-mqtt',
					offsetMs: 600,
					selector: '[data-mqtt-editor] button:has-text("Test connection")'
				},
				{
					kind: 'focus-camera',
					atMs: 22_000,
					beat: 'wrap-mqtt',
					offsetMs: 0,
					scale: 1,
					durationMs: 420
				}
			],
			completionSignal: { selector: '[data-mqtt-editor] [role="status"]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.notifications',
	storySource: 'visual-harness/stories/DemoNotificationsMqtt.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoNotificationsMqttStory.svelte',
		'visual-harness/stories/DemoNotificationsMqtt.stories.ts',
		'src/lib/components/NotificationsRuntime.svelte',
		'src/lib/components/CloudNotificationSettings.svelte',
		'src/lib/components/MqttIntegrationPanel.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const homeAssistantCardDemo = {
	metadata: {
		storyId: 'demos-home-assistant--card-and-editor',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: 'cf3b1cd7',
			boardId: '2UB-0',
			frameId: '2UL-0',
			scenarioId: 'settings.desktop.integrations'
		},
		demo: {
			assetId: 'home-assistant.desktop.card',
			title: 'Configure the direct Home Assistant Lovelace card',
			purpose:
				'Show the Home Assistant visual editor discovering sources, updating grid columns and layout live, and focusing or restoring cameras on the direct WebRTC card.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Most Home Assistant camera cards bounce video through a slow media proxy. KeepPeek's Lovelace card connects straight from your browser over WebRTC. [[beat:load-sources]] Click Load sources in the visual editor to pull in every camera you're allowed to see—without spinning up extra streams. [[beat:change-columns]] Now tweak the layout on the fly: drop to a single column [[beat:single-camera]] or flip to Single camera mode, and the live preview updates immediately. [[beat:back-to-grid]] Let's head back to a two-column grid so every entrance stays in view at once. [[beat:focus-front-door]] Need a closer look? Click any tile to pull it full width, [[beat:show-all]] then jump right back to the full grid."
			},
			durationMs: 32_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 30_200,
			captions: [
				{ atMs: 0, text: 'The Lovelace card streams direct WebRTC with no media proxy.' },
				{ atMs: 6_200, text: 'Load sources discovers permitted cameras without starting streams.' },
				{ atMs: 12_600, text: 'Switch columns and layouts with instant live preview.' },
				{ atMs: 19_200, text: 'Return to a two-column grid for side-by-side entrances.' },
				{ atMs: 24_600, text: 'Focus any camera full width, then restore the full grid.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 500,
					beat: 'intro',
					offsetMs: 0,
					badge: 'HOME ASSISTANT',
					headline: 'Direct browser WebRTC · Zero media proxy',
					durationMs: 4_000
				},
				{
					kind: 'focus-camera',
					atMs: 5_600,
					beat: 'load-sources',
					offsetMs: 0,
					selector: 'button:has-text("Load sources")',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 6_200,
					beat: 'load-sources',
					offsetMs: 600,
					selector: 'button:has-text("Load sources")'
				},
				{
					kind: 'focus-camera',
					atMs: 11_800,
					beat: 'change-columns',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'select',
					atMs: 12_600,
					beat: 'change-columns',
					offsetMs: 550,
					selector: 'label:has-text("Columns") select',
					value: '1'
				},
				{
					kind: 'click',
					atMs: 15_400,
					beat: 'single-camera',
					selector: 'label:has-text("Single camera") input[type="radio"]'
				},
				{
					kind: 'click',
					atMs: 19_200,
					beat: 'back-to-grid',
					selector: 'label:has-text("Grid") input[type="radio"]'
				},
				{
					kind: 'select',
					atMs: 21_200,
					beat: 'back-to-grid',
					offsetMs: 1_400,
					selector: 'label:has-text("Columns") select',
					value: '2'
				},
				{
					kind: 'focus-camera',
					atMs: 24_000,
					beat: 'focus-front-door',
					offsetMs: 0,
					selector: 'button[aria-label="Focus Front door"]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 24_700,
					beat: 'focus-front-door',
					offsetMs: 600,
					selector: 'button[aria-label="Focus Front door"]'
				},
				{
					kind: 'focus-camera',
					atMs: 28_000,
					beat: 'show-all',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 28_700,
					beat: 'show-all',
					offsetMs: 550,
					selector: 'button[aria-label="Show all cameras"]'
				}
			],
			completionSignal: { selector: '[data-demo-ha-complete="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.integrations',
	storySource: 'visual-harness/stories/DemoHomeAssistantCard.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoHomeAssistantCardStory.svelte',
		'visual-harness/stories/DemoHomeAssistantCard.stories.ts',
		'src/lib/home-assistant/Card.svelte',
		'src/lib/home-assistant/Editor.svelte',
		'src/lib/home-assistant/VideoTile.svelte',
		'src/lib/home-assistant/card.css'
	]
} as const satisfies DemoScenarioDefinition;

export const homeKitExportDemo = {
	metadata: {
		storyId: 'demos-homekit--export-and-pair',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: 'cf3b1cd7',
			boardId: '2UB-0',
			frameId: '2UL-0',
			scenarioId: 'settings.desktop.integrations'
		},
		demo: {
			assetId: 'integrations.desktop.homekit',
			title: 'Apple HomeKit (HAP) in 3 simple steps',
			purpose:
				'Show pure-Rust Apple HomeKit (HAP) camera export in three simple steps: enable HAP and opt in specific cameras, reveal the 60-second setup QR and 8-digit PIN, and pair directly into Apple Home for live LAN H.264/Opus streaming with zero FFmpeg.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					'[[beat:intro]] Getting your cameras into Apple Home usually means Homebridge, FFmpeg, and fragile config files. With KeepPeek, HomeKit HAP is built straight into the Rust binary—so it runs locally on Linux, macOS, and Windows in three simple steps. [[beat:open-editor]] Step one: open HomeKit settings, [[beat:enable-homekit]] turn on Apple HomeKit export, [[beat:pick-cameras]] and check only the cameras you want to share—Front Door and Driveway—so every other camera stays private. [[beat:save-homekit]] Hit Save, and KeepPeek advertises them right over local mDNS with zero video transcoding. [[beat:reveal-qr]] Step two: click Reveal Setup Code and QR on Front Door [[beat:zoom-qr]] to show a local pairing QR and eight-digit PIN that auto-hides after sixty seconds. [[beat:pair-apple-home]] Step three: open Apple Home on your iPhone or Mac, tap Add Accessory, and scan the code. [[beat:finish-homekit]] Instant live video over direct LAN SRTP—native H.264 passthrough, pure-Rust Opus audio, no cloud relay, and no FFmpeg.'
			},
			durationMs: 26_000,
			viewport: { width: 1280, height: 720 },
			posterAtMs: 23_500,
			captions: [
				{ atMs: 0, text: 'Apple HomeKit (HAP) is built straight into KeepPeek—no FFmpeg.' },
				{ atMs: 3_200, text: 'Step 1: Enable HAP export and opt in only the cameras you choose.' },
				{ atMs: 11_000, text: 'Save to advertise cameras over local mDNS with zero transcoding.' },
				{ atMs: 14_200, text: 'Step 2: Reveal the 60-second setup QR and 8-digit pairing PIN.' },
				{ atMs: 19_200, text: 'Step 3: Scan in Apple Home for direct LAN H.264 + Opus live view.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 500,
					beat: 'intro',
					offsetMs: 0,
					badge: 'HAP IN 3 SIMPLE STEPS',
					headline: 'Pure-Rust Apple HomeKit · Zero FFmpeg · Direct LAN',
					durationMs: 3_800
				},
				{
					kind: 'lower-third',
					atMs: 3_000,
					beat: 'open-editor',
					offsetMs: 0,
					badge: 'STEP 1 OF 3 · ENABLE HAP',
					headline: 'Opt in specific cameras while keeping others private',
					durationMs: 4_500
				},
				{
					kind: 'click',
					atMs: 3_400,
					beat: 'open-editor',
					offsetMs: 350,
					selector: '[data-homekit-integration] button:has-text("Edit HomeKit settings")'
				},
				{
					kind: 'scroll',
					atMs: 4_100,
					beat: 'open-editor',
					offsetMs: 850,
					selector:
						'[data-homekit-editor] label:has-text("Enable Apple HomeKit export") input[type="checkbox"]',
					behavior: 'smooth'
				},
				{
					kind: 'focus-camera',
					atMs: 5_000,
					beat: 'enable-homekit',
					offsetMs: 0,
					selector: '[data-homekit-editor] label:has-text("Enable Apple HomeKit export")',
					scale: 1.32,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 5_600,
					beat: 'enable-homekit',
					offsetMs: 550,
					selector:
						'[data-homekit-editor] label:has-text("Enable Apple HomeKit export") input[type="checkbox"]'
				},
				{
					kind: 'focus-camera',
					atMs: 6_800,
					beat: 'pick-cameras',
					offsetMs: 0,
					scale: 1,
					durationMs: 400
				},
				{
					kind: 'scroll',
					atMs: 7_300,
					beat: 'pick-cameras',
					offsetMs: 450,
					selector: '[data-homekit-editor] label:has-text("Driveway") input[type="checkbox"]',
					behavior: 'smooth'
				},
				{
					kind: 'click',
					atMs: 7_900,
					beat: 'pick-cameras',
					offsetMs: 1_000,
					selector: '[data-homekit-editor] label:has-text("Front Door") input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 8_900,
					beat: 'pick-cameras',
					offsetMs: 1_900,
					selector: '[data-homekit-editor] label:has-text("Driveway") input[type="checkbox"]'
				},
				{
					kind: 'scroll',
					atMs: 10_600,
					beat: 'save-homekit',
					offsetMs: 0,
					selector: '[data-homekit-editor] button[type="submit"]',
					behavior: 'smooth'
				},
				{
					kind: 'click',
					atMs: 11_200,
					beat: 'save-homekit',
					offsetMs: 550,
					selector: '[data-homekit-editor] button[type="submit"]'
				},
				{
					kind: 'lower-third',
					atMs: 13_800,
					beat: 'reveal-qr',
					offsetMs: 0,
					badge: 'STEP 2 OF 3 · REVEAL QR & PIN',
					headline: '60-second setup code auto-hides automatically',
					durationMs: 4_200
				},
				{
					kind: 'scroll',
					atMs: 14_200,
					beat: 'reveal-qr',
					offsetMs: 350,
					selector: '[data-homekit-camera="front-door-main"]',
					behavior: 'smooth'
				},
				{
					kind: 'click',
					atMs: 14_800,
					beat: 'reveal-qr',
					offsetMs: 850,
					selector:
						'[data-homekit-camera="front-door-main"] button:has-text("Reveal Setup Code & QR")'
				},
				{
					kind: 'focus-camera',
					atMs: 16_200,
					beat: 'zoom-qr',
					offsetMs: 0,
					selector: '[data-homekit-setup-reveal="front-door-main"]',
					scale: 1.32,
					durationMs: 460
				},
				{
					kind: 'focus-camera',
					atMs: 18_800,
					beat: 'pair-apple-home',
					offsetMs: 0,
					scale: 1,
					durationMs: 420
				},
				{
					kind: 'lower-third',
					atMs: 19_100,
					beat: 'pair-apple-home',
					offsetMs: 250,
					badge: 'STEP 3 OF 3 · SCAN IN APPLE HOME',
					headline: 'Direct LAN SRTP · H.264 passthrough + pure-Rust Opus',
					durationMs: 4_800
				},
				{
					kind: 'click',
					atMs: 19_800,
					beat: 'pair-apple-home',
					offsetMs: 850,
					selector: '[data-demo-action="simulate-apple-home-scan"]'
				},
				{
					kind: 'focus-camera',
					atMs: 21_200,
					beat: 'finish-homekit',
					offsetMs: 0,
					selector: '[data-homekit-apple-preview]',
					scale: 1.35,
					durationMs: 480
				},
				{
					kind: 'focus-camera',
					atMs: 23_200,
					beat: 'finish-homekit',
					offsetMs: 2_000,
					scale: 1,
					durationMs: 460
				}
			],
			completionSignal: { selector: '[data-demo-homekit-complete="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.integrations',
	storySource: 'visual-harness/stories/DemoHomeKit.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoHomeKitStory.svelte',
		'visual-harness/stories/DemoHomeKit.stories.ts',
		'src/lib/components/HomeKitIntegrationPanel.svelte',
		'src/lib/control-client-homekit.ts',
		'src/lib/components/DesktopPaperRail.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const mcpServerDemo = {
	metadata: {
		storyId: 'demos-mcp--human-enable-and-handoff',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: 'cf3b1cd7',
			boardId: '2UB-0',
			frameId: '2UL-0',
			scenarioId: 'settings.desktop.integrations'
		},
		demo: {
			assetId: 'integrations.desktop.mcp',
			title: 'Connect an AI assistant safely with KeepPeek MCP',
			purpose:
				'Show human-only Administrator MCP activation, the read-only health and redacted config boundary, a dry-run plan_configuration_change diff, and a loopback secret-entry handoff that keeps passwords out of AI chat.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Connecting an AI assistant to your recorder shouldn't mean handing it the keys—or pasting passwords into chat. MCP starts disabled by default, and only a human Administrator can turn it on. [[beat:enable-mcp]] Click Enable MCP access to open the live confirmation prompt, [[beat:confirm-mcp]] check the confirmation box, and it goes live right away—still locked to read-only by default. [[beat:open-plan]] Watch what an assistant can see: live server health and your config, with every password safely replaced by a secret reference. [[beat:run-dry-run]] Even when writes are off, it can run a dry-run configuration plan [[beat:inspect-diff]] so you review the exact diff and zero-restart impact before anything touches disk. [[beat:open-handoff]] Need to add a new camera password? KeepPeek creates a one-time link that only works on loopback. [[beat:type-secret]] You type the camera password locally in your own loopback browser, [[beat:save-secret]] save straight to secrets.toml, and the link burns immediately. [[beat:finish-mcp]] Your assistant gets the green light—without ever seeing a single password."
			},
			durationMs: 26_500,
			viewport: { width: 1280, height: 720 },
			posterAtMs: 24_800,
			captions: [
				{ atMs: 0, text: 'Only a human Administrator can enable MCP—read-only by default.' },
				{ atMs: 6_800, text: 'Inspect live health and redacted config with secret references.' },
				{ atMs: 11_000, text: 'Preview exact diffs via dry-run plan_configuration_change.' },
				{ atMs: 16_800, text: 'Enter passwords via loopback handoff—never in AI chat.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 500,
					beat: 'intro',
					offsetMs: 0,
					badge: 'KEEPPEEK MCP',
					headline: 'Human-gated · Dry-run diffs · Zero passwords in chat',
					durationMs: 4_200
				},
				{
					kind: 'focus-camera',
					atMs: 3_000,
					beat: 'enable-mcp',
					offsetMs: 0,
					selector: '[data-mcp-access-panel]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 3_700,
					beat: 'enable-mcp',
					offsetMs: 600,
					selector: '[data-mcp-access-panel] button:has-text("Enable MCP access")'
				},
				{
					kind: 'click',
					atMs: 5_000,
					beat: 'confirm-mcp',
					offsetMs: 0,
					selector: '[data-testid="mcp-enable-confirmation"] input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 6_000,
					beat: 'confirm-mcp',
					offsetMs: 900,
					selector: '[data-testid="mcp-enable-confirmation"] button:has-text("Confirm enable MCP")'
				},
				{
					kind: 'focus-camera',
					atMs: 8_200,
					beat: 'open-plan',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 8_800,
					beat: 'open-plan',
					offsetMs: 550,
					selector: '[data-demo-action="tab-plan"]'
				},
				{
					kind: 'click',
					atMs: 11_400,
					beat: 'run-dry-run',
					selector: '[data-demo-action="run-dry-run-plan"]'
				},
				{
					kind: 'focus-camera',
					atMs: 12_800,
					beat: 'inspect-diff',
					offsetMs: 0,
					selector: '[data-demo-mcp-plan-panel]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'focus-camera',
					atMs: 16_000,
					beat: 'open-handoff',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 16_700,
					beat: 'open-handoff',
					offsetMs: 550,
					selector: '[data-demo-action="tab-handoff"]'
				},
				{
					kind: 'focus-camera',
					atMs: 18_400,
					beat: 'type-secret',
					offsetMs: 0,
					selector: '[data-demo-secret-entry-form]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'type',
					atMs: 19_100,
					beat: 'type-secret',
					offsetMs: 600,
					selector: '[data-demo-action="secret-input"]',
					value: 'driveway-cam-94!',
					charDelayMs: 40
				},
				{
					kind: 'click',
					atMs: 21_400,
					beat: 'save-secret',
					selector: '[data-demo-action="submit-secret"]'
				},
				{
					kind: 'focus-camera',
					atMs: 23_800,
					beat: 'finish-mcp',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				}
			],
			completionSignal: { selector: '[data-demo-mcp-complete="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.integrations',
	storySource: 'visual-harness/stories/DemoMcp.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoMcpStory.svelte',
		'visual-harness/stories/DemoMcp.stories.ts',
		'src/lib/components/McpAccessPanel.svelte',
		'src/lib/control-client-mcp-access.ts',
		'src/lib/components/DesktopPaperRail.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const logsDiagnosticsDemo = {
	metadata: {
		storyId: 'demos-logs-diagnostics--appearance-logs-and-bug-report',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: 'cf3b1cd7',
			boardId: '39R-0',
			frameId: '3A1-0',
			scenarioId: 'settings.desktop.appearance-system-logs'
		},
		demo: {
			assetId: 'settings.desktop.logs-diagnostics',
			title: 'Inspect appearance, live logs, diagnostics, and bug reports',
			purpose:
				'Show theme switching and runtime details, live log filtering and pausing, scrubbed diagnostics export, and the in-app bug reporting review workflow.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					'[[beat:intro]] When something looks off, you want answers fast—without digging through raw server files. [[beat:try-light]] First, switch between light and dark themes right in your browser, [[beat:back-dark]] while checking live server version and uptime. [[beat:open-logs]] Jump into Logs to watch the live stream. [[beat:filter-logs]] Hide noisy info lines, type rtsp to narrow right down to camera traffic, [[beat:pause-tail]] and pause the tail so you can read a warning cleanly. [[beat:download-bundle]] Need to share details? One click builds a scrubbed diagnostics bundle with secrets stripped out. [[beat:report-bug]] Or hit Report a bug, [[beat:collect-logs]] capture logs while you reproduce the issue, [[beat:stop-capture]] then hit Stop. [[beat:fill-report]] Add a clear title, describe what went wrong, and include the steps you took—KeepPeek scrubs private addresses and tokens automatically. [[beat:review-report]] Then click Review submission to double-check every redacted line before anything leaves your machine.'
			},
			durationMs: 26_500,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 11_400,
			captions: [
				{ atMs: 0, text: 'Switch themes and inspect live server version and uptime.' },
				{ atMs: 5_200, text: 'Filter live logs by level and target, then pause the tail.' },
				{ atMs: 11_400, text: 'Download a scrubbed diagnostics bundle in one click.' },
				{ atMs: 13_000, text: 'Capture logs during a bug report without leaving the app.' },
				{ atMs: 23_800, text: 'Review redacted issue text and counts before sharing.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 500,
					beat: 'intro',
					offsetMs: 0,
					badge: 'LOGS & DIAGNOSTICS',
					headline: 'Live filtering · Automatic secret scrubbing',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 2_000,
					beat: 'try-light',
					selector: '[role="group"][aria-label="Theme preference"] button:has-text("Light")'
				},
				{
					kind: 'click',
					atMs: 3_600,
					beat: 'back-dark',
					selector: '[role="group"][aria-label="Theme preference"] button:has-text("Dark")'
				},
				{
					kind: 'click',
					atMs: 5_200,
					beat: 'open-logs',
					selector: '[data-demo-action="view-logs"]'
				},
				{
					kind: 'focus-camera',
					atMs: 6_200,
					beat: 'filter-logs',
					offsetMs: 0,
					selector: '#log-target-filter',
					scale: 1.4,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 6_800,
					beat: 'filter-logs',
					offsetMs: 600,
					selector: 'fieldset label:has-text("Info") input[type="checkbox"]'
				},
				{
					kind: 'type',
					atMs: 7_800,
					beat: 'filter-logs',
					offsetMs: 1_500,
					selector: '#log-target-filter',
					value: 'rtsp',
					charDelayMs: 65
				},
				{
					kind: 'focus-camera',
					atMs: 9_400,
					beat: 'pause-tail',
					offsetMs: 0,
					scale: 1,
					durationMs: 420
				},
				{
					kind: 'click',
					atMs: 10_000,
					beat: 'pause-tail',
					offsetMs: 550,
					selector: 'button[aria-label="Pause"]'
				},
				{
					kind: 'click',
					atMs: 11_400,
					beat: 'download-bundle',
					selector: '[data-demo-action="download-diagnostics"]'
				},
				{
					kind: 'click',
					atMs: 13_000,
					beat: 'report-bug',
					selector: 'button:has-text("Report a bug")'
				},
				{
					kind: 'click',
					atMs: 15_000,
					beat: 'collect-logs',
					selector: 'dialog[open] button:has-text("Collect logs only")'
				},
				{
					kind: 'click',
					atMs: 16_600,
					beat: 'stop-capture',
					selector: 'aside[aria-label="Bug report in progress"] button:has-text("Stop")'
				},
				{
					kind: 'type',
					atMs: 17_800,
					beat: 'fill-report',
					offsetMs: 0,
					selector: 'dialog[open] label:has-text("Issue title") input',
					value: 'Porch RTSP gap on 192.0.2.44',
					charDelayMs: 32
				},
				{
					kind: 'fill',
					atMs: 20_000,
					beat: 'fill-report',
					offsetMs: 2_000,
					selector: 'dialog[open] label:has-text("Problem description") textarea',
					value: 'RTP sequence gap observed on porch-cam during reconnect.'
				},
				{
					kind: 'fill',
					atMs: 20_700,
					beat: 'fill-report',
					offsetMs: 2_600,
					selector: 'dialog[open] label:has-text("Steps to reproduce") textarea',
					value: 'Open Logs, filter target to rtsp, and pause tail.'
				},
				{
					kind: 'fill',
					atMs: 21_400,
					beat: 'fill-report',
					offsetMs: 3_200,
					selector: 'dialog[open] label:has-text("Expected behavior") textarea',
					value: 'Continuous RTP packets without sequence gaps.'
				},
				{
					kind: 'fill',
					atMs: 22_100,
					beat: 'fill-report',
					offsetMs: 3_800,
					selector: 'dialog[open] label:has-text("Actual behavior") textarea',
					value: 'WARN porch rtp gap 41022..41029 logged.'
				},
				{
					kind: 'click',
					atMs: 23_400,
					beat: 'review-report',
					selector: 'dialog[open] button:has-text("Review submission")'
				}
			],
			completionSignal: { selector: 'dialog[open] [data-confirm-report]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.appearance-system-logs',
	storySource: 'visual-harness/stories/DemoLogsDiagnostics.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoLogsDiagnosticsStory.svelte',
		'visual-harness/stories/DemoLogsDiagnostics.stories.ts',
		'src/lib/components/AppearanceSystemSection.svelte',
		'src/lib/components/logging/LogViewer.svelte',
		'src/lib/components/ReportBugWorkflow.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const agentMcpSetupDemo = {
	metadata: {
		storyId: 'demos-agent-mcp-setup--setup-with-agent-and-mcp',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: 'cf3b1cd7',
			boardId: '2UB-0',
			frameId: '2UL-0',
			scenarioId: 'settings.desktop.integrations'
		},
		demo: {
			assetId: 'integrations.desktop.agent-mcp-setup',
			title: 'Set up KeepPeek with an AI agent and MCP',
			purpose:
				'Show setting up KeepPeek end to end using an AI assistant (Claude, Codex, Cursor, or Gemini) over KeepPeek MCP: exporting the bundled skill, connecting the local stdio bridge, discovering and catalog-matching a camera, entering credentials over single-use loopback secret handoff with zero passwords in chat, approving the redacted config diff, and verifying live recording.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Want an AI assistant like Claude, Codex, Cursor, or Gemini to set up KeepPeek for you—without ever pasting a camera password into chat? [[beat:connect-mcp]] Step one: export KeepPeek's built-in MCP skill, add the four-line local stdio bridge, and connect your agent. [[beat:type-prompt]] Step two: just tell your assistant what you want—find my Reolink camera on 192.0.2.50, set up event-boost recording, and verify live video. [[beat:send-prompt]] Watch it discover the camera, match the built-in catalog, and notice the camera password isn't stored yet. Instead of asking you in chat, it opens a one-time loopback link straight to KeepPeek. [[beat:type-secret]] Step three: type the password locally in your browser [[beat:save-secret]] and save it to secrets.toml. The link burns immediately—zero secret bytes ever touch the model—and KeepPeek probes both H.264 streams using secret references. [[beat:review-diff]] Step four: review the redacted config diff showing secret references and live stream proof, [[beat:approve-plan]] then click Approve. [[beat:live-payoff]] Your camera goes live and starts recording immediately—set up end to end by your agent, with your credentials staying completely yours."
			},
			durationMs: 31_000,
			viewport: { width: 1280, height: 720 },
			posterAtMs: 28_600,
			captions: [
				{ atMs: 0, text: 'Set up KeepPeek with Claude, Codex, Cursor, or Gemini via MCP.' },
				{ atMs: 3_200, text: 'Step 1: Export the bundled skill and connect keeppeek mcp.' },
				{ atMs: 8_200, text: 'Step 2: Prompt your agent to discover and match your camera.' },
				{ atMs: 14_800, text: 'Step 3: Enter passwords locally on loopback—zero bytes in chat.' },
				{ atMs: 21_600, text: 'Step 4: Approve the redacted diff and verify live recording.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 500,
					beat: 'intro',
					offsetMs: 0,
					badge: 'AGENT + MCP SETUP',
					headline: 'Claude · Codex · Cursor · Gemini · Zero passwords in chat',
					durationMs: 3_800
				},
				{
					kind: 'lower-third',
					atMs: 3_200,
					beat: 'connect-mcp',
					offsetMs: 0,
					badge: 'STEP 1 OF 4 · CONNECT MCP',
					headline: 'Export bundled skill + local keeppeek mcp stdio bridge',
					durationMs: 4_000
				},
				{
					kind: 'click',
					atMs: 4_800,
					beat: 'connect-mcp',
					offsetMs: 1_500,
					selector: '[data-demo-action="connect-mcp-agent"]'
				},
				{
					kind: 'lower-third',
					atMs: 8_200,
					beat: 'type-prompt',
					offsetMs: 0,
					badge: 'STEP 2 OF 4 · DISCOVER & MATCH',
					headline: 'discover_cameras + search_camera_catalog + list_secret_keys',
					durationMs: 4_800
				},
				{
					kind: 'type',
					atMs: 8_800,
					beat: 'type-prompt',
					offsetMs: 550,
					selector: '[data-demo-action="agent-prompt-input"]',
					value: 'Set up my Reolink camera on 192.0.2.50 with event-boost recording.',
					charDelayMs: 34
				},
				{
					kind: 'click',
					atMs: 12_200,
					beat: 'send-prompt',
					offsetMs: 0,
					selector: '[data-demo-action="send-agent-prompt"]'
				},
				{
					kind: 'lower-third',
					atMs: 14_800,
					beat: 'type-secret',
					offsetMs: 0,
					badge: 'STEP 3 OF 4 · LOOPBACK SECRET HANDOFF',
					headline: 'Single-use 127.0.0.1 link · 0 secret bytes in AI chat',
					durationMs: 4_600
				},
				{
					kind: 'focus-camera',
					atMs: 15_200,
					beat: 'type-secret',
					offsetMs: 350,
					selector: '[data-agent-secret-form]',
					scale: 1.32,
					durationMs: 460
				},
				{
					kind: 'type',
					atMs: 16_000,
					beat: 'type-secret',
					offsetMs: 1_100,
					selector: '[data-demo-action="agent-secret-input"]',
					value: 'reolink-front-94!',
					charDelayMs: 40
				},
				{
					kind: 'click',
					atMs: 18_200,
					beat: 'save-secret',
					offsetMs: 0,
					selector: '[data-demo-action="agent-save-secret"]'
				},
				{
					kind: 'focus-camera',
					atMs: 21_200,
					beat: 'review-diff',
					offsetMs: 0,
					selector: '[data-agent-diff-panel]',
					scale: 1.3,
					durationMs: 460
				},
				{
					kind: 'lower-third',
					atMs: 21_600,
					beat: 'review-diff',
					offsetMs: 350,
					badge: 'STEP 4 OF 4 · APPROVE & GO LIVE',
					headline: 'Verified H.264 keyframes + {secret:...} redacted diff',
					durationMs: 4_800
				},
				{
					kind: 'click',
					atMs: 24_600,
					beat: 'approve-plan',
					offsetMs: 0,
					selector: '[data-demo-action="agent-approve-apply"]'
				},
				{
					kind: 'focus-camera',
					atMs: 26_600,
					beat: 'live-payoff',
					offsetMs: 0,
					selector: '[data-agent-live-card]',
					scale: 1.3,
					durationMs: 480
				},
				{
					kind: 'focus-camera',
					atMs: 28_400,
					beat: 'live-payoff',
					offsetMs: 1_800,
					scale: 1,
					durationMs: 460
				}
			],
			completionSignal: { selector: '[data-demo-agent-setup-complete="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.integrations',
	storySource: 'visual-harness/stories/DemoAgentMcpSetup.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoAgentMcpSetupStory.svelte',
		'visual-harness/stories/DemoAgentMcpSetup.stories.ts',
		'visual-harness/demo-media.ts',
		'src/lib/components/DesktopPaperRail.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const integrationsDemoScenarios: readonly DemoScenarioDefinition[] = [
	notificationsMqttDemo,
	homeAssistantCardDemo,
	homeKitExportDemo,
	mcpServerDemo,
	agentMcpSetupDemo,
	logsDiagnosticsDemo
];
