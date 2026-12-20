import { DEFAULT_AZURE_SPEECH_VOICE, type DemoScenarioDefinition } from '../src/lib/storybook/demo';

export const digitalZoomDemo = {
	metadata: {
		storyId: 'demos-digital-zoom--zoom-and-pan',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: 'MX-0',
			frameId: 'N7-0',
			scenarioId: 'peek.desktop.live-wall'
		},
		demo: {
			assetId: 'viewer.desktop.digital-zoom',
			title: 'Inspect details with digital zoom and pan',
			purpose:
				'Show browser-side digital zoom from 1.0x to 4.0x, bounded pointer drag panning, 40 px keyboard arrow panning, and instant reset to 1.0x without moving physical PTZ.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Want a closer look without nudging your camera or switching streams? KeepPeek's digital zoom works right inside your browser on the video you've already decoded. [[beat:zoom-in]] Two clicks take you straight from one-x to four-x—and you can push all the way to eight-x when you need fine detail. [[beat:drag-pan]] Drag right inside the frame to pan smoothly to a plate or face without ever drifting past the edges. [[beat:nudge-keys]] Prefer the keyboard? Arrow keys nudge your view in crisp steps. [[beat:reset-zoom]] Hit Reset to snap right back to one-x—and your recordings, exports, and physical PTZ never moved an inch."
			},
			durationMs: 17_500,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 10_200,
			captions: [
				{ atMs: 0, text: 'Digital zoom magnifies local video without touching PTZ.' },
				{ atMs: 3_200, text: 'Two clicks double magnification to 4.0x (up to 8.0x).' },
				{ atMs: 7_200, text: 'Drag inside the zoomed frame to pan smoothly within bounds.' },
				{ atMs: 10_600, text: 'Use arrow keys for precise keyboard panning.' },
				{ atMs: 13_800, text: 'Reset snaps back to 1.0x with recordings and PTZ untouched.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'DIGITAL ZOOM',
					headline: 'Browser-side up to 8x · Zero PTZ movement',
					durationMs: 3_400
				},
				{
					kind: 'focus-camera',
					atMs: 2_600,
					beat: 'zoom-in',
					offsetMs: 0,
					selector: 'button[aria-label="Digital zoom in"]',
					scale: 1.35,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 3_200,
					beat: 'zoom-in',
					offsetMs: 550,
					selector: 'button[aria-label="Digital zoom in"]'
				},
				{
					kind: 'click',
					atMs: 4_800,
					beat: 'zoom-in',
					offsetMs: 1_550,
					selector: 'button[aria-label="Digital zoom in"]'
				},
				{
					kind: 'focus-camera',
					atMs: 6_500,
					beat: 'drag-pan',
					offsetMs: 0,
					scale: 1,
					durationMs: 420
				},
				{
					kind: 'pointer-drag',
					atMs: 7_200,
					beat: 'drag-pan',
					offsetMs: 550,
					selector: '[aria-label="Digital zoom viewport"]',
					deltaX: -520,
					deltaY: -220,
					durationMs: 1_800,
					holdAfterMs: 400,
					steps: 24
				},
				{
					kind: 'press',
					atMs: 10_600,
					beat: 'nudge-keys',
					offsetMs: 0,
					selector: '[aria-label="Digital zoom viewport"]',
					key: 'ArrowRight'
				},
				{
					kind: 'press',
					atMs: 11_300,
					beat: 'nudge-keys',
					offsetMs: 650,
					selector: '[aria-label="Digital zoom viewport"]',
					key: 'ArrowDown'
				},
				{
					kind: 'press',
					atMs: 12_000,
					beat: 'nudge-keys',
					offsetMs: 1_300,
					selector: '[aria-label="Digital zoom viewport"]',
					key: 'ArrowRight'
				},
				{
					kind: 'click',
					atMs: 13_800,
					beat: 'reset-zoom',
					selector: 'button[aria-label="Reset digital zoom"]'
				}
			],
			completionSignal: {
				selector: '[data-demo-digital-zoom-complete="true"]',
				state: 'visible'
			}
		}
	},
	previewScenarioId: 'peek.desktop.live-wall',
	storySource: 'visual-harness/stories/DemoDigitalZoom.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoDigitalZoomStory.svelte',
		'visual-harness/stories/DemoDigitalZoom.stories.ts',
		'src/lib/components/FocusedMediaViewport.svelte',
		'src/lib/focused-media-gestures.ts',
		'src/lib/focused-media-geometry.ts'
	]
} as const satisfies DemoScenarioDefinition;

