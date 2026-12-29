export type ServerCapabilityContract = {
	delivery: 'ships' | 'required-mvp' | 'target';
	serverOwns: string;
	unlocks: string;
	whenMissing: string;
	failureGuarantee: string;
};

export const serverCapabilityCatalog = {
	'keeppeek.live-audio-timing.v1': {
		delivery: 'ships',
		serverOwns: 'Per-profile signed live offsets, bounded delay queues and listener-local preview',
		unlocks: 'Live audio timing in Camera settings and Live diagnostics',
		whenMissing: 'Live calibration controls are hidden',
		failureGuarantee: 'Rejected previews leave saved settings intact'
	},
	'keeppeek.recorded-audio.v1': {
		delivery: 'ships',
		serverOwns:
			'Bounded recorded audio correction, viewer previews, timing evidence and captured export settings',
		unlocks: 'Recorded audio timing and explicit unadjusted preview recovery',
		whenMissing:
			'Initial correction failures cannot offer an unadjusted preview that an older server may ignore',
		failureGuarantee:
			'Unaccepted previews preserve saved settings and report the failure without rewriting recordings'
	},
	'keeppeek.local-archive.v1': {
		delivery: 'ships',
		serverOwns:
			'Verified local archive replicas, bounded durable jobs, explicit primary eviction and restore',
		unlocks: 'Administrator local archive settings, destination tests, copy jobs and recovery',
		whenMissing: 'Local archive controls remain hidden',
		failureGuarantee:
			'Unverified replicas cannot retire primary media; failed jobs remain visible and retryable'
	},
	'keeppeek.local-archive-retention.v1': {
		delivery: 'ships',
		serverOwns: 'Verified archive age, primary-copy checks and confirmed deletion receipts',
		unlocks: 'Administrator archive retention and per-batch deletion previews',
		whenMissing: 'Hide archive retention and deletion controls',
		failureGuarantee: 'A changed or unavailable primary blocks archive deletion'
	},
	'keeppeek.recording.pre-roll.v1': {
		delivery: 'ships',
		serverOwns:
			'GOP-aligned event history, bounded memory, event-only admission, and replay diagnostics',
		unlocks: 'Event-only recording, pre-recording durations and memory limits',
		whenMissing:
			'Pre-recording controls remain hidden and existing recording settings remain editable',
		failureGuarantee:
			'Memory pressure shortens history with explicit reasons; privacy clears buffered media'
	},
	'keeppeek.recording-maintenance.v1': {
		delivery: 'required-mvp',
		serverOwns:
			'Bounded recording previews, confirmation, durable per-object deletion, cancellation, and recovery',
		unlocks: 'Administrator recording maintenance',
		whenMissing:
			'Recording maintenance stays unavailable; playback and existing recordings remain unchanged',
		failureGuarantee:
			'Stale previews are rejected and partial outcomes remain visible; unknown files are never deleted implicitly'
	},
	'keeppeek.event-workflow.v1': {
		delivery: 'ships',
		serverOwns:
			'Durable principal review state, shared bookmark CAS and audit, authorized filters and counts',
		unlocks: 'Event review, dismiss, bookmarks, and explicit visible or selected bulk actions',
		whenMissing: 'Events remain readable; durable review and bookmark actions stay unavailable',
		failureGuarantee:
			'Conflicts preserve drafts and never overwrite newer state; bookmarks do not protect recordings'
	},
	'keeppeek.event-search.advanced.v1': {
		delivery: 'ships',
		serverOwns:
			'Versioned bounded boolean AST evaluation, authorized snapshot pagination, and owner-scoped revisioned saved searches',
		unlocks: 'Advanced nested boolean event search builder and durable saved searches',
		whenMissing:
			'Common Events filters remain fully usable; advanced builder and saved searches stay hidden',
		failureGuarantee:
			'Validation errors and revision conflicts preserve unsaved drafts; inaccessible cameras and counts never leak'
	},
	'keeppeek.event-search.semantic.v1': {
		delivery: 'ships',
		serverOwns:
			'Exact model-space cosine ranking, revision-bound embeddings, provenance, interval, and truncation reporting',
		unlocks: 'Optional semantic similarity ranking alongside structured boolean filters',
		whenMissing:
			'Structured boolean and common event filters continue working without semantic ranking',
		failureGuarantee:
			'External embedding failures never affect recording or ordinary search; raw vectors never cross results or diagnostics'
	},
	'keeppeek.activity-analytics.v1': {
		delivery: 'ships',
		serverOwns:
			'Bounded revision-correct activity rollups, IANA timezone buckets, retention and source-health completeness, and shadow rebuilds',
		unlocks:
			'Activity summary dashboard, trend charts, weekday-hour heatmap, ranked breakdowns, and aggregate CSV/JSON exports',
		whenMissing: 'Events remain browsable; server activity summaries require a server update',
		failureGuarantee:
			'Rollup degradation never alters canonical events and rejects unverified long-range totals instead of serving stale counts'
	},
	'keeppeek.backup.v1': {
		delivery: 'ships',
		serverOwns:
			'Direct config.toml and secrets.toml ZIP export and application, validation, restart activation, and startup recovery',
		unlocks: 'Administrator configuration ZIP export and apply',
		whenMissing: 'Backup and restore controls remain hidden',
		failureGuarantee:
			'Invalid, stale, unsupported, or incomplete restores leave live state unchanged or restore retained before-images'
	},
	'keeppeek.configuration.v1': {
		delivery: 'ships',
		serverOwns:
			'Typed defaults, effective values, bounded templates, exact target plans, atomic writes, and activation evidence',
		unlocks: 'Shared camera defaults, templates, and previewed fleet changes',
		whenMissing:
			'Current camera inventory remains visible; configuration management commands require a server update',
		failureGuarantee:
			'Drafts and live state survive validation, conflict, capability loss, network, and activation failures'
	},
	'keeppeek.runtime-config.v1': {
		delivery: 'ships',
		serverOwns:
			'Revisioned read, validation, compare-and-set write, restart impact, and atomic apply',
		unlocks: 'Camera create and update, storage paths, logging, and restart',
		whenMissing:
			'Shipped camera, storage, logging, and restart writes stay live; shared defaults remain unavailable',
		failureGuarantee:
			'Draft preserved, zero partial writes, and the current revision returned on conflict'
	},
	'keeppeek.media-export.v1': {
		delivery: 'required-mvp',
		serverOwns:
			'Job creation, keyframe-aligned ranges, progress, cancellation, expiry, and download URLs',
		unlocks: 'Export range and export clip',
		whenMissing: 'Ranges remain selectable and estimated; export commands require a server update',
		failureGuarantee: 'Failed jobs remain retryable and expose no corrupt partial download'
	},
	'keeppeek.guest-review.v1': {
		delivery: 'ships',
		serverOwns:
			'Immutable evidence previews, expiring grants, one-time disclosure, bounded guest sessions and revisioned revocation',
		unlocks: 'Administrator guest links for completed exports and guest sharing policy',
		whenMissing: 'Guest link creation and management remain hidden',
		failureGuarantee:
			'Unconfirmed creation never re-discloses a secret; stale mutations require a fresh grant list'
	},
	'keeppeek.guest-range.v1': {
		delivery: 'ships',
		serverOwns:
			'Verification of the source and the media envelope against the selected recording interval',
		unlocks: 'Guest links from selected recording ranges, events and bookmarks',
		whenMissing: 'Range sharing is hidden',
		failureGuarantee: 'A range with media outside its boundaries cannot issue a guest link'
	},
	'keeppeek.usage-reporting.v1': {
		delivery: 'ships',
		serverOwns:
			'Administrator-only consent persistence, snapshot-only v1 payload preview, dedicated telemetry UUID rotation, and bounded receiver delivery/deletion',
		unlocks: 'Opt-in usage reporting controls in Settings',
		whenMissing: 'Usage reporting settings stay hidden and zero telemetry requests occur',
		failureGuarantee:
			'Disabled installs stay silent; failed sends or deletions remain truthful and never affect recording'
	},
	'keeppeek.mcp-access.v1': {
		delivery: 'ships',
		serverOwns:
			'Human-only live MCP enablement (trusted local or interactive OIDC/identity-proxy session), 7-day enabled timer and warning silencing, fail-safe live disable, and pending secret-entry handoff cleanup',
		unlocks:
			'Live MCP access governance controls in Settings and the 7-day Administrator warning banner',
		whenMissing: 'Live MCP governance controls stay hidden; edit [mcp] in config.toml directly',
		failureGuarantee:
			'Bearer access-key credentials cannot enable MCP, silence the 7-day warning, or escalate trust policy via backup restore; disabling cuts off new /mcp requests live'
	},
	'keeppeek.remote-relay.v1': {
		delivery: 'ships',
		serverOwns:
			'Administrator-only outbound encrypted relay signaling configuration, single-use pairing code redemption, and unpair cleanup with secret storage in secrets.toml',
		unlocks: 'Remote relay pairing and status controls in Settings -> Integrations',
		whenMissing: 'Remote relay controls stay hidden; direct HTTP access continues unchanged',
		failureGuarantee:
			'Relayed sessions stay remote, verify end-to-end Ed25519 signatures before allocating WebRTC state, and never replace direct HTTP signaling'
	},
	'stored-media-keyframe-preview.v1': {
		delivery: 'ships',
		serverOwns:
			'One decoder-ready random-access frame per paused SCRUB open or seek, bounded to 4 MiB',
		unlocks: 'Exact-time timeline previews without constructing an MP4 player',
		whenMissing: 'Scrub preview falls back to one keyframe-aligned fMP4 fragment',
		failureGuarantee: 'Generation checks prevent an older preview from replacing the current target'
	},
	'keeppeek.stored-media-channels.v1': {
		delivery: 'ships',
		serverOwns:
			'Dedicated unordered reliable stored-media (stream 3) and bounded-retry scrub (stream 4) SCTP channels with paced send buffers',
		unlocks:
			'Zero head-of-line blocking between stored playback bursts, seeks, scrub previews, and reliable-data RPC traffic',
		whenMissing: 'Stored playback and scrub previews continue using reliable-data (stream 1)',
		failureGuarantee:
			'Older peers that negotiate only streams 0 through 2 never receive traffic on streams 3 or 4'
	},
	'keeppeek.stored-media-auto-stream.v1': {
		delivery: 'ships',
		serverOwns:
			'Automatic best-available recorded stream selection that prefers Main and silently bridges missing spans with Sub',
		unlocks: 'Seamless unified recorded playback without Main-to-Sub fallback warning banners',
		whenMissing: 'Playback requests explicit Main or Sub streams using timeline coverage',
		failureGuarantee:
			'Explicit Main and Sub stream requests keep exact backward-compatible behavior'
	},
	'keeppeek.identity.v1': {
		delivery: 'ships',
		serverOwns: 'Remote sign-in, sessions, two roles, invitations, and access-token CRUD',
		unlocks: 'Access screens and remote sign-in',
		whenMissing: 'Existing access evidence remains visible; people and roles stay read-only',
		failureGuarantee: 'Failed writes cannot revoke local LAN administration'
	},
	'keeppeek.camera-access.v1': {
		delivery: 'ships',
		serverOwns:
			'Per-user camera and namespace grants, default-everything access, revisioned writes, and session revocation',
		unlocks: 'Administrator User access editor with group and individual camera selections',
		whenMissing: 'User access controls remain hidden; existing camera permissions are not changed',
		failureGuarantee:
			'Failed or stale saves preserve the draft and stored policy; grid sharing never grants camera access'
	},
	'keeppeek.rules.v1': {
		delivery: 'ships',
		serverOwns:
			'Rule and action CRUD, quiet hours, cooldown, test delivery, retries, and delivery history',
		unlocks: 'Notifications and automation actions',
		whenMissing:
			'Channel evidence remains visible; rule creation and tests require a server update',
		failureGuarantee:
			'Test failures never enable a rule; retry count and last response remain visible'
	},
	'keeppeek.cloud-notifications.v1': {
		delivery: 'ships',
		serverOwns:
			'Bounded Keeppeek Service signaling settings, exact rolling local pacing, test signals, and paired-mobile preview resolution',
		unlocks: 'Bounded mobile push signaling controls and health state in Settings > Notifications',
		whenMissing:
			'Mobile push signaling controls stay unavailable while local rules, Pushover, browser alerts, and MQTT remain independent',
		failureGuarantee:
			'Revision conflicts reload authoritative settings; service failures never block local recording or notification channels'
	},
	'keeppeek.mqtt-forwarder.v1': {
		delivery: 'ships',
		serverOwns:
			'MQTT 5 configuration, write-only credentials, broker tests, bounded in-memory delivery, retries, and health',
		unlocks: 'MQTT 5 event forwarding configuration and delivery status',
		whenMissing:
			'The integration remains read-only and no broker connection state is inferred from generated types',
		failureGuarantee:
			'Camera ingest remains independent; pending delivery stays visible and bounded until restart'
	},
	'keeppeek.homekit.v1': {
		delivery: 'ships',
		serverOwns:
			'Per-camera HAP IP accessories, mDNS advertisement, durable homekit.db pairing identities, on-demand Administrator setup reveal, and pairing reset',
		unlocks:
			'Apple HomeKit camera export settings, live accessory status, explicit setup QR/PIN reveal, and pairing reset',
		whenMissing:
			'Apple HomeKit controls remain unavailable and no accessory or pairing state is inferred from generated types',
		failureGuarantee:
			'Global enable never exports opted-out cameras; setup codes stay hidden until explicitly revealed and revision conflicts preserve unsaved drafts'
	},
	'keeppeek.peek-layouts.v1': {
		delivery: 'ships',
		serverOwns:
			'Principal-scoped layout registry, shared-layout authorization, validation, revisions, and atomic persistence',
		unlocks: 'Saved Peek layouts, layout switching, and layout import and export',
		whenMissing: 'The editable draft remains available but cannot be saved or presented as durable',
		failureGuarantee:
			'Failed or stale saves preserve the current draft and leave the persisted registry unchanged'
	},
	'keeppeek.group-admin.v1': {
		delivery: 'target',
		serverOwns:
			'Revisioned group definitions, static source validation, password replacement, and recording policy',
		unlocks: 'New group and group editing',
		whenMissing: 'Groups remain listable and joinable; administration is read-only',
		failureGuarantee:
			'A failed edit leaves the previous definition live and never evicts participants'
	},
	'keeppeek.offsite-archive.v1': {
		delivery: 'target',
		serverOwns:
			'Target CRUD, secret replacement, test writes, queueing, retries, reconciliation, and delete policy',
		unlocks: 'Offsite archive locations and copy status',
		whenMissing: 'Existing targets are labelled planned and accept no credentials',
		failureGuarantee:
			'Local recording never blocks on offsite failure; backlog evidence remains visible'
	},
	'keeppeek.bookmarks.v1': {
		delivery: 'ships',
		serverOwns: 'Pinning a moment or span through retention, listing it, and removing it',
		unlocks: 'Bookmarks in the event drawer and timeline',
		whenMissing: 'Existing pins stay visible and protected; new pins cannot be made',
		failureGuarantee: 'A failed pin never silently leaves its intended span unprotected'
	},
	'keeppeek.timelapse.v1': {
		delivery: 'ships',
		serverOwns:
			'Bounded sparse timelapse planning, explicit gap/privacy reporting, and lazy sample delivery',
		unlocks: 'Sparse timelapse review with Last hour preset and exact Keep seek drill-down',
		whenMissing: 'Timelapse controls stay unavailable while normal Keep playback remains live',
		failureGuarantee:
			'Missing, retained, private, and unsupported intervals remain visible without stale repeats'
	},
	'keeppeek.timelapse-export.v1': {
		delivery: 'ships',
		serverOwns:
			'Bounded local silent MP4 timelapse encoding, durable export lifecycle, and SHA-256 provenance manifest',
		unlocks: 'Silent timelapse MP4 generation and provenance manifest downloads',
		whenMissing: 'Interactive sparse review stays available while MP4 generation is disabled',
		failureGuarantee:
			'Source recordings remain immutable and failed or cancelled jobs remove partial artifacts'
	}
} as const satisfies Record<string, ServerCapabilityContract>;

export type ServerCapabilityId = keyof typeof serverCapabilityCatalog;

export const serverCapabilityIds = Object.freeze(
	Object.keys(serverCapabilityCatalog) as ServerCapabilityId[]
);

export function isServerCapabilityId(value: string): value is ServerCapabilityId {
	return Object.hasOwn(serverCapabilityCatalog, value);
}

export function supportsServerCapability(
	advertisedCapabilities: Iterable<string>,
	requiredCapability: ServerCapabilityId
): boolean {
	for (const advertisedCapability of advertisedCapabilities) {
		if (advertisedCapability === requiredCapability) return true;
	}
	return false;
}

export function unsupportedCapabilityLabel(_capability: ServerCapabilityId): string {
	return 'Unavailable on this server version';
}

export function unsupportedCapabilityDiagnostic(capability: ServerCapabilityId): string {
	return `Requires server capability ${capability}`;
}
