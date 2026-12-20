import { DEFAULT_AZURE_SPEECH_VOICE, type DemoScenarioDefinition } from '../src/lib/storybook/demo';

export const firstRunDemo = {
	metadata: {
		storyId: 'demos-first-run--guided-setup',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '3CX-0',
			frameId: '3D7-0',
			scenarioId: 'setup.desktop.first-run'
		},
		demo: {
			assetId: 'setup.desktop.first-run',
			title: 'Complete first-run setup',
			purpose:
				'Verify local recording storage, review browser time zone notice, claim the one-time initial Administrator key, and enter the empty-fleet state.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Before KeepPeek records a single frame, first-run setup proves your disk is writable and checks your local time zone. [[beat:verify-storage]] Run the storage write probe to make sure your recording drive is ready to go. [[beat:claim-key]] Planning to log in remotely? Reveal your one-time Administrator key right here and stash it in your password manager—it's only shown once. [[beat:hide-key]] Once you've saved it, hide it permanently [[beat:continue-setup]] and step straight into your clean workspace, ready to discover or add your first camera."
			},
			durationMs: 17_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 14_800,
			captions: [
				{
					atMs: 0,
					text: 'First-run setup proves local storage is writable before recording starts.'
				},
				{ atMs: 2_600, text: 'Run the storage write probe to verify your recording path.' },
				{ atMs: 6_200, text: 'Reveal and save the one-time initial Administrator key.' },
				{ atMs: 10_400, text: 'Hide the key permanently once stored safely.' },
				{ atMs: 12_800, text: 'Enter the clean workspace to add your first camera.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'FIRST-RUN SETUP',
					headline: 'Verified disk write proof & one-time admin key',
					durationMs: 3_400
				},
				{
					kind: 'click',
					atMs: 2_600,
					beat: 'verify-storage',
					selector: 'button:has-text("Verify storage again")'
				},
				{
					kind: 'focus-camera',
					atMs: 5_600,
					beat: 'claim-key',
					offsetMs: 0,
					selector: 'button:has-text("Retrieve initial key")',
					scale: 1.4,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 6_200,
					beat: 'claim-key',
					offsetMs: 600,
					selector: 'button:has-text("Retrieve initial key")'
				},
				{
					kind: 'click',
					atMs: 10_400,
					beat: 'hide-key',
					selector: 'button:has-text("Hide permanently")'
				},
				{
					kind: 'focus-camera',
					atMs: 12_000,
					beat: 'continue-setup',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 12_700,
					beat: 'continue-setup',
					offsetMs: 550,
					selector: 'button:has-text("Continue to camera setup")'
				}
			],
			completionSignal: { selector: '[data-demo-first-run-ready="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'setup.desktop.first-run',
	storySource: 'visual-harness/stories/DemoFirstRun.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoFirstRunStory.svelte',
		'visual-harness/stories/DemoFirstRun.stories.ts',
		'src/lib/components/FirstRunSetupPanel.svelte',
		'src/lib/components/FirstRunEmptyStates.svelte',
		'src/lib/components/InitialAccessKeyClaim.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const accessControlDemo = {
	metadata: {
		storyId: 'demos-access--credentials-and-grants',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '2O3-0',
			frameId: '2OD-0',
			scenarioId: 'settings.desktop.access'
		},
		demo: {
			assetId: 'settings.desktop.access',
			title: 'Manage credentials, camera grants, and sessions',
			purpose:
				'Create a named User credential, scope its group and camera grants in User access, and revoke an active remote session.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Not every viewer needs admin keys—or access to every camera. [[beat:new-cred]] Create a dedicated credential for each person or wall screen. [[beat:type-name]] Let's set up Night Guard [[beat:type-desc]] with a clear note for the overnight gate viewer, [[beat:pick-role]] assign the User role, and generate a one-time access key. [[beat:open-grants]] Next, open User access to decide exactly what Night Guard can see. [[beat:scope-cameras]] Switch from all cameras to just the outdoor group and Back Door—so indoor feeds stay completely off limits. [[beat:save-grants]] Save those grants, and the server enforces them right away. [[beat:revoke-session]] And if a tablet ever goes missing, one click revokes its live session and drops its WebRTC stream on the spot. [[beat:finish-access]] Least-privilege access, enforced on the server."
			},
			durationMs: 25_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 23_400,
			captions: [
				{ atMs: 0, text: 'Keep local admin trust separate from named remote credentials.' },
				{ atMs: 1_800, text: 'Create a named User credential with a one-time access key.' },
				{ atMs: 11_000, text: 'Scope Night Guard to selected groups and individual cameras.' },
				{
					atMs: 17_400,
					text: 'Save grants to enforce updated server-side permissions immediately.'
				},
				{ atMs: 20_300, text: 'Revoke any live session in one click to drop its connection.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'ACCESS CONTROL',
					headline: 'Named keys, per-camera grants & live revocation',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 1_800,
					beat: 'new-cred',
					selector: '[data-new-access-credential]'
				},
				{
					kind: 'focus-camera',
					atMs: 2_800,
					beat: 'type-name',
					offsetMs: 0,
					selector: 'label:has-text("Name") input',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'type',
					atMs: 3_400,
					beat: 'type-name',
					offsetMs: 550,
					selector: 'label:has-text("Name") input',
					value: 'Night Guard',
					charDelayMs: 42
				},
				{
					kind: 'type',
					atMs: 5_400,
					beat: 'type-desc',
					selector: 'label:has-text("Description") input',
					value: 'Overnight gate viewer',
					charDelayMs: 36
				},
				{
					kind: 'select',
					atMs: 7_400,
					beat: 'pick-role',
					offsetMs: 0,
					selector: 'label:has-text("Role") select',
					value: 'user'
				},
				{
					kind: 'click',
					atMs: 8_400,
					beat: 'pick-role',
					offsetMs: 900,
					selector: 'form button[type="submit"]'
				},
				{
					kind: 'focus-camera',
					atMs: 10_400,
					beat: 'open-grants',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 11_000,
					beat: 'open-grants',
					offsetMs: 550,
					selector: 'button[aria-label="User access for Night Guard"]'
				},
				{
					kind: 'click',
					atMs: 12_800,
					beat: 'scope-cameras',
					offsetMs: 0,
					selector: 'dialog[data-user-access-paper] label:has-text("Selected groups and cameras")'
				},
				{
					kind: 'click',
					atMs: 14_000,
					beat: 'scope-cameras',
					offsetMs: 950,
					selector: 'dialog[data-user-access-paper] input[type="checkbox"][aria-label="outdoor"]'
				},
				{
					kind: 'click',
					atMs: 15_200,
					beat: 'scope-cameras',
					offsetMs: 1_900,
					selector: 'dialog[data-user-access-paper] input[type="checkbox"][aria-label="Back Door"]'
				},
				{
					kind: 'click',
					atMs: 17_400,
					beat: 'save-grants',
					selector: 'dialog[data-user-access-paper] button:has-text("Save access")'
				},
				{
					kind: 'focus-camera',
					atMs: 19_600,
					beat: 'revoke-session',
					offsetMs: 0,
					selector:
						'section[aria-labelledby="sessions-heading"] div.flex:has-text("Front Desk Tablet") button[title="Revoke session"]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 20_300,
					beat: 'revoke-session',
					offsetMs: 600,
					selector:
						'section[aria-labelledby="sessions-heading"] div.flex:has-text("Front Desk Tablet") button[title="Revoke session"]'
				},
				{
					kind: 'focus-camera',
					atMs: 22_800,
					beat: 'finish-access',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				}
			],
			completionSignal: { selector: '[data-demo-access-complete="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'settings.desktop.access',
	storySource: 'visual-harness/stories/DemoAccess.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoAccessStory.svelte',
		'visual-harness/stories/DemoAccess.stories.ts',
		'src/lib/components/AccessRuntime.svelte',
		'src/lib/components/CameraAccessDialog.svelte',
		'src/lib/components/DesktopPaperRail.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const cameraControlsDemo = {
	metadata: {
		storyId: 'demos-camera-controls--ptz-and-talk',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: 'TS-0',
			frameId: 'U2-0',
			scenarioId: 'camera.desktop.details-ptz'
		},
		demo: {
			assetId: 'camera.desktop.details-ptz',
			title: 'Operate PTZ, motion detection, and Talk',
			purpose:
				'Steer continuous PTZ with explicit stop, recall a camera preset, toggle hardware motion detection with read-back, and show Administrator browser Talk.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] The camera page puts live video, stream stats, and real hardware controls in one clean workspace. [[beat:hold-ptz]] Hold a direction to steer PTZ smoothly, [[beat:stop-ptz]] and hit Stop PTZ whenever you want an explicit halt—so the camera never drifts. [[beat:recall-preset]] Want a favorite angle fast? Tap a saved preset like Driveway gate and the lens snaps straight there. [[beat:toggle-motion]] Flip on-camera motion detection, and KeepPeek doesn't just assume it worked—it reads the setting back from the hardware to prove it stuck. [[beat:start-talk]] And when a camera has a verified speaker, Administrators can open two-way Talk right from the browser. [[beat:finish-controls]] Direct hardware control, backed by live confirmation."
			},
			durationMs: 30_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 28_200,
			captions: [
				{ atMs: 0, text: 'Inspect live preview, stream profiles, and hardware controls together.' },
				{ atMs: 6_000, text: 'Hold directional PTZ controls and trigger an explicit stop.' },
				{ atMs: 12_500, text: 'Recall saved preset Driveway gate in one click.' },
				{ atMs: 18_200, text: 'Toggle hardware motion detection with verified read-back.' },
				{ atMs: 24_200, text: 'Start Administrator browser Talk on a verified speaker.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 500,
					beat: 'intro',
					offsetMs: 0,
					badge: 'CAMERA CONTROLS',
					headline: 'Continuous PTZ, presets, verified motion & Talk',
					durationMs: 3_800
				},
				{
					kind: 'focus-camera',
					atMs: 5_200,
					beat: 'hold-ptz',
					offsetMs: 0,
					selector: '[data-camera-ptz-control="desktop"]',
					scale: 1.4,
					durationMs: 460
				},
				{
					kind: 'pointer-drag',
					atMs: 6_000,
					beat: 'hold-ptz',
					offsetMs: 600,
					selector: '[data-camera-ptz-control="desktop"] button[aria-label="Pan right"]',
					deltaX: 0,
					deltaY: 0,
					durationMs: 900,
					steps: 6
				},
				{
					kind: 'click',
					atMs: 8_800,
					beat: 'stop-ptz',
					selector: '[data-camera-ptz-control="desktop"] button[aria-label="Stop PTZ"]'
				},
				{
					kind: 'click',
					atMs: 12_500,
					beat: 'recall-preset',
					selector: '[data-camera-ptz-control="desktop"] button:has-text("Driveway gate")'
				},
				{
					kind: 'focus-camera',
					atMs: 17_400,
					beat: 'toggle-motion',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 18_200,
					beat: 'toggle-motion',
					offsetMs: 550,
					selector: 'input[type="checkbox"][role="switch"][aria-label="Motion detection enabled"]'
				},
				{
					kind: 'focus-camera',
					atMs: 23_400,
					beat: 'start-talk',
					offsetMs: 0,
					selector: '[data-demo-action="toggle-talkback"]',
					scale: 1.4,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 24_200,
					beat: 'start-talk',
					offsetMs: 600,
					selector: '[data-demo-action="toggle-talkback"]'
				},
				{
					kind: 'focus-camera',
					atMs: 27_400,
					beat: 'finish-controls',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				}
			],
			completionSignal: {
				selector: '[data-demo-camera-controls-complete="true"]',
				state: 'visible'
			}
		}
	},
	previewScenarioId: 'camera.desktop.details-ptz',
	storySource: 'visual-harness/stories/DemoCameraControls.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoCameraControlsStory.svelte',
		'visual-harness/stories/DemoCameraControls.stories.ts',
		'src/lib/components/CameraOverview.svelte',
		'src/lib/components/CameraPtzControl.svelte',
		'src/lib/components/DesktopPaperRail.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const liveWallEditorDemo = {
	metadata: {
		storyId: 'demos-live-wall--layout-editor',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '15P-0',
			frameId: '15Z-0',
			scenarioId: 'peek.desktop.layout-editor'
		},
		demo: {
			assetId: 'peek.desktop.layout-editor',
			title: 'Edit dashboard layouts, wall display, and audience scope',
			purpose:
				'Arrange a 12-column live dashboard, tune per-dashboard Wall display settings, and scope who can view the saved dashboard.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Build a live wall that fits your screen, not a rigid grid. [[beat:pick-preset]] Pick a preset like one-plus-five on the twelve-column snap grid, [[beat:pin-camera]] pin your main entrance so it never shifts, [[beat:add-yard]] drop in Yard PTZ, [[beat:save-layout]] and click Done to jump straight back to live video. [[beat:open-display]] Want a tighter look? Open Wall display settings. [[beat:tune-wall]] Switch to hairline gaps, crop tiles to fill the frame cleanly, and cap concurrent browser streams to six so low-power wall monitors stay smooth. [[beat:save-display]] Save those wall settings and close the menu. [[beat:open-audience]] Finally, choose who sees this dashboard—[[beat:scope-audience]] switch from everyone to Night Guard while each person's camera permissions stay enforced on the server."
			},
			durationMs: 24_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 22_400,
			captions: [
				{ atMs: 0, text: 'Arrange cameras on a 12-column snap grid with presets.' },
				{ atMs: 2_000, text: 'Apply 1+5, pin Front Door, add Yard PTZ, and save.' },
				{ atMs: 9_800, text: 'Tune Hairline gaps, Cover fit, and browser stream limits.' },
				{ atMs: 17_600, text: 'Scope who can view the saved dashboard.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'CUSTOM DASHBOARDS',
					headline: '12-column layouts, wall tuning & audience scope',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 2_000,
					beat: 'pick-preset',
					selector: '[aria-label="Layout presets"] button:has-text("1+5")'
				},
				{
					kind: 'click',
					atMs: 4_000,
					beat: 'pin-camera',
					selector: 'button:has-text("Front Door can be promoted")'
				},
				{
					kind: 'click',
					atMs: 6_000,
					beat: 'add-yard',
					selector: 'button[aria-label="Add Yard PTZ to layout"]'
				},
				{
					kind: 'click',
					atMs: 8_000,
					beat: 'save-layout',
					selector: '[data-peek-layout-editor] header button:has-text("Done")'
				},
				{
					kind: 'click',
					atMs: 9_800,
					beat: 'open-display',
					selector: 'button[aria-label="Wall display settings"]'
				},
				{
					kind: 'focus-camera',
					atMs: 11_000,
					beat: 'tune-wall',
					offsetMs: 0,
					selector: 'div[aria-label="Wall display settings"]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 11_700,
					beat: 'tune-wall',
					offsetMs: 600,
					selector: 'div[aria-label="Wall display settings"] label:has-text("Hairline")'
				},
				{
					kind: 'click',
					atMs: 12_700,
					beat: 'tune-wall',
					offsetMs: 1_500,
					selector: 'div[aria-label="Wall display settings"] label:has-text("Cover (cropped)")'
				},
				{
					kind: 'type',
					atMs: 13_700,
					beat: 'tune-wall',
					offsetMs: 2_400,
					selector:
						'div[aria-label="Wall display settings"] label:has-text("Stream limit") input[type="number"]',
					value: '6',
					charDelayMs: 60
				},
				{
					kind: 'click',
					atMs: 15_400,
					beat: 'save-display',
					offsetMs: 0,
					selector: 'button[aria-label="Save display settings"]'
				},
				{
					kind: 'press',
					atMs: 16_200,
					beat: 'save-display',
					offsetMs: 750,
					key: 'Escape'
				},
				{
					kind: 'focus-camera',
					atMs: 17_000,
					beat: 'open-audience',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 17_600,
					beat: 'open-audience',
					offsetMs: 550,
					selector: '[data-demo-action="open-dashboard-access"]'
				},
				{
					kind: 'click',
					atMs: 19_000,
					beat: 'scope-audience',
					offsetMs: 0,
					selector:
						'dialog[aria-labelledby="peek-dashboard-access-title"] label:has-text("Everyone with KeepPeek access") input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 20_000,
					beat: 'scope-audience',
					offsetMs: 900,
					selector:
						'dialog[aria-labelledby="peek-dashboard-access-title"] label:has-text("Night Guard") input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 21_000,
					beat: 'scope-audience',
					offsetMs: 1_800,
					selector:
						'dialog[aria-labelledby="peek-dashboard-access-title"] button:has-text("Save access")'
				}
			],
			completionSignal: { selector: '[data-demo-live-wall-complete="true"]', state: 'visible' }
		}
	},
	previewScenarioId: 'peek.desktop.layout-editor',
	storySource: 'visual-harness/stories/DemoLiveWallEditor.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoLiveWallEditorStory.svelte',
		'visual-harness/stories/DemoLiveWallEditor.stories.ts',
		'src/lib/components/PeekLayoutEditor.svelte',
		'src/lib/components/PeekWallSettings.svelte',
		'src/lib/components/PeekDashboardAccessDialog.svelte',
		'src/lib/components/PeekDashboardAudiencePicker.svelte',
		'src/lib/components/DesktopPaperRail.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const onboardingDemoScenarios: readonly DemoScenarioDefinition[] = [
	firstRunDemo,
	accessControlDemo,
	cameraControlsDemo,
	liveWallEditorDemo
];