export const keepTimelineExportDemo = {
	metadata: {
		storyId: 'demos-keep-timeline--review-and-export',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: 'C4-0',
			frameId: 'CE-0',
			scenarioId: 'keep.desktop.timeline-anatomy'
		},
		demo: {
			assetId: 'keep.desktop.timeline-export',
			title: 'Review recorded footage and export evidence in Keep',
			purpose:
				'Walk through Keep Timeline UTC scrubbing and gaps, Stories and Footage calendar, multi-camera Swimlanes, evidence MP4 export with SHA-256 verification, and bounded silent Timelapse review.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Keep puts your entire day on one honest UTC timeline—showing exactly what's recorded and where any gap occurred. [[beat:jump-event]] Click any detection marker to jump straight to that exact second. [[beat:open-stories]] Switch to Stories for quick summaries alongside a footage calendar [[beat:pick-day]] where only days with real video light up. [[beat:open-swimlanes]] Need the big picture across doors? Swimlanes lines up every camera on the same UTC clock. [[beat:open-export]] Ready to pull a clip? Open Export, [[beat:create-export]] turn on timestamp burn-in if you need it, and create an MP4 that ships with a verified SHA-256 checksum. [[beat:open-timelapse]] And to skim hours of quiet footage fast, jump to Timelapse [[beat:run-timelapse]] and generate a compact silent MP4—with every omitted gap clearly noted."
			},
			durationMs: 25_000,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 17_400,
			captions: [
				{ atMs: 0, text: 'Keep puts recorded coverage and explicit gaps on one UTC timeline.' },
				{ atMs: 2_600, text: 'Jump straight to any event marker in one click.' },
				{ atMs: 5_400, text: 'Browse Stories and pick days that have footage.' },
				{ atMs: 9_200, text: 'Compare cameras side by side on Swimlanes.' },
				{ atMs: 12_000, text: 'Export a tamper-evident MP4 with verified SHA-256.' },
				{ atMs: 19_200, text: 'Generate a compact silent Timelapse across quiet hours.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'KEEP TIMELINE',
					headline: 'Honest UTC scrubbing, SHA-256 exports & timelapse',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 2_600,
					beat: 'jump-event',
					selector: '[data-timeline-event="delivery"]'
				},
				{
					kind: 'click',
					atMs: 5_400,
					beat: 'open-stories',
					selector: '[data-demo-action="mode-stories"]'
				},
				{
					kind: 'click',
					atMs: 7_400,
					beat: 'pick-day',
					selector: '[data-calendar-date="2026-08-17"]'
				},
				{
					kind: 'click',
					atMs: 9_200,
					beat: 'open-swimlanes',
					selector: '[data-demo-action="mode-swimlanes"]'
				},
				{
					kind: 'click',
					atMs: 12_000,
					beat: 'open-export',
					selector: '[data-demo-action="mode-export"]'
				},
				{
					kind: 'focus-camera',
					atMs: 13_400,
					beat: 'create-export',
					offsetMs: 0,
					selector: '[data-keep-export]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 14_100,
					beat: 'create-export',
					offsetMs: 600,
					selector: '[data-keep-export] input[type="checkbox"]'
				},
				{
					kind: 'click',
					atMs: 15_200,
					beat: 'create-export',
					offsetMs: 1_500,
					selector: '[data-keep-export] button:has-text("Create export")'
				},
				{
					kind: 'focus-camera',
					atMs: 18_800,
					beat: 'open-timelapse',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 19_400,
					beat: 'open-timelapse',
					offsetMs: 550,
					selector: '[data-demo-action="mode-timelapse"]'
				},
				{
					kind: 'click',
					atMs: 21_400,
					beat: 'run-timelapse',
					offsetMs: 0,
					selector: '[data-timelapse-allow-partial]'
				},
				{
					kind: 'click',
					atMs: 22_400,
					beat: 'run-timelapse',
					offsetMs: 900,
					selector: '[data-timelapse-generate]'
				}
			],
			completionSignal: {
				selector: '[data-demo-keep-complete="true"]',
				state: 'visible'
			}
		}
	},
	previewScenarioId: 'keep.desktop.timeline-anatomy',
	storySource: 'visual-harness/stories/DemoKeepTimeline.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoKeepTimelineStory.svelte',
		'visual-harness/stories/DemoKeepTimeline.stories.ts',
		'src/lib/components/VerticalTimeline.svelte',
		'src/lib/components/KeepStories.svelte',
		'src/lib/components/KeepSwimlanes.svelte',
		'src/lib/components/KeepExportPanel.svelte',
		'src/lib/components/TimelapseReview.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const eventsSearchReviewDemo = {
	metadata: {
		storyId: 'demos-events-search--filter-detail-activity',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '1GP-0',
			frameId: '1GZ-0',
			scenarioId: 'events.desktop.browse'
		},
		demo: {
			assetId: 'events.desktop.search-review',
			title: 'Filter events, inspect detail evidence, and review Activity',
			purpose:
				'Show the Events grid, boolean Advanced search filtering, EventDetailDrawer canonical preview with bounding box and review/bookmark controls, and Activity summary trends, heatmap, and CSV/JSON export.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Events gathers every detection across your cameras with crisp thumbnails and exact UTC timestamps. [[beat:open-search]] Looking for something specific? Open Advanced search, [[beat:add-condition]] add a confidence filter to cut out low-signal noise, [[beat:run-search]] and run it to narrow the wall instantly. [[beat:open-detail]] Click any card to pull up the full frame and bounding box, [[beat:review-detail]] then mark it reviewed or bookmark it so it's easy to find later. [[beat:open-activity]] When you want patterns over time, switch to Activity—[[beat:export-activity]] export clean CSV reports or scan the weekday-by-hour heatmap to spot busy periods at a glance."
			},
			durationMs: 23_500,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 21_600,
			captions: [
				{ atMs: 0, text: 'Browse detections across your cameras with crisp thumbnails.' },
				{ atMs: 2_600, text: 'Compose boolean filters like confidence thresholds.' },
				{ atMs: 7_200, text: 'Run the filter to focus only on matching detections.' },
				{ atMs: 9_800, text: 'Inspect bounding boxes, mark reviewed, and bookmark evidence.' },
				{ atMs: 17_800, text: 'Scan Activity trends, heatmaps, and export CSV or JSON.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'EVENTS & ACTIVITY',
					headline: 'Boolean filters, bounding boxes & heatmaps',
					durationMs: 3_600
				},
				{
					kind: 'click',
					atMs: 2_600,
					beat: 'open-search',
					selector: '[data-demo-action="toggle-advanced-search"]'
				},
				{
					kind: 'click',
					atMs: 4_400,
					beat: 'add-condition',
					offsetMs: 0,
					selector: '[data-testid="event-expression-builder"] button:has-text("Add condition")'
				},
				{
					kind: 'select',
					atMs: 5_600,
					beat: 'add-condition',
					offsetMs: 1_000,
					selector:
						'[data-testid="event-expression-builder"] [data-expression-predicate]:nth-of-type(2) select[aria-label="Predicate field"]',
					value: 'confidence'
				},
				{
					kind: 'click',
					atMs: 7_200,
					beat: 'run-search',
					selector:
						'[data-testid="event-expression-builder"] button:has-text("Run advanced search")'
				},
				{
					kind: 'click',
					atMs: 9_800,
					beat: 'open-detail',
					selector: '[data-event-card="front-door:evt-person-porch"]'
				},
				{
					kind: 'focus-camera',
					atMs: 11_600,
					beat: 'review-detail',
					offsetMs: 0,
					selector: '[data-event-detail] button[aria-label="Mark event reviewed"]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 12_300,
					beat: 'review-detail',
					offsetMs: 600,
					selector: '[data-event-detail] button[aria-label="Mark event reviewed"]'
				},
				{
					kind: 'click',
					atMs: 13_500,
					beat: 'review-detail',
					offsetMs: 1_550,
					selector: '[data-event-detail] button[aria-label="Bookmark event"]'
				},
				{
					kind: 'focus-camera',
					atMs: 16_000,
					beat: 'open-activity',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 16_600,
					beat: 'open-activity',
					offsetMs: 550,
					selector: '[data-event-detail] button[aria-label="Close event detail"]'
				},
				{
					kind: 'click',
					atMs: 17_600,
					beat: 'open-activity',
					offsetMs: 1_300,
					selector: '[data-demo-action="tab-activity"]'
				},
				{
					kind: 'click',
					atMs: 19_400,
					beat: 'export-activity',
					offsetMs: 0,
					selector: '[data-demo-activity] button:has-text("Export CSV")'
				},
				{
					kind: 'click',
					atMs: 20_600,
					beat: 'export-activity',
					offsetMs: 1_000,
					selector: '[data-demo-action="focus-heatmap"]'
				}
			],
			completionSignal: {
				selector: '[data-demo-events-complete="true"]',
				state: 'visible'
			}
		}
	},
	previewScenarioId: 'events.desktop.browse',
	storySource: 'visual-harness/stories/DemoEventsSearch.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoEventsSearchStory.svelte',
		'visual-harness/stories/DemoEventsSearch.stories.ts',
		'src/lib/components/EventExpressionBuilder.svelte',
		'src/lib/components/EventResultCard.svelte',
		'src/lib/components/EventDetailDrawer.svelte',
		'src/lib/components/ActivitySummary.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const guestReviewDemo = {
	metadata: {
		storyId: 'demos-guest-review--policy-share-revoke',
		paper: {
			fileId: '01M0B0VBH78TMTX40GCYYQ37SG',
			tokenHash: '6020cdb8',
			boardId: '4VX-0',
			frameId: '4WA-0',
			scenarioId: 'keep.desktop.export-lifecycle'
		},
		demo: {
			assetId: 'share.desktop.guest-review',
			title: 'Configure, issue, preview, and revoke a guest review link',
			purpose:
				'Show enabling Guest sharing with a canonical HTTPS origin, creating a one-time link from a ready export, previewing the isolated /share guest page, and revoking the grant with a reason in Guest links.',
			narration: {
				provider: 'azure-speech',
				voice: DEFAULT_AZURE_SPEECH_VOICE,
				script:
					"[[beat:intro]] Need to send one clip to a neighbor or insurer without giving them a login? Guest sharing stays off until you turn it on. [[beat:enable-policy]] Enable it here, [[beat:type-origin]] set your public HTTPS origin so links resolve cleanly, [[beat:save-policy]] and save the policy. [[beat:open-export]] Now pick any finished export [[beat:open-share]] and create a guest link. [[beat:type-label]] Give it a clear label, [[beat:type-limit]] cap it to three views, [[beat:create-link]] and grab the link—its secret is revealed just once. [[beat:open-guest]] Here's what your recipient sees: a clean, isolated page playing only that clip—no sidebar, no account, and zero access to your cameras. [[beat:open-grants]] Back in Guest links, you can watch the view counter, [[beat:click-revoke]] revoke access anytime, [[beat:type-reason]] log a quick reason, [[beat:confirm-revoke]] and shut the link down immediately."
			},
			durationMs: 28_500,
			viewport: { width: 1280, height: 800 },
			posterAtMs: 18_400,
			captions: [
				{ atMs: 0, text: 'Enable Guest sharing with a public HTTPS origin.' },
				{ atMs: 7_200, text: 'Label the clip, set a 3-view limit, and reveal the link once.' },
				{ atMs: 17_200, text: 'Recipients see one isolated clip—no account or sidebar.' },
				{ atMs: 21_400, text: 'Track views and revoke the guest link anytime with a reason.' }
			],
			actions: [
				{
					kind: 'lower-third',
					atMs: 400,
					beat: 'intro',
					offsetMs: 0,
					badge: 'GUEST SHARING',
					headline: 'One-time links · Strictly isolated clip playback',
					durationMs: 3_600
				},
				{
					kind: 'focus-camera',
					atMs: 1_800,
					beat: 'enable-policy',
					offsetMs: 0,
					selector: '[data-demo-guest-policy]',
					scale: 1.35,
					durationMs: 460
				},
				{
					kind: 'click',
					atMs: 2_400,
					beat: 'enable-policy',
					offsetMs: 550,
					selector: '[data-demo-guest-policy] input[type="checkbox"]'
				},
				{
					kind: 'type',
					atMs: 3_600,
					beat: 'type-origin',
					selector: '[data-demo-guest-policy] input[placeholder="https://recorder.example"]',
					value: 'https://review.example',
					charDelayMs: 36
				},
				{
					kind: 'click',
					atMs: 5_800,
					beat: 'save-policy',
					selector: '[data-demo-guest-policy] button[type="submit"]'
				},
				{
					kind: 'focus-camera',
					atMs: 6_800,
					beat: 'open-export',
					offsetMs: 0,
					scale: 1,
					durationMs: 440
				},
				{
					kind: 'click',
					atMs: 7_400,
					beat: 'open-export',
					offsetMs: 550,
					selector: '[data-demo-action="stage-export"]'
				},
				{
					kind: 'click',
					atMs: 8_800,
					beat: 'open-share',
					selector: '[data-demo-action="open-share-dialog"]'
				},
				{
					kind: 'type',
					atMs: 10_200,
					beat: 'type-label',
					selector: 'dialog input[maxlength="128"]',
					value: 'Delivery arrival — Front Door',
					charDelayMs: 30
				},
				{
					kind: 'type',
					atMs: 12_400,
					beat: 'type-limit',
					selector: 'dialog input[placeholder="Unlimited"]:not([disabled])',
					value: '3',
					charDelayMs: 60
				},
				{
					kind: 'click',
					atMs: 13_800,
					beat: 'create-link',
					selector: 'dialog button[type="submit"]'
				},
				{
					kind: 'click',
					atMs: 16_200,
					beat: 'open-guest',
					offsetMs: 0,
					selector: 'dialog button[aria-label="Close guest sharing"]'
				},
				{
					kind: 'click',
					atMs: 17_200,
					beat: 'open-guest',
					offsetMs: 900,
					selector: '[data-demo-action="stage-guest"]'
				},
				{
					kind: 'click',
					atMs: 19_800,
					beat: 'open-grants',
					offsetMs: 0,
					selector: '[data-demo-action="guest-end-review"]'
				},
				{
					kind: 'click',
					atMs: 20_800,
					beat: 'open-grants',
					offsetMs: 900,
					selector: '[data-demo-action="stage-grants"]'
				},
				{
					kind: 'click',
					atMs: 22_400,
					beat: 'click-revoke',
					selector: '[data-demo-guest-grants] button:has-text("Revoke link")'
				},
				{
					kind: 'type',
					atMs: 23_800,
					beat: 'type-reason',
					selector: 'dialog input[maxlength="256"]',
					value: 'Review completed by recipient',
					charDelayMs: 30
				},
				{
					kind: 'click',
					atMs: 26_200,
					beat: 'confirm-revoke',
					selector: 'dialog button:has-text("Confirm revocation")'
				}
			],
			completionSignal: {
				selector: '[data-demo-guest-review-complete="true"]',
				state: 'visible'
			}
		}
	},
	previewScenarioId: 'keep.desktop.export-lifecycle',
	storySource: 'visual-harness/stories/DemoGuestReview.stories.ts',
	fixtureSources: [
		'visual-harness/stories/DemoGuestReviewStory.svelte',
		'visual-harness/stories/DemoGuestReview.stories.ts',
		'src/lib/components/GuestSharingPolicy.svelte',
		'src/lib/components/GuestShareDialog.svelte',
		'src/lib/components/GuestShareGrants.svelte'
	]
} as const satisfies DemoScenarioDefinition;

export const watchDemoScenarios: readonly DemoScenarioDefinition[] = [
	digitalZoomDemo,
	keepTimelineExportDemo,
	eventsSearchReviewDemo,
	guestReviewDemo
];
