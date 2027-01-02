<!-- SPDX-License-Identifier: MIT -->

# WebRTC Data Channel Protocol

`webrtc.proto` defines messages exchanged after the pre-negotiated WebRTC data
channels open. The server sends a complete `ServerCapabilities` snapshot on the
control channel before sending live-source events, stored-media state, or stream payloads.

## Privacy-retired viewer sessions

A viewer may send the decimal ID of its retired session in the
`X-KeepPeek-Previous-Session` header on the existing authenticated `POST /create`. The server
accepts one replacement within 60 seconds of retiring that transport for a camera privacy
transition. It checks the same authenticated identity, credential revision, effective client
address, original idle timeout and absolute deadline. The replacement inherits the previous
activity and expiry times. A successful `201` echoes the previous session ID in the same header.
An invalid ID yields `400`. A retired session that cannot be resumed yields `409`.

The viewer verifies the echoed ID before restoring subscriptions. If recovery cannot be confirmed,
it closes the unconfirmed transport and requests fresh authorization. In-flight control commands
are discarded. An unsaved draft remains mounted while the same principal's authorization is
being checked.

## Channels

| SCTP stream ID | Label                | Delivery                       | Payload                           |
| -------------- | -------------------- | ------------------------------ | --------------------------------- |
| `0`            | `control-channel`    | Ordered and reliable           | Binary protobuf `ControlEnvelope` |
| `1`            | `reliable-data`      | Ordered and reliable           | Binary protobuf `Message`         |
| `2`            | `unreliable-data`    | Unordered, `maxRetransmits: 0` | Binary protobuf `Message`         |
| `3`            | `stored-media`       | Unordered and reliable         | Binary protobuf `Message`         |
| `4`            | `stored-media-scrub` | Unordered, `maxRetransmits: 2` | Binary protobuf `Message`         |

Base channels `0` through `2` are required. Channels `3` and `4` isolate stored-media delivery from `reliable-data` and avoid head-of-line blocking across seeks and fragments when the server advertises `keeppeek.stored-media-channels.v1`. Both peers create their supported channels locally before offer/answer exchange. The complete SCTP topology, RTP `StreamId` allocation, and ICE Lite offer/answer rules are defined in [sdp-offer.md](sdp-offer.md). KeepPeek always answers a client offer and does not use trickle ICE.

All messages on the `control-channel` are binary protobuf `ControlEnvelope` messages. This avoids
heavy JSON serialization over the unthrottled WebRTC connection and allows native clients to use
zero-copy abstractions. The envelope explicitly models the RPC lifecycle using `Request`, `Response`,
and `Notification` (fire-and-forget). Each binary message on either data channel is one protobuf-encoded
`Message`. Its first `oneof` selects `AudioMessage`, `DataMessage`, `EventMessage`,
`StoredMediaMessage`, `StoredMediaQueryMessage`, `EventSearchMessage`, `ExportFileMessage`, or
`CameraSnapshotMessage`; that message's nested `oneof` selects its frame, attachment, fragment, page,
search result, file chunk, or snapshot chunk subtype. Live video streams exclusively over RTP and
carries its frame number in the AOM Dependency Descriptor (`dd`) RTP header extension rather than a
DataChannel `VideoMessage`. Binary payload bytes are not base64-expanded.

Every `Request` carries a `request_id`. `Response` carries back that exact `request_id` on `Ok` or
`Error` to correlate the result. `Notification` messages are server-originated, fire-and-forget
state updates with no `request_id`.

`Response` carries `Ok` for a successful request or `Error` (with a fixed `ErrorCode` and optional
typed `google.protobuf.Any` detail, such as `ConfigurationError` or `NotificationRuleConflictError`).

`ServerCapabilities`, `ConnectionUpdate`, `Event`, `MediaDataConfiguration`,
`PublicationControl`, and unsolicited `PublicationState`, `StoredMediaState`,
or `EventPublicationState` messages are sent over `control-channel`.
`StateStoreWatchUpdate` and `StateStoreWatchClosed` are `Notification`
messages instead; watch updates are acknowledged with a client-originated
`WatchStateAck` request, described under Shared state store.

## Acknowledgements

Every client-originated `Request` receives exactly one `Response`. `Ok` wraps `SubscriptionResult` for a
successful subscription, `StoredMediaQueryDelivery` for a successful timeline query,
`EventSearchDelivery` for a successful event search, and other success types.
Rejected operations use `Error` with their corresponding typed error detail.

`Notification` messages such as `CameraUpdated`, `SourceSessionAdded`, `ConnectionUpdate`, and `Event` are
fire-and-forget. The `control-channel` stream itself provides SCTP-level guaranteed delivery, ordered
transmission, and congestion control, rendering application-level JSON-like ACKs entirely redundant. The client
does not respond to `Notification`s, except that `StateStoreWatchUpdate` carries application-level
delivery semantics and is acknowledged with `WatchStateAck` as described under Shared state store.

The initial `ServerCapabilities` notification is sent when the connection is established over the `control-channel`.

`POST /create` authenticates and allocates the WebRTC session before this channel can open.
`ServerCapabilities.access_session` then reports the bound principal ID, display name,
Administrator/User role, local classification, non-secret classification reason, session times,
and optional credential expiry. It never reports a credential value or verifier.

The server rechecks session existence, idle/absolute expiry, credential revision/status/expiry,
and the central operation-to-role policy before each request. Media subscribe and unsubscribe are
checked before their internal WebRTC dispatch, as are commands forwarded to the server handler. A
rejected User operation returns `ERROR_CODE_REJECTED`; hiding the corresponding UI is not the
authorization boundary.

`ServerCommand` includes Administrator credential lifecycle, active-session management, and audit
queries. `CreateAccessCredential` and `RotateAccessCredential` return `AccessCredentialResult`
with one raw `access_key`; that field is absent from list, enable/disable, and revoke results.
`GetAccessSession` is available to both roles. Credential listing and mutation,
`ListAccessSessions`, `RevokeAccessSession`, and `ListAccessAudit` require Administrator. The legacy
`GetAccessKey` is a one-time local claim for the first-run Administrator credential;
`RotateAccessKey` remains its compatibility rotation operation.

`AccessSession.authentication` is additive metadata with a typed method:
trusted-local, bearer, OIDC, or proxy. Only external sessions include `provider_id`
and the stable directory `identity_id`; neither is a raw provider subject. The
metadata contains no claims, cookies, or tokens. Clients must tolerate an absent
message (older servers, an expired browser binding, or an external identity whose
revision is no longer current) and unknown future enum values. This field does not
change authorization.

`ServerCommand.external_authentication` requires Administrator. `list_identities`
returns persistent external identity IDs, provider labels, subject fingerprints,
display names, roles, camera policies, revisions, and revocation state.
`list_sessions` returns active authenticated browser-session IDs and creation,
activity, and absolute-expiry times; anonymous login sessions are not listed.
Neither result contains raw subjects, claims, provider tokens, cookies, or CSRF tokens.

Both lists default to 16 rows and accept `page_size` from 1 through 32. Pages are
also bounded to 48 KiB before envelope overhead. Pass `next_page_token` unchanged
for the next page; an empty token marks the end. Ordering is by stable UUID, not
creation time. Lists are live views, so concurrent additions and revocations may
change later pages. `revoke_session` is idempotent for a valid browser-session UUID.
It invalidates authorization, cancels dependent work, and requests transport closure
before returning the first page of the remaining browser sessions. These operations
are audited without storing session-cookie handles or raw identity claims.

`ConfigurationCommand.get_external_authentication` returns the current configuration
revision and typed external-authentication settings, or no settings when disabled.
Secret fields contain only the stored `secrets.toml` references. The query does not
resolve references or return provider tokens. It uses a separate result so camera
snapshot pagination does not repeat provider settings. Responses exceeding the
control-message size limit fail explicitly.

`external_authentication.verify_administrator_bearer` verifies a replacement bearer
key against an existing authentication configuration plan. It requires a live,
remotely authenticated Administrator WebRTC session; trusted-local access and
session zero cannot supply this proof. The candidate must disable external
authentication and retain the listener and network-trust settings. The credential
selected by normal bearer matching must be an enabled, non-revoked, already claimed,
non-expiring Administrator. Verification does not enable the candidate or issue a
session. The request key is bounded to 64 bytes, is redacted from debug output, and
is neither returned nor retained in the proof.

The result contains a `verification_id`, its configuration-plan ID, and an expiry.
Pass the ID in `ApplyConfigurationPlan.administrator_confirmation` with `confirm`
explicitly true on the same connection. Evidence is bound to the exact principal
revision/browser, candidate, current configuration, resolved authentication values,
and companion secrets-file bytes. Changing any binding, closing the parent session,
or expiring the proof rejects apply without writing configuration. Proofs last at
most five minutes and never outlive their plan. Limits are 32 proofs server-wide,
two per session, and a 1 MiB secrets file for this verification flow. Capacity
exhaustion returns a rejected control error with status 429; live proofs are not
evicted. Preparing a proof is not idempotent and consumes a slot on each success.

For a candidate trusted proxy, use `prepare_administrator_verification` with the
plan ID, candidate provider ID, and exact candidate origin. Its result has
`verified=false` and a `browser_start` containing a one-use CSRF challenge. Transfer
that challenge only to the intended window at that exact origin. Submit the
existing `POST /auth/login` form there, using the verification ID as
`candidate_plan_id`, together with `provider_id`, `csrf_token`, and `return_path`.
The server checks the immediate proxy peer and candidate mappings. It does not
replace the session cookie or persist the identity during verification. A consumed
challenge cannot be retried, including after invalid proxy evidence.

Poll `get_administrator_verification` on the original control connection. Status
never returns the browser challenge. Only `verified=true` evidence can be confirmed;
pending evidence cannot authorize apply. Apply admits the prepared identity into
both the persisted and runtime directories with the same UUID and revision. A
revoked identity or exhausted directory rejects verification without changing
configuration. Candidate OIDC uses the same preparation and receipt commands.
It performs discovery, authorization-code/PKCE exchange, and token validation
against the candidate, with a separate anonymous transaction cookie. The callback
records evidence only; it never replaces the authenticated application cookie.

A failed configuration write preserves the proof and live authentication. A
successful write consumes the proof before activation, even if subsequent camera
or privacy activation fails. Re-read configuration after an ambiguous apply error;
do not assume it rolled back. Confirmation ordering precedes session cleanup: a
close that wins final admission rejects apply, while a later close waits for the
admitted commit. Slow persistence can therefore delay completion of that close.
These operations add no HTTP parameters, headers, routes, or response modes.

### Configuration archive verification

Before a lockout-sensitive ZIP restore, use `external_authentication.begin_restore_verification`
on the initiating remote Administrator connection. Supply the exact archive length
and lowercase SHA-256 digest. Send `append_restore_verification` chunks of 1–32,768
bytes with the returned `preparation_id` and exact next byte offset. The final chunk
validates the ZIP and resolves its configuration against the archive's own secrets,
using the same storage-path transformation as restore. Preparation does not stage
or activate settings. Invalid offsets, digests, or archives discard the upload.

`get_restore_verification` returns upload progress, expiry, readiness, confirmation
requirements, and candidate authentication settings containing secret references
only. Use its `preparation_id` as `configuration_plan_id` in the existing replacement
Administrator verification commands. `confirm_restore_verification` requires
`confirm=true` and, for a lockout transition, a verified `administrator_confirmation`
with its own explicit confirmation. All commands require the original live remote
Administrator connection. Trusted-local access cannot supply replacement evidence.

After confirmation, upload that exact ZIP through the unchanged `POST /config/apply`.
The server matches the current HTTP principal and archive digest to exactly one
confirmed preparation, checks the original control session and current target
revision, and consumes authorization before staging. Ambiguous, expired, revoked,
changed-target, and different-archive bindings are rejected. A failed stage requires
fresh preparation and confirmation. The admitted replacement identity is included
in the staged configuration; archive secrets remain authoritative. No HTTP proof
header, query parameter, or alternative response mode is introduced.

Preparations expire after five minutes, with at most one per control session and
four server-wide. Total reserved ZIP bytes are limited to 1 GiB, including completed
preparations. Native configuration and secrets documents retain the existing 16 MiB
per-document inspection limits. Temporary files are private, removed on completion,
failure, expiry, or parent-session closure, and recovered from the bounded private
upload directory after restart. Ordinary restores that preserve a usable remote
Administrator do not require replacement evidence; they still recheck the live
HTTP principal immediately before staging. Local recovery access is unchanged.

## Capabilities and events

`ServerCapabilities` is a complete snapshot for its receiving connection, not a delta. The server
sends it once after the control channel opens and sends another complete snapshot whenever any
state visible to that connection changes. Each later snapshot replaces the previous snapshot.
Authorization can make snapshots differ between connections, but each snapshot contains every
currently visible source session, media capability, variant, publication capability, camera, and
stored-media source.

Every WebRTC connection owns one server-issued source session. Its ID is returned as
`self_source_session_id` and its `SourceSession` is present in that connection's initial snapshot,
even before it exposes media. A connection that is not allowed to publish receives an empty
`publication_capabilities` list. Other connections see that source session only when policy makes
it visible, normally after at least one media variant becomes active.

`cameras` lists every configured camera, including ones that are currently offline. Each
`CameraInfo` is identity and device capability: `source_id`, display name, manufacturer, model,
firmware, network addresses, `web_url`, and `device_capabilities`. It does not carry fps,
bitrate, reconnect counts, or other numeric health. Those belong on `GET /metrics`.

`CameraInfo.ptz` is how a client learns whether PTZ is available. `ptz.supported` is the
authority. When it is false, KeepPeek rejects every `CameraControlCommand.ptz` for that
`source_id` with `ERROR_CODE_UNSUPPORTED_REQUEST`. KeepPeek advertises support only when camera
discovery reports PTZ and the server owns an executable command transport. `continuous`,
`relative`, `presets`, and `zoom` describe the implemented transport surface. A client shows PTZ
controls from this snapshot and does not probe with rejected commands. A command can still return
`ERROR_CODE_UNAVAILABLE` when the device cannot be reached or authenticated.

### Camera PTZ control

PTZ is a control-channel command, not a media subscription and not an HTTP route. The client
sends `CameraControlCommand` with `ptz` addressed by stable `source_id`. KeepPeek forwards the
verb to the camera over the implemented vendor protocol and replies with `Ok` or `Error`.
`Ok.ptz_result` is used for `list_presets` and otherwise may be empty. Continuous move uses
pan, tilt, and zoom in `-1.0` through `1.0`; `stop` ends motion. Preset list, goto, save, and
delete require `ptz.presets`. There is no PTZ stream, no floor, and no camera-to-camera
forwarding.

Continuous movement is owned by the WebRTC connection that started it. Another connection cannot
replace or stop that movement. Releasing the control sends `stop`; closing the data channel or
WebRTC session also sends `stop` before releasing ownership. The current Reolink transport supports
continuous pan/tilt/zoom, explicit stop, preset list, and preset goto. Relative move and preset
save/delete fail closed with `ERROR_CODE_UNSUPPORTED_REQUEST`.

When a previously advertised media kind or variant is absent from a new snapshot, the server
stops sending its media on the associated RTP MID or data channel. The server does not silently
repurpose that active delivery assignment for another media identity. The client replaces or
unsubscribes the affected subscription before the RTP `StreamId` can bind unrelated media. When a
new variant appears, it is not automatically delivered; an interested client sends a new
`Subscribe` request for its advertised identity.

### Source sessions and media identity

`SourceSession` is the transport-neutral live producer model. KeepPeek assigns every active plain
camera, WebRTC publisher, and group participant a globally unique, opaque `source_session_id`.
Camera protocol adapters and WebRTC ingress bindings terminate at this boundary; subscribers do
not need to know whether media arrived through RTSP, Reo-proto, RTP, or a data channel.

A source session has at most one audio stream and one video stream. Presence of
`SourceSession.audio` or `SourceSession.video` means that media kind is currently available. The
unique live media key is:

```text
(source_session_id, MediaKind)
```

The unique concrete rendition key is:

```text
(source_session_id, MediaKind, variant_id)
```

These are structural keys, not concatenated strings. `source_session_id` is unrelated to the HTTP
session ID returned by `POST /create`, and `MediaKind` is unrelated to the connection-local RTP
`StreamId`. `source_id` is the optional stable identity used to resolve a replacement source
session after a reconnect and to address stored events and media. Stable camera media is selected
as `(source_id, MediaKind)` and resolved through the latest complete server snapshot.

For a plain camera, KeepPeek creates a source session when its media presentation becomes active.
Main, sub, simulcast, transcoded, and alternate-codec renditions of the same camera presentation
are variants of its one video stream rather than separate logical streams. Camera adapters may
span multiple sockets and reconnect a profile without replacing the source session only while
KeepPeek can preserve one normalized presentation timeline. A reconnect or reset that breaks that
continuity removes the old session and creates a new `source_session_id`; the configured
`CameraInfo.source_id` remains unchanged.

For a WebRTC connection, `self_source_session_id` identifies its owned source session. A
`PURPOSE_SOURCE` publication targets that session. Group join can instead provision a group-owned
source session, while an authorized transcoder can target an existing session to add a derived
variant. Closing the owning connection removes its ephemeral source session and triggers complete
replacement snapshots for every connection that could see it.

Each `MediaStreamCapability` contains the concrete variants for one media kind. A variant names
its codec, complete format, delivery transports, nominal bitrate, quality rank, origin, and
lineage. Native camera media has origin `NATIVE` and no lineage. A direct WebRTC publication has
origin `PUBLISHED`; a derived publication with validated input lineage has origin `TRANSCODED`.
Variant IDs are unique within `(source_session_id, MediaKind)` and are never silently reused while
advertised. Audio and video within one source session use the same normalized presentation
timeline; a second presentation requires another source session.

`quality_rank` orders variants within one media kind; a larger nonzero rank means higher intended
quality. `SourceSession.publication_capabilities` declares which media kinds accept client
publications, along with accepted transports, codecs, format limits, bitrate limit, recording
policy, and maximum active variants. At most one publication capability exists per media kind. A
zero format or bitrate limit means no advertised limit, while an empty capability list means the
session accepts no client publications. Start validation remains authoritative when capacity
changes between a snapshot and request.

Each publication capability also declares its recording policy. `PROHIBITED` means KeepPeek will
not record publications for that media kind. `OPTIONAL` allows the publisher to disable,
inherit, or require recording subject to server storage policy. `REQUIRED` means the source policy
requires recording and rejects a publication that explicitly disables it. A source capability is
authoritative; a publisher cannot override retention, evidence, or storage-quota policy merely by
asking to record.

`CodecDescriptor` carries the codec name and signaling or compatibility parameters. The matching
`MediaDataFormat` carries concrete dimensions or audio layout and the binary decoder
configuration used for media-data delivery. A conflict between the two is invalid. For RTP, the
codec descriptor must match negotiated RTP parameters, while KeepPeek derives the concrete format
from validated RTP configuration and the first decodable access units.

Each `EventType` advertises its optional attachments. An `EventAttachmentCapability` identifies
an attachment by logical type and content type, lists its available binary channels, and may
state minimum and maximum counts. A zero maximum means no fixed maximum is advertised; a nonzero
maximum must be at least the minimum. For example, a `motion` event with one required snapshot
advertises minimum and maximum counts of one for `image/jpeg`, while a `story` event can advertise
multiple `story-frame` JPEGs.

`VideoQuality` selects among a source session's video variants by `quality_rank`. `low` selects
the smallest rank and `high` selects the largest, so a single variant resolves both
to that variant. `keyframe_only` selects the smallest rank and forwards only IDR keyframes at most
once per second. `auto` sorts by `(quality_rank, variant_id)` and, for three or more variants,
selects index `(count - 1) / 2` before applying connection constraints.

A source session advertises generic data payload types directly because payload type names are
unique within that session. Events are selected through an `EventSubscriptionRequest` and
delivered as `Event` messages on `control-channel`, with optional `EventAttachmentChunk` messages
on the accepted binary channels.

A client may send `PublishEvent` for a live source session and event type; the server accepts it
or returns `Error`. Envelope-only `PublishEvent` leaves `subscription_id` and attachments empty.
`Event.source_session_id` names the target live source, `source_id` must match that source when it
has a stable identity, and optional `media_kind` associates the event with that session's audio or
video stream. Events with attachments use `EventPublicationCommand`.

A `StoredMediaSourceCapability` describes persisted media for one stable source ID. Unlike a
`source_session_id`, its `source_id` remains valid while the camera is disconnected and across
camera-session restarts. For camera recordings, it is the configured camera ID stored as
`TimelineEvent.camera_id` in the catalog. Each stored stream advertises its container content type
and available binary delivery channels. Its `data_payloads` advertise timed metadata and event
payload types that can accompany playback or be returned by a timeline query.

Stored-media `media_kind` is a separate persisted-presentation namespace, such as a recorded MP4
profile. It is intentionally not part of live media identity and is not an RTP `StreamId`.

Stored-media capabilities do not include a changing earliest or latest timestamp. A client uses
`QueryStoredMediaTimeline` to discover indexed availability and events for a time range, avoiding
a new complete capability snapshot whenever another fragment is recorded.

### Groups

A group is a named, persistent collection of streams. It serves two purposes at once: it bundles
static camera streams into a saved view, and it can optionally host live participants who exchange
audio, and optionally video, with each other. A group with an audio-only live capability is a voice
channel; one with audio and video is a conference; one with no live capability at all is simply a
camera view. All live groups are full duplex, so a push-to-talk client is just a voice client whose
user interface sends audio only while a button is held.

Groups are defined by server configuration, not over this API. A client can list groups, join one,
and leave it; it cannot create, edit, or delete one. Group definitions therefore change rarely and
independently of any connection, and every client sees the same set. An optional password on the
live capability is the only join restriction; there is no owner, moderator, or per-group permission
model.

Groups have no lifetime of their own. A group exists for as long as it is configured, whether or
not anyone is joined, and survives a server restart. Participants come and go inside a group that
outlives them, and an empty group is still listed.

`GroupCapability` describes one group: its ID, display name, revision, static members, and optional
live capability. `revision` increases whenever the definition changes, so a client holding a cached
copy can tell it is stale and re-list.

#### Members

`GroupMember` names media by stable `(source_id, MediaKind)`. Only static sources are members. A
camera keeps its `source_id` while it is disconnected and across restarts, so a stored group
definition still resolves later. Client publications, transcoded variants, and participant
endpoints can have only an ephemeral `source_session_id`, so a stored reference to one would
dangle on the next reconnect. That is the reason group membership is restricted to static media.

A member reference is resolved, not subscribed. A client reads the group's members, finds each
`source_id` in the current `ServerCapabilities`, and issues ordinary `Subscribe` requests against
the live `source_session_id` and member `MediaKind`. This is the same stable-identity indirection used by the
`keeppeek.media-intent.v1` schema in the [shared state store](../docs/state-store.md). A member whose
camera is currently offline stays in the group and simply has no active source to resolve, which is
why a group listing never doubles as a liveness signal.

#### Live participation

`ListGroups` returns `Ok.group_list` with one `GroupSummary` per group, each carrying the group's
`GroupCapability` and its current `participant_count`. The directory is a point-in-time snapshot
rather than a subscription, so a picker refreshes it on open and after a failed join.
`participant_count` is the only value in a summary that changes without a new `revision`.

Group definitions are deliberately absent from `ServerCapabilities`. That snapshot is a complete
document every client must acknowledge, and groups change on a different schedule than live media
sources; keeping them separate means a configuration edit never forces a capability snapshot to
every connected client, and a camera appearing or disappearing never rewrites the group directory.

`GroupLiveCapability` carries everything needed to join and publish: the fixed audio and optional
video `MediaVariantCapability` entries, allowed publication and
subscription transports, participant limit, independent audio
and video recording policies, participant timeout, and whether a password is required. Each media
profile is an ordinary `MediaVariantCapability`, so packetization details such as an Opus `ptime`
are codec parameters rather than a separate profile message.

A group without a live capability is view-only. `JoinGroup` on one returns
`GROUP_ERROR_CODE_NOT_LIVE`, and the group carries no password or participant settings at
all rather than filling them with values that would never apply.

A group whose `password_required` is true rejects a `JoinGroup` without a password using
`GROUP_ERROR_CODE_PASSWORD_REQUIRED` and a wrong one using `GROUP_ERROR_CODE_PASSWORD_INVALID`.
KeepPeek never returns the password in a capability, summary, or state message, so the directory
stays listable without disclosing how to enter a group.

A client obtains a group's capability from `ListGroups` before joining, which is why `GroupState`
carries only the roster.

When a group advertises both audio and video, each participant's two media kinds belong to that
participant's one source-session timeline. A client pairs them by matching `source_session_id`;
no second presentation identifier exists. An audio-only group omits the video profile.

Joining a group creates one server-owned virtual `SourceSession` for the participant.
`GroupParticipant.source_id` is that participant's stable stored-media identity, while
`source_session_id` exists only for the active membership. The caller publishes to the roster
row whose `participant_id` equals `GroupState.self_participant_id`. The session exposes audio
and, in a video group, video, each with a pre-provisioned variant of
origin `GROUP` matching the live profile exactly.
Its `MediaPublicationCapability` permits only that participant to publish those streams with
purpose `GROUP`; another client cannot claim or publish into the endpoint. A participant endpoint
is itself dynamic, which is why it can never be named as a `GroupMember`.

KeepPeek sends the complete `ServerCapabilities` snapshot containing a newly visible participant
source session before it sends a `GroupState` that references that session. On leave, expiry, or
disconnection it removes the session in a new capability snapshot before sending the resulting
roster state. Only current members receive those virtual source sessions. Members subscribe with
ordinary exact `MediaSubscriptionRequest` messages naming source session, media kind, and variant.
A participant may subscribe to its own active publication through the same path; KeepPeek does
not create a special loopback binding or bypass normal authorization and capacity checks.

`GroupState` is a complete snapshot of the caller's membership and current participants. A command
response reuses the client request ID. An unsolicited state has a new even
request ID and must be acknowledged. The revision increases whenever membership or participant
activity changes, and a client replaces rather than merges a higher revision.
`audio_active` and `video_active` report that KeepPeek currently accepts and routes that medium
for the participant; they are not an audio-level speaking indicator or a client mute setting.

Participants are server-assigned identities. `display_name` is an authorized label, not a
client-controlled caller ID. Local receiver mute is a client playback choice and needs no control
message; a client unsubscribes when it no longer wants a remote stream and leaves the group when it
no longer needs membership.

When a participant's connection is unresponsive for the advertised `participant_timeout_ms`, or
the server default when that value is zero, KeepPeek treats the endpoint as expired. It removes
the virtual source in a complete capability snapshot, then sends an unsolicited higher-revision
roster without that participant. `GROUP_MEMBERSHIP_STATUS_EXPIRED` applies only when KeepPeek can
report the caller's own membership expiry; remote clients reconcile the roster removal. Losing
every participant empties the roster but never removes the group itself.

Live participation is all-to-all at the control plane. KeepPeek fans each published endpoint stream
only to clients that explicitly subscribed to it. It never creates a server-side mixed audio track,
chooses a featured video, or imposes a shared layout. Clients choose their own grid, pinning,
local mute, and retained subscriptions.

### Publishing into a group

A member joins, then starts one `PURPOSE_GROUP` audio publication, and in a video group one
`PURPOSE_GROUP` video publication, against the virtual source on its own `GroupParticipant`
row using that row's `source_session_id`, the applicable `MediaKind`, variant ID, and profile. A group
publication supplies no input subscriptions and sets a nonzero `recording_mode` compatible with
the group's recording policy for that medium.

KeepPeek can return `ACTIVE` for a group publication before its first access unit because the
profile and receiver-ready variant were provisioned at join. A `REQUIRED` recording policy still
waits until the recording path is ready. Audio then routes on its first valid access unit and video
after its first valid keyframe.

Groups are full duplex and KeepPeek arbitrates nothing. Every joined member may publish at the same
time, and simultaneous speech is fanned out unchanged rather than being suppressed, queued, or
mixed. KeepPeek grants no speaking turn and no transmit permission, so a member has nothing to
request before it sends.

Muting and push-to-talk are therefore entirely client-side. A member that does not want to be heard
stops sending access units, or uses DTX, while keeping its publication and binding intact. A
push-to-talk client is an ordinary full-duplex member whose user interface only sends audio while a
button is held; nothing about that behavior reaches the server. Keeping the publication open
between presses matters, because tearing it down and restarting it on every press would pay codec
and recording-path setup cost and clip the start of speech. `audio_active` and `video_active` in
`GroupState` report whether KeepPeek is currently routing that medium for a participant, which
follows from its publication rather than from any permission grant.

RTP is the preferred transport for live group media. Each client's initial offer includes
one browser- or client-assigned `sendonly` audio `StreamId`, one `sendonly` video `StreamId` in a
video group, and enough `recvonly` `StreamId` values of each kind for the remote streams it wants.
Each value is opaque. That offer is the session's complete RTP capacity. Each group publication
names its exact send `StreamId` through `StartPublication.rtp_mid`; the participant's
`source_session_id`, not MID text, pairs its audio and video.
When RTP `StreamId` values are insufficient or unavailable, a group can advertise data-channel transports;
interactive group media uses `UNRELIABLE_DATA` and never reliable ordered delivery, because
retransmission adds head-of-line latency. Capacity is bounded by the group's policy and each
receiver's negotiated `StreamId` values.

A group audio profile normally uses mono Opus at a 48 kHz RTP clock with 20 ms packets,
speech-oriented bitrate, in-band FEC, and DTX declared through `CodecDescriptor`. KeepPeek
validates every publication against the exact profile. A receiver uses a small adaptive jitter
buffer and drops late frames rather than increasing mouth-to-ear latency without bound. The target
mouth-to-ear budget is 100 ms on a healthy local network; it is an operational objective, not a
transport delivery guarantee.

Recording live group media is explicit. `GroupLiveCapability` declares independent audio and video
recording
policies, mirrored by each virtual participant source's publication capability, and every
publication selects a `recording_mode` within them. A `REQUIRED` medium becomes active only after
its recording path is ready and fails rather than continuing unrecorded after a storage error.
When recording is enabled, KeepPeek records each participant's stream separately under that
participant's virtual `source_id`, which is also how timeline queries address it; it never stores
an unauditable mixed track merely because several members joined. Recording a group's static camera
members is unchanged and follows ordinary camera recording policy. Whether a deployment permits or
requires recording participant media is an authorization and retention policy decision, not a
client-side privacy toggle.

### Shared state store

The shared state store is a small durable coordination plane. It holds schema-tagged desired
state, leader leases, user selections, service assignments, and stream intents. It does not hold
media frames, JPEGs, credentials, recording bytes, or the authoritative state of a live media
binding. `ServerCapabilities`, `PublicationState`, `GroupState`, and accepted subscription
results remain the authority for what streams actually exist and can carry media.

Every `StateEntry` has a server-issued owner ID, namespace-local monotonically increasing
revision, update timestamp, optional expiration, schema name, and structured value. Namespace
authorization is server policy. Administrators can read every namespace. Administrators can write
`service/` and `group/` namespaces, while client writes to `system/` are rejected. Users can read
and write their own private namespace, and administrators can read and write it as well. A client
cannot choose the owner ID returned by the server.

`PutState` replaces one complete state value. An absent `expected_revision` permits a blind write;
an explicit zero requires the key to be absent; any other explicit value must equal the current
entry revision. `DeleteState` follows the same compare-and-set rule. A revision mismatch returns
`STATE_STORE_ERROR_CODE_CONFLICT` with the current revision, allowing a coordinator to reread and
retry without overwriting another writer's state.

State values are bounded structured documents. `schema` is a nonempty versioned identifier, such
as `keeppeek.media-intent.v1`; KeepPeek validates document size, permitted schemas, and namespace
policy before storing it. Clients must treat documents as untrusted data even when they recognize
the schema. An optional nonzero `ttl` requests expiry subject to server limits. A TTL below one
second is rejected with `STATE_STORE_ERROR_CODE_TTL_INVALID`; a TTL above 24 hours is clamped to
24 hours, and the entry carries the accepted `expires_at`. Expiry is inclusive: an entry whose
deadline equals the current time already reads as not found. On expiry, KeepPeek removes the entry
and emits a watch update with kind `EXPIRE`; expiration is not a successful refresh or ownership
transfer. Restart purges overdue leases before serving and advances affected namespace revisions.
MQTT integration state and settings-backed entries are live configuration and reject any TTL.

`WatchState` atomically registers a watch and captures its initial snapshot. The command response
contains every matching entry exactly as they existed at `snapshot_revision`; subsequent
`StateStoreWatchUpdate` messages are ordered on `control-channel` and have strictly greater
revisions for that namespace. A client applies the snapshot, then updates in revision order. A
revision gap, watch error, or reconnection requires a new watch snapshot rather than guessing the
missing state. The client first sends `UnwatchState` when possible, then creates a new watch and
discards its old local copy after installing the new snapshot. Broad snapshots are capped;
KeepPeek rejects a watch that exceeds configured entry or byte limits, and clients narrow the
namespace or key prefix.

Every update after the snapshot carries a per-watch `watch_sequence` starting at 1 and increasing
by exactly one per delivered update. The namespace revision also covers keys outside a prefix
filter, so only `watch_sequence` detects a gap on a filtered watch: the client applies an update
only when its sequence is exactly one above the highest applied, and treats any skip as a gap
requiring a fresh snapshot. The client acknowledges the highest contiguously applied sequence with
`WatchStateAck`; the server replies `StateWatchAckResult` echoing the accepted sequence and may
then release buffered updates at or below it. Duplicate acknowledgements are idempotent no-ops. An
acknowledgement for an unknown watch fails with `WATCH_NOT_FOUND`, and one beyond the highest
delivered sequence is rejected as an invalid request.

A `PUT` update contains the complete replacement entry. `DELETE` and `EXPIRE` carry namespace,
key, and revision without an entry.

Acknowledgement is also bounded by time: the server allows 30 seconds to acknowledge each update.
The deadline runs against the oldest unacknowledged update from its transmission, and any
acknowledgement that advances `applied_sequence` restarts the deadline for the new oldest. On
expiry the server terminates the watch as described below.

Watch delivery is bounded: the server buffers at most 32 unacknowledged updates per watch. A watch
that exceeds its buffer, exceeds its acknowledgement deadline, loses authorization, or fails
snapshot delivery is terminated explicitly: the server sends `StateStoreWatchClosed` naming the
watch and reason, then accepts no further updates or acknowledgements for that watch ID. A quiet
watch is healthy only until such a signal arrives; an idle client whose authorization is revoked
learns about it through this close, not through a gap that never comes. The close notification
uses the same bounded outbound queue as other notifications: if it cannot be enqueued because the
queue is full, the server closes the control channel instead, and the client treats channel
closure as termination of all its watches. After any termination the client must re-watch rather
than assume continuity. `UnwatchState`
stops updates and returns `StateUnwatchResult`; it is harmless to unwatch a client-local already
closed watch only when the server still recognizes its ID.
`StateStoreError.current_revision` is populated only for `CONFLICT`; all other errors omit it so
authorization failures do not leak entry revision information.

The standard orchestration schema is `keeppeek.media-intent.v1`. One key represents one desired
action and uses a stable source ID, logical stream ID, optional exact variant or output profile,
role (`publish` or `subscribe`), desired boolean, priority, and requested recording mode for a
publish intent. `recording_mode` is required when role is `publish` and is copied to the eventual
nonzero `StartPublication.recording_mode`; target publication capability and server policy remain
authoritative. It names stable identities only; a worker resolves current source-session IDs from
`ServerCapabilities` before sending `Subscribe` or `StartPublication`. Consumers use an intent as
input to normal media commands, then publish their observed result separately if needed. They never
assume that an intent means a stream is active or authorized.

Generic namespaces accept only approved schemas, currently just `keeppeek.media-intent.v1`; any
other schema is rejected with `SCHEMA_INVALID` after authorization, so rejected documents never
reach persistence. A valid intent requires `role`, `desired`, `source_id`, and `media_kind`
(`audio` or `video`); `recording_mode` (`inherit`, `disabled`, or `required`) is required for
`publish` and forbidden for `subscribe`. Optional `stream_id`, `variant_id`, `output_profile`,
finite `priority` between 0 and 1,000,000, and a `parameters` object are allowed and nothing else
is. Identifier strings hold at most 128 characters without control characters. Service-specific
parameters are rejected until registered per-service validators exist: only an absent or empty
parameters object is accepted, so shapes like `vendor.api_key` or credential-bearing URLs cannot
enter state documents. There is no field that can carry credentials, media bytes, SDP, or logs.

For example, a transcode coordinator can write a desired `browser-h264-720p` publication under a
service namespace; a transcoder watches it, starts or stops the actual publication, and viewers
watch corresponding subscription intent. The actual output becomes usable only after KeepPeek
advertises its variant in `ServerCapabilities`. Similarly, a group client may store its preferred
group or local mute preferences, but membership and permission remain in
`GroupState` and are never inferred from shared state.

## Subscriptions

Each `Subscribe` command requests exactly one media stream, data feed, or event feed by setting
`Subscribe.media_subscription`, `Subscribe.data_subscription`, or
`Subscribe.event_subscription`. The server replies with `Ok` using the same `request_id` and an
embedded `SubscriptionResult` containing the exact opaque RTP MID, data routes, media-data
binding, or event-attachment routes it established. A rejected subscription returns `Error` with a
`SubscriptionError` naming the requested subscription and a fixed `SubscriptionErrorCode`.
`Unsubscribe` removes one or more existing subscription IDs and receives
an `Ok` or `Error` response using the same request ID.

A second `Subscribe` that reuses an active `subscription_id` atomically replaces that
subscription. The replacement must keep the same target kind: a media subscription stays a
media subscription for the same `(source_session_id, MediaKind)`, a data subscription stays a data
subscription for the same source session, and an event subscription stays an event subscription.
An audio replacement must retain its source variant and delivery transport. To change either,
unsubscribe the existing audio subscription and wait for the acknowledgement before subscribing
to the new variant or transport. A successful replace keeps the existing RTP MID when transport
and media kind still match.
Compatible media-data subscriptions keep their binding unless the viewer changes or clears
its timing preview. That change assigns a fresh opaque binding for each affected reliable
audio or video subscription. When a new binding is required, KeepPeek releases the old one
atomically on success or returns `Error`. The previous variant selection ends at replace. A failed replace
leaves the existing subscription and `StreamId` ownership unchanged. A successful `Unsubscribe`
releases its RTP `StreamId` for a later subscription.

A video subscription's `video_quality` defaults to `auto` when omitted because
`VIDEO_QUALITY_AUTO` is the protobuf zero value. `auto` lets the server select and later change
the rendition of an automatic subscription. When a source has three or more ordered simulcast
renditions, auto initially uses a middle rendition. `high` requests the highest-ranked variant
and `low` requests the lowest-ranked variant advertised for that stream. `keyframe_only` requests
the lowest-ranked variant and sends only IDR keyframes at most once per second for low-bandwidth
previews. The server rejects a
manual selection it cannot satisfy with `Error` and a
`SubscriptionError` using `SUBSCRIPTION_ERROR_CODE_VIDEO_QUALITY_UNAVAILABLE`.

For fast initial paint, KeepPeek continuously caches the latest substream keyframe for each camera.
Main-stream keyframes are never camera previews. A new RTP video subscription starts on the
substream when one exists: it first writes the cached substream keyframe when available, waits for
a live substream keyframe to establish a contiguous GOP, and only then may switch to the requested
main-stream variant. If a high/main request encounters a known substream codec that was not
negotiated on the assigned MID, it skips the unusable preview and arms the live main stream instead.
A camera without a substream starts directly from a live main-stream keyframe. Preview delivery
does not change `selected_variant_id`. After the subscription response, KeepPeek sends an ordered
`SubscriptionStreamState` naming the initial active variant, and sends another after every live
keyframe handoff. Clients use that notification for the currently rendered variant while treating
`selected_variant_id` as the requested destination. Every source handoff continues on the same
monotonic RTP presentation timeline and discards delta frames until the new source supplies a
keyframe.

An empty `MediaSubscriptionRequest.variant_id` lets KeepPeek select a compatible advertised variant
using negotiated codec support, requested transport, and video quality. A nonempty variant ID
requests that exact variant and requires `video_quality: AUTO`; KeepPeek never substitutes a
different variant. Missing or transport/codec-incompatible variants return
`SUBSCRIPTION_ERROR_CODE_VARIANT_NOT_FOUND` or
`SUBSCRIPTION_ERROR_CODE_VARIANT_INCOMPATIBLE`. Every successful media subscription returns the
exact `selected_variant_id` and resolved `selected_lineage` in `SubscriptionResult`. Audio and
video results with the same `source_session_id` share one presentation timeline. An exact variant
binding is immutable until that subscription is replaced or unsubscribed. Changing quality or
variant therefore uses a replace `Subscribe` with the same `subscription_id`. An invalid
exact-variant plus manual-quality combination returns
`ERROR_CODE_INVALID_REQUEST`.

### Self-subscription

A WebRTC publisher subscribes to its own media exactly as another authorized client does. It
reads `self_source_session_id`, waits until its publication is `ACTIVE` and the complete
`ServerCapabilities` snapshot advertises the variant, then sends a `MediaSubscriptionRequest`
with that source session, media kind, and optional exact variant. KeepPeek performs the ordinary
visibility, authorization, codec, bandwidth, and receive-`StreamId` checks. On success,
`SubscriptionResult.rtp.mid` or `media_data.stream_binding_id` maps the published media identity
back to a local receiver.

Self-subscription is not an in-process shortcut and does not reuse the send `StreamId`. RTP needs
a separate compatible `recvonly` `StreamId` from the same offer. It can therefore fail with the
same capacity errors as any other subscription. The subscription participates in normal demand,
congestion control, recording independence, teardown, and lineage checks. In particular, a
transcoded publication may not use a subscription to its own output as an input because lineage
cycle validation still rejects that graph.

RTP receive capacity is fixed by the client's initial offer. KeepPeek parses every accepted
`recvonly` audio or video section into a session-local `StreamId` record containing its exact MID,
media kind, and negotiated codecs. The client offers only the `StreamId` values it is prepared to
use, within the 256-RTP-section session limit. An RTP subscription that has no unassigned
`StreamId` with the matching kind and a compatible negotiated codec returns
`SUBSCRIPTION_ERROR_CODE_RTP_MID_UNAVAILABLE`. There is no SDP renegotiation to add `StreamId`
values.
An audio or video `MediaSubscriptionRequest` sets `requested_delivery_transport` to a transport
advertised by the selected variant. For RTP, that variant's codec must also be compatible with
the codecs negotiated on the assigned MID.

For RTP delivery, `RtpDelivery.mid` is the exact opaque string from the client's offer. KeepPeek
does not parse it as a number or infer media identity from it. A browser client resolves the
delivery through the `RTCRtpTransceiver` whose read-only `mid` property equals that string; a
native client performs the same lookup in its local `StreamId` registry. Clients maintain explicit
`subscription_id -> StreamId` and `StreamId -> receiver` mappings. Source-session, media-kind,
and variant relationships come from the request and `SubscriptionResult`, never from MID spelling
or order.

One RTP receive `StreamId` belongs to at most one active subscription. KeepPeek never changes that
binding without a successful replace or unsubscribe operation, and never assigns a released
`StreamId` to a later subscription without returning the new mapping in that subscription's
result. For media over data channels, an audio or video subscription requests either
`DELIVERY_TRANSPORT_RELIABLE_DATA` or `DELIVERY_TRANSPORT_UNRELIABLE_DATA`. The server returns
`MediaDataDelivery` with the binding ID, selected codec, complete format configuration, revision,
and channel. It rejects an unavailable or incompatible media transport rather than silently
choosing another one.

The server sends `ConnectionUpdate` with a newly allocated even request ID whenever its connection-health state
changes. `CONNECTION_STATE_LIMITED_CONNECTIVITY` means that connectivity between the client and
KeepPeek cannot currently sustain all requested streams or qualities. Every update carries the
server's current bandwidth-estimation result in `available_bitrate_bps`.

Before sending `LIMITED_CONNECTIVITY`, KeepPeek may lower only automatic video subscriptions
whose `variant_id` is empty. Exact-variant subscriptions, origin `GROUP` subscriptions, and
subscriptions named as publication inputs are not retargeted. If the remaining demand is still
above the estimate, KeepPeek sends `subscription_update_required: true`. The viewer then
chooses which individual subscriptions to remove or replace; KeepPeek does not choose which
streams the viewer gives up and does not silently change an exact binding. A viewer uses the
advertised `available_bitrate_bps` as its current delivery budget when making that decision.

`CONNECTION_STATE_HEALTHY` reports recovery and sets `subscription_update_required: false`. The
viewer can retrieve the server's complete transport metrics through `GET /metrics` when it needs
diagnostic detail.

### Live quality diagnostics

`SubscriptionResult.live_quality` and `SubscriptionStreamState.live_quality` optionally carry
`LiveQualityDiagnostics` for a native live video subscription. Existing clients can ignore this
message. An absent message means diagnostics are unavailable, including when an older server
does not implement them. It does not mean the connection has zero capacity.

`session_bandwidth_bps` is the latest transport-wide bandwidth estimate for this WebRTC session.
An absent value means no transport-wide estimate exists. An explicit zero is a known zero
estimate. MID-scoped REMB feedback can cap its own track but cannot establish session capacity.
The estimate persists for the owning connection: str0m can omit unchanged estimates, so event
age alone does not prove that feedback expired. A new session starts without an estimate.

`allocated_bitrate_bps` is the network budget assigned to this native RTP Auto subscription
after fixed video and audio reservations. It is absent for manual or fixed-delivery subscriptions
and for a camera with only one available variant.
Its explicit zero means no capacity remains for this Auto track. Session estimates are not
independent budgets that every camera can spend. Neither field measures received payload bitrate,
decoder capacity, captured-frame alignment or capture-to-display latency.

`active_variant_id` identifies the source currently admitted by the keyframe gate and is empty
until a live keyframe is admitted. It does not prove that the client decoded or displayed a frame.
`pending_variant_id` is empty unless a replacement is armed. The result's existing
`selected_variant_id` can identify a requested target before its first keyframe becomes active;
clients use diagnostic active/pending identity for runtime status. Clients must not infer Main
or Sub from an unfamiliar variant ID.

`selection_reason` reports manual selection, fixed delivery, missing bandwidth evidence,
insufficient bandwidth, stable selection, upgrade/downgrade hold, waiting for a keyframe, a single
available variant, or an unavailable alternative. Unknown enum values and `UNSPECIFIED` mean
the selection reason is unavailable. A reason is diagnostic evidence, not a new controller input.
Clients preserve the user's explicit quality choice and do not start a second adaptation loop.

Automatic H.264 source changes require a known compatible profile in the cached candidate and
the live keyframe that admits the handoff, including negotiated packetization mode. An unknown or
incompatible candidate remains unavailable while the current source stays active. Ordinary
startup and explicitly requested delivery retain the writer's existing unknown-profile behavior.

Diagnostic state is scoped to the subscription and its owning connection. Clients discard it
on unsubscribe, replacement, disconnect or source removal. Periodic diagnostic snapshots are
coalesced to at most one per second per subscription; an actual keyframe source switch can
add its existing immediate stream-state notification. All notifications use the existing
bounded control queue. Reliable media-data delivery remains fixed and reports that limitation.

Data channels have no protocol-level count limit. A `DataSubscriptionRequest` identifies the
source with `source_session_id` and supplies one `DataPayloadRoute` for each
wanted payload type. Each route maps one `payload_type` to either
`DATA_CHANNEL_KIND_RELIABLE_DATA` or `DATA_CHANNEL_KIND_UNRELIABLE_DATA`. The server returns the
accepted routes in `DataSubscriptionDelivery` and sends each payload on its routed data channel.
It either accepts the requested channel route or rejects that payload subscription; it does not
silently reroute a payload to the other data channel. A payload type appears at most once in one
data subscription.

Payload types are not globally unique. Multiple sources can emit the same `payload_type`; every
`DataPayloadFrame` includes its `source_session_id` and payload type so receivers distinguish
payloads by source session. Each generic data payload is carried as a
`Message.data.payload` value.

### Event subscriptions

An `EventSubscriptionRequest` identifies the subscription, selects stable source IDs, media kinds,
and event types, and requests zero or more attachment routes. An empty source list matches every
source, including newly connected sources. Empty media-kind and event-type lists match every
event. A nonempty media-kind filter excludes events without a matching `media_kind`. The event
envelope itself always uses reliable `control-channel`; each attachment
route selects `reliable-data` or `unreliable-data` for one advertised attachment-type and
content-type pair.

KeepPeek returns every accepted route in `EventSubscriptionDelivery`. It rejects an unavailable
source, event type, attachment, content type, or channel instead of silently widening a filter or
changing a route. A subscription with no attachment routes receives structured event envelopes
without binary attachments, which is sufficient for a text-only forwarder.
`backfill_end_timestamp_ms` is an exclusive event-time catalog boundary captured after the live
subscription becomes active. A stored timeline query ending at that boundary covers matching
events committed before activation; matching events committed afterward are delivered live even
when their source timestamp is older than the boundary.

For every matching event, KeepPeek sends one `Event` with the event subscription ID, active
source-session ID, stable source ID when available, globally unique event ID, event type, start
and optional end time, origin, optional media kind, confidence, bounding box, zone, text, and
extensible structured payload. `revision` starts at one and increases whenever the same event is
updated, closed, or gains attachments. A receiver ignores payload fields it does not understand
but retains the typed envelope fields when forwarding or storing the event.

`Event.attachments` is the complete attachment snapshot for the event revision and the
subscription's accepted routes. Each descriptor has a stable attachment ID, logical type,
content type, optional byte length, zero-based ordinal, optional capture timestamp, and optional
caption text. A simple motion event normally has one JPEG descriptor at ordinal zero. A story
event has one descriptor per JPEG; ordinals define display order, while per-image timestamps
preserve capture timing. Attachment IDs, rather than filenames, are the correlation and
deduplication keys. For a nonzero advertised `maximum_count`, the number of matching descriptors
must not exceed that maximum, and it must never be less than `minimum_count`.

Each requested attachment is carried as one or more `Message.event.attachment` values. A single
`EventAttachmentChunk` carries every attachment transfer in this API; its `context` names the
`subscription_id` for live fanout, the `publication_id` for a client publication, or the
`query_id` for a stored timeline result. All chunks
of one attachment have the same context, event, attachment, type, content type,
event revision, sequence, ordinal, timestamp, and nonzero `chunk_count`; `chunk_index` runs from
zero through `chunk_count - 1`. The receiver concatenates chunks in index order and discards the
complete attachment if a chunk is missing, duplicated, out of range, or inconsistent. `sequence`
starts at one and increases once per complete attachment within an event subscription. Every
chunk's `revision` must equal the corresponding `Event.revision`.

Consumers select and present these descriptors according to the shared
[event presentation policy](../docs/event-presentation.md). In particular, image availability does
not change canonical attachment identity, and bounding boxes are drawn only in the coordinate
space named by `bounding_box_attachment_id`.

Control and binary channels are not mutually ordered. An attachment can arrive before its
`Event`, so clients buffer it by subscription ID, event ID, and attachment ID until the
descriptor arrives. Reliable attachment delivery is appropriate for MQTT, webhooks, and durable
bridges. Unreliable delivery is only appropriate when a missing image is acceptable; the event
envelope still arrives reliably.

A client acknowledges `Event` with `Ok` or `Error` using the event's even request ID. That
acknowledgement means the client accepted the envelope, not that an external broker accepted it.
A durable forwarder persists the envelope before returning `Ok` and uses stored-event timeline
queries to recover a disconnect gap.

## Event publication

`PublishEvent` is the envelope-only shorthand. Its `Event.subscription_id` and attachment
list are empty. `Event.source_session_id` is required and names the live source to publish
into; `source_id` must match that source when present. KeepPeek validates and stores the event,
then enqueues it for matching event subscriptions before returning `Ok`. A storage failure
returns `Error`; an event is never routed only from volatile state.

An event with text or binary attachments uses `EventPublicationCommand`. The publisher first
sends `StartEventPublication` with a connection-unique publication ID, requested attachment
channel, and complete `Event` snapshot. `subscription_id` is empty. `source_session_id`
targets the active source, `source_id` must match that source when present, the client-generated
event ID is globally unique, and revision one creates an event. A later revision must be greater
than the stored revision for that event. A present `media_kind` must be available on the target
source session, and the event type must be advertised as accepted for that source.
KeepPeek records the canonical origin as `KEEPPEEK` for service-produced detections rather than
trusting a client-supplied camera origin. A revision conflict returns
`EVENT_PUBLICATION_ERROR_CODE_REVISION_CONFLICT` with the current stored revision.
Descriptor counts outside an advertised minimum or maximum return
`EVENT_PUBLICATION_ERROR_CODE_ATTACHMENT_COUNT_MISMATCH`.

A successful start returns the complete `EventPublicationState` with status
`ACCEPTING_ATTACHMENTS`, the accepted channel, per-attachment and aggregate byte limits, and an
absolute expiration time. No event row, attachment file, or subscriber notification is visible at
this stage. The publisher waits for that state before sending any
`Message.event.attachment` chunks carrying that `publication_id`. Attachment-bearing publications use
`reliable-data` in this draft; KeepPeek rejects `unreliable-data`. A publication without
attachments may leave the channel unspecified.

Every publication attachment must match one descriptor in the start snapshot. All chunks have
the same publication ID, event ID, revision, attachment ID, type, content type, ordinal,
timestamp, and nonzero `chunk_count`; `chunk_index` runs from zero through
`chunk_count - 1`. KeepPeek rejects inconsistent metadata, duplicate or out-of-range chunks,
undeclared attachments, and size-limit violations. Complete bytes are staged outside the final
event attachment namespace. The accepted publication ID binds every binary chunk to the source
session and stream validated at start, so chunks do not repeat caller-controlled source fields.

After sending every chunk, the publisher sends `CommitEventPublication`. Because control and
binary channels are not mutually ordered, KeepPeek waits up to `wait_timeout_ms` for all declared
attachment chunks instead of assuming they arrived before the commit command. Zero requests a
server default, and every wait is capped by publication expiration. An incomplete bounded wait
returns `EVENT_PUBLICATION_ERROR_CODE_ATTACHMENTS_INCOMPLETE` while leaving an unexpired
publication active so the publisher can resend and retry. A commit at or after expiration returns
`EVENT_PUBLICATION_ERROR_CODE_EXPIRED`.

A successful commit atomically makes the event revision and every attachment durable, then
enqueues that committed revision in the event router. The response is `EventPublicationState`
with status `COMMITTED`. The router creates one subscription-specific `Event` for every
matching source, stream, and event-type filter, sets its `subscription_id`, and sends only the
attachments selected by that subscription's accepted routes. Router fanout never delays or rolls
back the catalog transaction. A disconnected or slow subscriber recovers from the stored timeline
rather than blocking the publisher.

`AbortEventPublication` removes staged bytes and returns status `ABORTED`. KeepPeek also removes
staged bytes at `expires_at_ms` and sends an unsolicited status `EXPIRED` when the connection is
still available. Publication IDs are not reusable within a connection, including after commit,
abort, or expiry. Repeating a commit for an already committed publication returns the same
`COMMITTED` state, making commit retry idempotent.

Both event ingestion paths apply bounded per-session and per-camera token buckets to protect the
server from runaway producers:

- Envelope-only `PublishEvent` rejects excess requests before storage writes with status `429`
  (`ERROR_CODE_REJECTED`). Higher-revision metadata-only `PublishEvent` updates preserve existing
  attachments and thumbnails rather than failing with `409`; stale or equal revisions and source
  mismatches remain `409`.
- `StartEventPublication` rejects excess new image publications with status `429` and
  `EVENT_PUBLICATION_ERROR_CODE_RATE_LIMITED`. Idempotent retries of an already-started
  publication ID are unaffected.

## Media over data channels

Live video always uses RTP with the AOM Dependency Descriptor header extension. Data-channel live
video (`Message.video`) is removed.

Live media over data channels carries AAC audio on `reliable-data` when RTP audio delivery is
unavailable. `MediaDataDelivery` establishes one `stream_binding_id` on the reliable control
channel with the selected `CodecDescriptor`, `MediaDataFormat`, and initial
`configuration_revision`. Every `AudioDataFrame` must arrive on the channel named by its binding.

When a server-delivered audio stream changes codec configuration, the server sends a complete
`MediaDataConfiguration` on `control-channel` with a higher `configuration_revision` before it
sends frames using that revision. A frame always includes the configuration revision needed to
decode it.

A reliable live AAC listener schedules decoded blocks from the presentation timestamps on the
active binding. A saved audio delay changes those timestamps on the first frame under the new
policy, including sources without a usable RTP timestamp. This preserves the correction when the
browser has already queued decoded audio.

Each binary SCTP message carrying live audio contains a `Message.audio.frame` value. `frame_id` is
the monotonically increasing audio frame number within its stream binding. `timestamp` is the
presentation timestamp, and `duration` is the frame duration. For AAC, `CodecDescriptor.name` is
`aac`, `AudioDataFormat.decoder_config` contains the MPEG-4 AudioSpecificConfig, and the
reassembled payload is exactly one raw AAC access unit without an ADTS header.

`VideoDataFrame` is used only inside `StoredMediaKeyFrame` for recorded replay, scrub, and review
over SCTP (`stored-media` or `stored-media-scrub`).

Large encoded access units may be fragmented across multiple data-channel messages. All fragments
of one frame have the same stream binding, frame ID, and configuration revision;
`fragment_index` runs from zero through `fragment_count - 1`. Receivers concatenate fragments in
index order. A receiver drops the whole frame when any fragment is missing, duplicated,
inconsistent, or cannot be decoded.

## Stored media

Stored media is a random-access presentation over persisted fragmented MP4, not another
`StreamKind` or codec. The MP4 remains a presentation containing its recorded audio and video
tracks. `StoredMediaCommand` adds the state that live media does not have: a stable source, an
absolute timeline, a playback cursor, a rate, a bounded delivery window, and discontinuous
seeks.

### Cursor lifecycle

`OpenStoredMedia` creates one cursor identified by the client-chosen `stored_media_id`. That ID
must be unique among the connection's active stored-media cursors and is distinct from source,
subscription, stream-binding, and HTTP session IDs. The request selects a stable `source_id`, a
stored stream (`"main"`, `"sub"`, or `"auto"`/`"recorded"`/empty when `keeppeek.stored-media-auto-stream.v1` is advertised), an absolute Unix timestamp in milliseconds, an optional exclusive end timestamp,
a mode, a media channel, and zero or more timed-data routes. A finite positive
`playback_rate` is required. When present, the end timestamp must follow the initial timestamp.

When `stream_id` selects automatic best-stream playback (`"auto"`, `"recorded"`, or empty), the
server prefers `"main"` wherever indexed and silently bridges missing `"main"` spans with `"sub"`.
When a cursor opens in `SCRUB` mode on `DATA_CHANNEL_KIND_STORED_MEDIA_SCRUB` and later switches
to `PLAYBACK` via `SetStoredMediaPlayback`, playback fMP4 delivery automatically upgrades to the
lossless `DATA_CHANNEL_KIND_STORED_MEDIA` channel.

KeepPeek answers a successful open with `StoredMediaState` using the same request ID. The initial
generation is nonzero. `requested_timestamp_ms` is the requested cursor position, while
`fragment_timestamp_ms` is the beginning of the keyframe-aligned MP4 fragment selected to decode
that position. The fragment timestamp may precede the requested timestamp. The viewer decodes
from the fragment boundary and presents the first frame at or after the requested timestamp.
KeepPeek rejects a timestamp in a recording gap rather than silently jumping to unrelated media.
A seek at or after the cursor's exclusive end timestamp is rejected with
`STORED_MEDIA_PLAYBACK_ERROR_CODE_TIMESTAMP_UNAVAILABLE`.

`SetStoredMediaPlayback` changes the cursor's playing state, forward playback rate, or mode and
returns the complete resulting `StoredMediaState`. `RefillStoredMedia` supplies the browser's
current absolute playback time. The client refills below 1.5 seconds buffered ahead, and the
server delivers toward a three-second target without exceeding `max_buffer_duration`. Refill is a
continuation of the current generation: it returns the complete state and appends initialization
and fragments with that same generation. An accepted seek or a changed recorded-audio preview
creates a new generation.
`CloseStoredMedia` releases the cursor and returns `Ok`.

When an explicit end timestamp has been fully delivered, KeepPeek returns status `ENDED` and sends
an unsolicited `StoredMediaState` notification with the same terminal state. The client does not
acknowledge notifications. It waits for every terminal-generation chunk to be appended before
calling `MediaSource.endOfStream()`.

In `PLAYBACK` mode, KeepPeek sends an initial bounded window and accepts client-paced refills while
`playing` is true. `playback_rate` controls presentation but does not enlarge the recorded-time
window. `SCRUB` must be paused. When `stored-media-keyframe-preview.v1` is advertised, each
successful SCRUB open or seek produces exactly one independently decodable `StoredMediaKeyFrame`
on `stored-media-scrub` (when `keeppeek.stored-media-channels.v1` is negotiated) or `reliable-data`.
`SetStoredMediaPlayback` can switch that same cursor to `PLAYBACK`; KeepPeek emits fMP4 without
changing `stored_media_id` (preserving the current generation after a `SCRUB` open/seek, or rotating
to a new generation when returning from `PLAYBACK -> SCRUB -> PLAYBACK` without an intervening seek).
`StepStoredFrame` addresses a paused `PLAYBACK` cursor using the non-empty logical `stream_id`
selected at open (`"main"`, `"sub"`, `"auto"`, or `"recorded"`). Older servers omit
the capability and retain the one-fragment fMP4 scrub fallback.

`StoredMediaKeyFrame` repeats its decoder-ready `MediaDataConfiguration` on every chunk and carries
one fragmented `VideoDataFrame`. The configuration and frame stream-binding IDs and configuration
revisions must match. The frame is a random-access unit at or before the requested timestamp and
is bounded to 4 MiB. H.264 uses AVCC IDR bytes with AVC decoder configuration; H.265 uses HVCC
random-access bytes with HEVC decoder configuration.

### Live audio timing

`keeppeek.live-audio-timing.v1` advertises bounded live correction for camera listeners.
`CameraSettings.live_audio` contains optional signed `default_offset_ms`, `main_offset_ms`
and `sub_offset_ms` values. Main and Sub each inherit the camera default. An absent default
resolves to 0 ms. Explicit zero disables correction at that level. Supported values are
whole milliseconds from −200 through +200. Positive values hold audio. Negative values
hold video and add the absolute offset to its presentation latency. Clients must show
that added latency before the operator applies or saves a negative offset. A saved negative
offset also delays a muted or video-only listener on the selected camera profile.

Administrator `UpdateCameraConfiguration.live_audio` replaces the complete nested settings
object under `expected_configuration_revision`. An empty object restores inheritance.
Omitting the field preserves saved live settings. A timing-only update takes effect on
current listeners without restarting camera ingestion or recording. Recorded timing,
stored playback, export and two-way audio have independent settings and lifecycles.

An authorized listener may set `SubscribeMedia.live_audio_preview_offset_ms` for a camera
audio or video subscription. Both subscriptions for a calibration preview must request the
same source profile and identical signed offset. Zero previews uncorrected timing.
Omitting the field restores configured timing. Check `SubscriptionResult.live_audio.preview`
and `applied_offset_ms` on both admitted tracks and confirm the video profile is active before showing the preview as active. A pending handover can still present the previous profile. Changing or clearing a timing preview retires the opaque reliable-data binding for each affected audio or video track. Install the returned binding and retire the previous decoder and queued frames.
`SubscriptionStreamState.live_audio` follows the actual active video profile during adaptive
handover. Audio stream-state notifications carry their own selected profile and timing,
including when adaptive video and available audio use different profiles. Preview selections last only for their subscriptions and do not change other listeners.

`LiveAudioTiming` separates saved, applied and preview timing from jitter-buffer statistics.
It reports currently held audio bytes, video bytes and encoded video frames plus cumulative
capacity and expiry drops for that camera profile across listeners. The same source counters
appear in `WebRtcSourceHealthSnapshot.live_audio` with the saved policy. A listener may hold
encoded audio for up to 250 ms and the profile shares 256 KiB of audio storage across sessions.
Identical source payloads shared by listeners count once toward the encoded bytes and frames. Each listener's allocated queue slots also count toward the byte limit, including empty slots in a partially drained queue. The listener frees the allocation when the queue empties. Video admission reserves room for both the captured payload and its shared Annex B representation, which another listener can generate at any time. Reported bytes count captured payload occupancy. Video has the same 250 ms age ceiling with at most 2 MiB and 128 encoded frames per profile.
Capacity rejects new frames. Expiry discards late frames. A codec change, backward source time,
reconnect, policy change or removed subscription invalidates its pending correction.
These limits describe the server-side hold. Transport and browser playout can add latency. Reliable AAC frames carry the original
encoded access-unit duration when the source supplies it.

### Recorded-audio timing

`keeppeek.recorded-audio.v1` advertises recorded correction and explicit playback previews when
the recording catalog is available. Clients must require this capability before offering an
initial-open override, including an unadjusted zero-offset recovery preview. This prevents older
servers from silently ignoring the additive preview field. The capability does not promise that
every recording contains compatible audio or enable live correction.

`CameraSettings.recorded_audio` exposes the supported `RecordedAudioSettings` message, including
an empty message when all values inherit. Older servers omit it. Each optional signed millisecond
value is limited to `-5000..5000`; positive values delay audio. `main_offset_ms` and `sub_offset_ms`
inherit `default_offset_ms` when absent. An absent camera default resolves to zero. An explicit
zero disables correction at that level. Values with a magnitude greater than 1000 ms warrant a
calibration warning; they remain valid.
Resolution follows the actual recorded stream, including Sub recordings used for EventBoost
main-stream review.

Administrator `UpdateCameraConfiguration.recorded_audio` replaces the whole nested settings
message. Omission preserves saved settings; an empty message removes all overrides. The existing
`expected_configuration_revision` still protects the complete settings write. Saving only this
message updates recorded-media settings without restarting camera ingress or recording writers.
Other camera changes retain their existing activation behavior. There is no global recorded-audio
default and these fields do not activate live-audio correction.

`OpenStoredMedia.recorded_audio_preview` may select `use_configured: true` or a signed `offset_ms`
override in the same range. Omission uses configured timing. `SetStoredMediaPlayback` may replace
that cursor's preview selection; omission preserves it. An empty selection or
`use_configured: false` is invalid. A changed selection increments the cursor generation, resets
its media delivery, and preserves its requested position, playing state, and rate unless the
command explicitly changes them. Preview changes never save camera settings or alter export
defaults.

`StoredMediaState.recorded_audio` and `ExportJob.recorded_audio` report `RecordedAudioTiming`.
`configuration_revision` is a fingerprint of the captured source ID and recorded-audio settings;
it is separate from the full-file revision used for settings writes. `configured_offset_ms` is the
resolved stream setting, `applied_offset_ms` is the selected correction, and `preview` identifies a
cursor override. Mapping version 1 rounds the correction to the nearest track tick, with half
ticks rounded away from zero. It clips a whole encoded sample when its corrected decode or
presentation start would be negative; it does not partially trim or re-encode that sample.

Optional `first_video_pts_us`, `first_audio_pts_us`, and `stored_skew_us` describe the uncorrected
normalized container period, using its earliest presentation time for each track and audio minus
video as the skew. They are not RTP provenance,
camera clock diagnostics, or a measured lip-sync error. Uninspected values stay absent.
`audio_present` reports whether encoded audio samples were observed in that inspected fragment
or export range; an empty declared audio track reports false. Its absence means unknown.
`clipped_audio_samples` reports complete-sample clipping when known. Source recordings, catalog
times, encoded payloads, video timing, and composition offsets remain unchanged.

Nonzero stored playback uses a common media clock anchored to the selected fragment time for
the cursor generation. Refills retain that origin; a seek or preview generation starts a new
origin. MSE clients must use `SourceBuffer.mode = "segments"` for nonzero correction, accepting
the reported state before initializing the buffer. Sequence mode can reanchor video to an audio
track's shifted end. Zero-offset delivery retains the existing sequence-mode presentation.

Corrected stored delivery is limited to two concurrent operations per server, 32 source periods, a
40-second covered video span, 64 MiB of unique source ranges and 64 MiB of encoded output per
batch, with a shared 30-second work deadline. These are work limits, not a process-memory or
latency guarantee. Unsupported codecs, discontinuous encoded audio or exceeded limits fail
explicitly. An operator may request an explicit zero-offset preview without changing settings;
the server does not silently substitute it.

Nonzero correction supports AAC samples with zero audio composition offset. A nonzero AAC
composition offset is unsupported because the time index cannot bound its neighboring-source
lookup; signed video composition offsets remain supported.

Corrected exports also fetch neighboring source audio at the selected range edges. Audio packet
presentation starts must fall inside the selected half-open video intervals after correction;
packets are not partially trimmed at the end. Neighbor lookup permits at most 32 extra periods
and 64 MiB of indexed edge ranges, with at most 512 total video/audio source periods. Exceeded
limits fail explicitly and retain the existing export worker deadlines. Zero-offset exports
retain their existing selection behavior.
Nonzero corrected exports reject overlapping indexed source periods and conflicting metadata
for the same source period; they do not merge overlapping recording files.

### MP4 and timed-data delivery

With zero applied correction, KeepPeek sends bytes already present in the recording. A
`StoredMediaInitialization` carries the exact `ftyp`/`moov` initialization range, and a
`StoredMediaFragment` carries an exact complete `moof`/`mdat` range beginning with a video
random-access sample. A nonzero recorded-audio correction remuxes only the selected bounded media
window. It does not remux an entire recording or send each encoded sample as a separate message.

`StoredMediaFragment.start_time` is the absolute recording time corresponding to the
fragment's first video presentation sample. `duration_ms` spans the fragment's recorded media
timeline. Decode and composition timestamps inside the MP4 remain in their original track
timescales; the fragment fields provide the wall-clock mapping used to align timed data.

Initialization chunks always use `reliable-data`, including when media fragments use
`unreliable-data`. Each media fragment references its `initialization_id`. KeepPeek sends the
applicable initialization in every new generation before sending its first fragment; because
different SCTP streams are not mutually ordered, a client receiving an unreliable fragment first
waits for the referenced initialization. A new initialization ID is used when the MP4 track or
codec configuration changes.

An initialization or media fragment may span multiple protobuf messages. Initialization chunks
are grouped by stored-media ID, generation, and initialization ID; their content type and
`chunk_count` must match. Fragment chunks are grouped by stored-media ID, generation, and
sequence; their initialization ID, start timestamp, duration, and `chunk_count` must match.
`chunk_count` is nonzero, and `chunk_index` runs from zero through `chunk_count - 1`. The receiver
concatenates chunks in index order and discards the complete initialization or fragment if a
chunk is missing, duplicated, out of range, or inconsistent. Fragment `sequence` starts at one
and increases within each generation. Chunks for different objects may be interleaved.

Events, detections, zones, and other metadata are not inserted into the MP4 byte range. They use
`StoredMediaTimedData` so each advertised payload type can be requested independently on
`reliable-data` or `unreliable-data`. Every payload uses the same Unix-millisecond timeline and
cursor generation as the media. Its bytes use the content type advertised by the matching
`DataPayloadCapability`. Sequence numbers increase independently for each payload type within a
generation.

Reliable delivery is appropriate for normal playback and data that must be complete. Unreliable
delivery is appropriate for replaceable scrub previews or high-rate metadata where the latest
state matters more than completeness. KeepPeek accepts the requested channel or rejects the
route; it never silently changes channels.

### Fast seeks

Each accepted `SeekStoredMedia` selects the indexed random-access fragment containing the target,
increments the cursor generation, and returns the new complete `StoredMediaState`. KeepPeek
cancels pending file reads for older generations and does not enqueue more old-generation data.
Every initialization, fragment, and timed-data message carries the generation. A client discards
any message whose generation is not the cursor's current generation, so delayed or reordered
packets can never move the visible cursor backward.

Generation filtering cannot remove bytes already queued on an ordered reliable SCTP stream. The
server therefore keeps no more than the accepted `max_buffer_duration` ahead of the playback
cursor, measured in recorded media time rather than wall-clock drain time. Zero in
`OpenStoredMedia` requests a server default, and the complete state response reports the accepted
value. A playback-rate change does not change this recorded-time bound. For the lowest seek
latency during continuous dragging, a viewer uses paused `SCRUB`, coalesces seeks to the latest
target, decodes the reliable keyframe when supported, then switches the same cursor to `PLAYBACK`
when the position settles.

The storage lookup for an open or seek uses the recording catalog's time index and
keyframe-aligned fragment byte ranges. It must not scan or remux the entire recording. Lookup and
any recorded-audio remux work use the selected bounded media window rather than recording duration.

### Timeline queries

`QueryStoredMediaTimeline` searches indexed availability, events, and timed data without opening
a playback cursor or reading MP4 bytes. It names zero or more stable source IDs, a half-open time
range, wanted generic payload types, a result channel, and an optional availability bucket
duration. An empty source list selects every advertised stored-media source, enabling one unified
all-camera timeline query. Zero bucket duration requests exact contiguous availability ranges; a
nonzero duration permits the server to coalesce availability into buckets for a lower-cost
overview. `omit_availability` skips recording-range lookups when a caller needs only events or
timed data; it defaults to false so existing timeline clients retain availability results.

The `events` submessage is presence-sensitive. Omitting it requests no event records. An empty
`events` message requests every event that overlaps the time range, while nonempty `event_types`
limits the result to those types. `include_attachments` controls only binary transfer; it never
changes which event records, text fields, or attachment descriptors are returned. Events without
an end timestamp are treated as point events at their start timestamp for range matching.

Stored results reuse the same `Event` message as live delivery, so a client parses one event type
for both paths. Its `source_session_id` and `subscription_id` are live-delivery fields and are
absent in a stored result. Results form one catalog snapshot and are ordered by start timestamp
and then event ID across pages. The catalog bounding-box order `[x, y, width, height]` maps
directly to the four named `EventBoundingBox` fields. An event's `attachments` descriptors state
what KeepPeek can return for it, so no separate availability flag is sent; internal filenames and
filesystem paths are never sent.

KeepPeek first returns `Ok.stored_media_query_delivery`, then emits numbered
`StoredMediaQueryPage` messages on the accepted binary channel. Pages carry recording
availability, typed event records, and matching generic metadata payloads. Event information is
emitted before any requested attachments so binary transfer cannot delay rendering the event list
on `reliable-data`. The same emission order is not an arrival-order guarantee on
`unreliable-data`; clients group and reorder those messages by query ID, type, and sequence.

When `include_attachments` is true, KeepPeek follows the pages with `EventAttachmentChunk`
messages carrying the query ID as their context, one attachment transfer per available
attachment. A motion event can produce one message sequence; a story event can
produce several, correlated by event revision and attachment ID and ordered by ordinal. An
attachment may be split across messages with the same query
ID, event ID, event revision, attachment ID, sequence, ordinal, and timestamp; `chunk_index` runs
from zero through `chunk_count - 1`, and the receiver concatenates chunks in index order.
`sequence` starts at one and increases once per complete attachment, not once per chunk.

One `StoredMediaQueryEnd` follows the pages and attachments. `page_count` and `attachment_count`
report the
total numbers of pages and complete attachments, allowing a receiver to detect missing data. A
valid query with no matching availability, events, or payloads succeeds with both counts set to
zero; an empty result is not an error. Results come from the catalog indexes, and querying a long
timeline must not open each recording file. Only requested attachments require thumbnail file
reads.

`CancelStoredMediaTimelineQuery` stops new page and attachment emission, then is a fire-and-forget notification;
messages already in flight may still arrive. Clients use a new query ID when a pan, zoom, or
filter change supersedes a previous query and discard every page, attachment, or end message for a
cancelled ID.
Reliable delivery gives a complete ordered result and should be used to fetch all events. On
unreliable delivery, sequences and final counts expose loss; a client that needs an authoritative
result repeats the query on `reliable-data`.

### Clip exports

The `keeppeek.media-export.v1` capability enables `ExportCommand`. `CreateExportJob` selects one
stable camera source, `main` or `sub`, and a half-open stored-media range of at most two minutes.
KeepPeek rejects longer ranges rather than silently trimming them. The UI applies the same limit
when creating or moving export handles.

Each successful job remuxes the selected fragmented-MP4 ranges into a separate `.mp4` file under
the long-term storage `.exports/<job-id>/` directory; it never modifies a recording. The filename
has the filesystem-safe camera name and exact UTC range:
`Front-Door_2026-08-22T14-30-00-000Z_to_2026-08-22T14-32-00-000Z.mp4`.
`ExportJob.file_name` returns this basename for downloads. Job IDs keep repeated exports of the
same camera and range in separate directories.

Exports preserve source codecs without re-encoding. Each new job captures the configured
recorded-audio timing and reports it in `ExportJob.recorded_audio`; a cursor preview cannot change
that snapshot. Retry keeps the original snapshot after offset changes. If camera changes resolve
the request to a different recording stream, Retry rejects it before retiring the old attempt;
create a new job instead. Legacy jobs
without this metadata keep source timing and report unknown timing rather than inferring the
current configuration. Nonzero corrections change only exported audio decode timestamps and may
clip complete leading samples as described above. Missing recording intervals
produce `PARTIAL` unless `allow_partial` permits exporting the available portions. Ready artifacts
include their byte count and SHA-256 digest, expire after 24 hours, and can be downloaded only on
`reliable-data`.

## Event search and encoded previews

The `keeppeek.event-search` capability enables `EventSearchCommand`. It searches durable event
metadata without opening a playback cursor and fetches selected immutable media bytes separately.
The `keeppeek.event-search.advanced.v1` capability enables `QueryEvents.advanced` boolean AST
expressions and owner-scoped saved-search operations (`ListSavedEventSearches`, `SaveEventSearch`,
`DeleteSavedEventSearch`). The `keeppeek.event-search.semantic.v1` capability advertises
model-versioned semantic and hybrid ranking when compatible semantic search is available.
Search result messages always use `reliable-data`; encoded object chunks use the explicitly
requested data channel.

`ReplaceEventSearchTerms` names the event's stable source and replaces producer-supplied
`FACE_NAME`, `OBJECT_CLASS`, and `TEXT` terms for one event. KeepPeek rejects attempts to mutate
`EVENT_TYPE`, which it maintains from the durable event record. Terms are whitespace-normalized
and matched case-insensitively by prefix. `SetEventSearchEmbedding` likewise names the source and
creates or replaces one dense embedding under its model ID and optional `model_version`,
`producer_id`, `event_revision`, and `created_at` provenance metadata. Legacy embeddings without
`model_version` or `producer_id` remain supported and report unknown provenance rather than
fabricating metadata. `DeleteEventSearchEmbedding` removes stored embeddings for an event matching
the requested `model_id` (and `model_version` when set).
The producer owns embedding generation. KeepPeek never compares vectors with different model IDs,
model versions, or dimensions, and never returns raw embedding vectors in search results or
diagnostics.

`QueryEvents` has exactly one `search`: `EventTextSearch` for structured prefix matching,
`EventSemanticSearch` for exact cosine ranking, `EventMetadataSearch` for flat composable filters,
or `EventAdvancedSearch` for versioned bounded boolean AST expressions (`expression_version = 1`)
with optional hybrid `EventSemanticRanking`. Advanced expressions support nested `AND`, `OR`, and
`NOT` over indexed predicates (camera, group, event type, origin, zone, missing zone, confidence
threshold, missing confidence, image presence, absolute UTC time range, indexed text prefix,
workflow review/bookmark state, embedding producer, and embedding model) within the
caller's authorized camera scope and UTC window. Expressions are bounded to depth 8, 64 nodes, 64
values per list, 16 KiB total text, and bounded candidate scan limits. When `semantic` is included,
authorized structured predicates narrow candidates before exact cosine ranking, `minimum_score` is
applied before top-K selection, and deterministic ordering uses descending score, descending start
timestamp, and ascending event ID.

`EventSearchQueryEnd` returns `normalized_summary` for advanced queries, `semantic` provenance
(`model_id`, `model_version`, `producer_id`, `dimensions`, `score_interpretation`,
`minimum_score`, actual searched interval, `candidate_count`, and `candidates_truncated`) when
semantic ranking ran, and bounded `diagnostics` (`plan_category`, `estimated_candidates`,
`scanned_candidates`, `wall_time_ms`) for Administrators only without exposing SQL, paths, secrets,
or raw vectors.

`ListSavedEventSearches`, `SaveEventSearch`, and `DeleteSavedEventSearch` manage owner-scoped saved
searches stored in `config.toml` with compare-and-swap `expected_revision` concurrency control and
return `Ok.saved_event_search_result`. Remote principals must leave `local_workspace_id` empty;
trusted-local callers supply their workspace UUID. Records with unsupported `expression_version`
values remain readable with `unsupported_draft_json` and `editable = false`. Deleted or unauthorized
camera and group references are reported in `tombstoned_references` rather than silently widening the query.

`QueryEvents` selects an optional stable source, one logical stored stream, a half-open time
interval, a bounded result page, and a preview interval. Omitted
preview durations use five seconds before event start and ten seconds after event end. Their sum
cannot exceed 60 seconds. Every search is limited to 31 days. Page size defaults to 50 and is
capped at 128. New clients leave the deprecated `offset` at zero and pass the opaque `page_token`
from the preceding page.

A successful query first returns `Ok.event_search_delivery`, then one
`Message.event_search.result` per hit and one `Message.event_search.query_end`. Results are ordered
by the selected search mode and numbered from one within the page. `next_page_token` is present
only when another page exists. A token binds the query and its event/embedding snapshot, so events
inserted between pages neither shift nor duplicate the original result set. Clients repeat the
original page size and preview durations. If an existing event in the snapshot has its terms,
embedding, or end time changed, KeepPeek rejects the token with `ERROR_CODE_REJECTED` instead of
returning an inconsistent page; the client restarts the query. Each hit contains event metadata and zero or more
`EventSearchKeyframe` descriptors whose GOPs overlap its preview interval. A descriptor contains
stable source, stream, recording, and fragment identities but never a path or byte offset. Empty
keyframes mean matching event metadata remains available while its recorded media is unavailable.
`keyframes_truncated` reports the 60-second or 64-descriptor preview bound.

Semantic search ranks at most the 10,000 most recent compatible embeddings in the requested
source/time snapshot. `candidates_truncated` reports when older matching embeddings were outside
that bounded candidate set. Search runs on a catalog connection separate from recording writes.

`FetchEventSearchMedia` accepts at most 64 descriptors copied into `EventSearchMediaObject`
references. Every reference has a client correlation ID and requests exactly one representation:

- `ENCODED_KEYFRAME` returns the indexed AVCC/HVCC sync sample. Its content type identifies H.264
  AVCC or H.265 HVCC framing.
- `FMP4_INITIALIZATION` returns the exact `ftyp`/`moov` range required by its recording.
- `FMP4_GOP` returns the complete indexed `moof`/`mdat` fragment beginning at that keyframe.

Every chunk repeats the source video's decoder configuration. `codec` is a complete RFC 6381
identifier, `width` and `height` are coded dimensions, `decoder_config` is the raw
`AVCDecoderConfigurationRecord` or `HEVCDecoderConfigurationRecord`, and `nal_length_size`
describes each NAL-unit prefix in an encoded-keyframe payload. A WebCodecs client passes `codec`,
the dimensions, and `decoder_config` as `VideoDecoderConfig`, reassembles the object's payload,
then submits it as an `EncodedVideoChunk` with type `key`. The decoder configuration remains
available on fragmented-MP4 representations but is not needed by a MediaSource consumer.

KeepPeek resolves each stable reference against cataloged source and logical-stream identity.
Rows created before stable identities were recorded may use the configured legacy storage label
as a fallback; a later label change does not invalidate identified archive rows. Clients cannot
supply paths or ranges. A transfer is limited to 64 objects and 32 MiB. Success returns
`Ok.event_search_media_delivery`, followed by one or more
`Message.event_search.media_chunk` values per object and a reliable
`Message.event_search.media_end`. Chunk index begins at zero, chunk count is nonzero, and every
chunk repeats object ID, recording/fragment identity, representation, content type, and complete
byte length. KeepPeek orders requested initialization objects before keyframes and GOPs and always
sends initialization over `reliable-data`. Receivers reject an object whose chunks are missing,
duplicated, out of range, or inconsistent.

`CancelEventSearchQuery` and `CancelEventSearchMedia` remove unsent messages from their connection's
outbound queue. Messages already handed to SCTP may still arrive, so clients discard them by query
or transfer ID. Background workers observe cancellation between media chunks, and queued worker
messages remain cancellable until a FIFO completion marker is drained. Cancellation succeeds
without a typed response payload. An accepted operation that later fails emits reliable
`Message.event_search.error` with its query or transfer ID.
Canceled work remains charged against the per-session and global task limits until its worker has
stopped. A bounded worker channel and bounded session byte queue propagate data-channel
backpressure instead of accumulating transfer bytes in memory.

## Media publishing

Clients use `PublicationCommand` to start or stop audio and video publications, and
`PublicationState` reports the resulting delivery assignment or rejection. `StartPublication`
targets an existing media stream through `(source_session_id, kind)` and proposes a
connection-unique publication ID plus a variant ID unique within that media stream. The source's
`MediaPublicationCapability` must accept the kind, codec, and publication transport. A conflicting
variant ID or exhausted variant limit is rejected rather than replacing an active publisher.

An RTP publication also sets `StartPublication.rtp_mid` to the exact opaque `StreamId` of one
`sendonly` section from the client's accepted offer. KeepPeek validates that the `StreamId`
exists, matches the publication's audio or video kind, negotiated the requested codec, and is not
owned by another publication. An unknown MID returns `PUBLICATION_ERROR_CODE_RTP_MID_NOT_FOUND`;
a `StreamId` with the wrong kind, direction, or RTP compatibility returns
`PUBLICATION_ERROR_CODE_RTP_MID_INCOMPATIBLE`; and an already bound `StreamId` returns
`PUBLICATION_ERROR_CODE_RTP_MID_UNAVAILABLE`. A data-channel publication leaves `rtp_mid` empty.
The accepted `PublicationState.rtp.mid` echoes the exact bound value.

Every publication supplies a complete codec and media format, nominal bitrate, and quality rank.
Transcoded publications set purpose `TRANSCODED` and identify one or more active input media
subscriptions from the same connection. KeepPeek resolves those
subscription IDs to concrete variant lineage, rejects unknown inputs and recursive ancestry with
`PUBLICATION_ERROR_CODE_LINEAGE_INVALID`, and exposes only the resolved lineage in capabilities.
Each input must be an immutable exact-variant subscription. Resolution, cycle validation, and
publication reservation occur atomically at start, so a capability change cannot insert a cycle
between validation and ownership. This prevents a transcoder from consuming its own output,
directly or through a longer cycle.

One publication produces one concrete variant. Every media variant in a source session must use
that session's normalized presentation timeline. Separate audio and video publications preserve
compatible input presentation timestamps when they belong to the same source session. An attempt
to publish media with an incompatible timeline returns
`PUBLICATION_ERROR_CODE_TIMELINE_CONFLICT`. A publisher uses a new variant ID when changing codec,
resolution, channel layout, or lineage. Bitrate changes that do not alter decoder configuration
can remain within the same variant.

Every `StartPublication` sets a nonzero `recording_mode`. `INHERIT` accepts the target source's
configured recording policy; `DISABLED` requests live-only delivery; `REQUIRED` requires durable
recording for this publication. `UNSPECIFIED` is invalid and returns
`PUBLICATION_ERROR_CODE_RECORDING_MODE_INVALID`. KeepPeek rejects an incompatible request with
`PUBLICATION_ERROR_CODE_RECORDING_POLICY_REJECTED` or one it cannot currently provision with
`PUBLICATION_ERROR_CODE_RECORDING_UNAVAILABLE`. The accepted `PublicationState.recording` always
reports the requested mode and current effective status, so a publisher never infers recording
from publication success alone.

One connection can offer at most one RTP `sendonly` audio `StreamId` and one RTP `sendonly` video
`StreamId`; their MIDs have no prescribed values or relationship. The RTP video publication may
declare one to four `SimulcastLayer` RIDs; `simulcast_layers` is invalid for audio or data-channel
publications. Additional audio or video publications from the same connection use
`reliable-data` or `unreliable-data`. A multi-camera transcoder therefore uses media-data
publications for all but at most one audio and one video output, or uses separate WebRTC
connections when RTP output is required. A data-channel publication sets the matching
`PublicationTransport`; its accepted `PublicationState.media_data` provides the binding and
channel used by later frames.

A successful start initially returns `PublicationState` with status `STARTING`, the accepted
delivery binding, variant ID, and control revision. KeepPeek does not advertise the variant in
`ServerCapabilities` until it has a complete decoder configuration and a
decodable key frame for video, or the first valid access unit for audio. It then sends an
unsolicited state `ACTIVE` to the publisher and queues complete capability snapshots afterward on
each authorized connection's ordered control channel, including the publishing connection. The
publisher can self-subscribe after its replacement snapshot advertises the active variant. Other
clients discover the publication only through their ready snapshots. A guessed subscription
before advertisement returns variant not found. A startup deadline or publisher failure produces
`FAILED` and removes the binding.

`PublicationRecordingState` begins as `PENDING` when recording must be initialized. For
`REQUIRED`, KeepPeek does not transition the publication to `ACTIVE` until the configured media
is accepted by its recording path and the recording writer is ready to retain it. `RECORDING`
means future accepted frames enter the configured recording pipeline. `NOT_RECORDING` means the
publication is intentionally live-only under an accepted disabled, prohibited, or inherited
policy. KeepPeek sends an unsolicited `PublicationState` whenever recording status changes.

The readiness rule has one fixed-profile exception. A `GROUP` publication binds to its group's
pre-advertised audio or video variant, so it may become active before its first access unit
because listeners already have the exact decoder configuration and stream binding. A group endpoint
routes audio on its first valid access unit and video only after its first valid keyframe; the
`GroupState` active flags update after those gates are reached.

The variant's advertised delivery transports are computed by KeepPeek from its router and
packetizer support for the accepted codec; they are independent of the transport used to ingest
the publication. Receiving complete access units through a data channel can therefore feed RTP
viewers without another decode/encode step when KeepPeek has an RTP packetizer for that codec.

An `AudioDataFrame` or `VideoDataFrame` carries a publication or subscription binding ID, a
monotonically increasing frame ID, timestamp, configuration revision, fragment position, and
encoded payload. A video frame also marks key frames. The active stream capability or accepted
publication declares the codec and complete format for that binding. All fragments for one frame
use the same frame ID; `fragment_index` starts at zero and `fragment_count` is at least one. A
derived publisher preserves the input presentation timeline in `timestamp_us`; it does not reset
timestamps to service startup time. The first frame ID is one and frame IDs increase within the
publication binding.

The accepted media format and decoder configuration are fixed for one publication. A codec,
resolution, sample-rate, channel-layout, or decoder-configuration change stops that publication
and starts a new variant. Encoder target-bitrate changes and keyframe requests do not require a
new variant when decoder configuration remains valid. An RTP publisher must likewise stop and
start for a codec or signaling-parameter change; it cannot alter negotiated RTP configuration in
place.

`PublicationControlCapabilities` declares whether the publisher can pause, apply a target
bitrate, or force a key frame; omitted capabilities mean none are supported. KeepPeek sends only
supported controls through a monotonically increasing `PublicationControl.revision`. A nonzero
`key_frame_request_id` identifies one edge-triggered request. Retries use the same control
revision and request ID, and the publisher emits at most one requested keyframe for that ID.
Target bitrate is a shared variant encoder target, not one individual viewer's bandwidth
estimate.

`active: false` pauses frame production, removes the variant from capabilities, and stops its
current subscriptions after the control is applied. It does not create pending subscriber
requests. `active: true` returns the publication to `STARTING`; KeepPeek re-advertises it only
after fresh configuration and a keyframe or first audio access unit. Pause/resume is therefore an
administrative or server-resource control, not an implicit viewer activation handshake.

The publisher acknowledges each control with `Ok` or `Error` and sends `PublicationReport` after
applying it and periodically while active. Reports carry the applied control revision, health,
actual bitrate, queue delay, and an optional bounded diagnostic string. `DEGRADED` keeps the
variant available; `FAILED` causes KeepPeek to stop the publication, remove its capability, and
notify the publisher with `PublicationState`. Server policy bounds how long a publication may
remain degraded without valid frames; exceeding that deadline transitions it to failed.

If the recording path fails after activation, KeepPeek changes the recording status to `FAILED`
and includes a bounded diagnostic detail. A `REQUIRED` publication is immediately failed and
emits `PublicationState.status: FAILED` before removing the variant and its subscriptions rather
than silently becoming live-only. An `INHERIT` publication may remain `ACTIVE` when the source
policy permits it, but KeepPeek records the storage failure and keeps
`PublicationState.recording.status: FAILED` visible to the publisher and operators. A publisher
can stop and start a new required publication after storage recovers.

`StopPublication` or connection loss removes the variant from the next complete capability
snapshot and stops every subscription bound to it. KeepPeek does not silently bind those
subscriptions to a native or different transcoded variant. Clients that want fallback subscribe
again with an empty variant ID or another explicit variant. Publication state, report, and control
messages do not imply that transcoded media is recorded; storage policy selects live variants
independently through `recording_mode` and the target publication capability.

An RTP publication retains its send `StreamId` while `STARTING`, `ACTIVE`, or paused by
`PublicationControl`. A successful `StopPublication` returns `PublicationState` with status
`STOPPED` and then releases that exact MID for a later publication on the same connection. A
failed publication likewise releases the `StreamId` when its terminal `FAILED` state is sent.
KeepPeek never binds a different publication to the `StreamId` before one of those terminal
states, and connection loss discards the entire session-local `StreamId` registry.

## Compatibility

This is a pre-1.0 draft and its protobuf schema, channel topology, and wire rules may change
freely before 1.0. Starting with the 1.0 release, field numbers, enum values, channel IDs,
labels, and wire encodings are permanent. Later revisions add fields, messages, enum values, or
event types; they never reuse or redefine published values. Deprecated fields and enum values
remain defined and readable; removed field numbers and names are reserved rather than reused.

Implementations ignore unknown protobuf fields, unknown control-envelope bodies, unknown event
types, unknown payload IDs, unknown enum values, and unknown `Message` or nested message
subtypes when their runtime supports doing so. Unknown source events are not protocol errors.

## Named storage volumes

`RuntimeStorageConfiguration.named_volumes` (field 18) carries a
`StorageVolumeConfiguration` through the existing Administrator-only runtime settings
commands. Omission preserves the current section for older clients. A present empty
message explicitly clears drafts. Named-volume updates require a nonempty current
configuration revision. Older updates that omit the field retain their existing revision
behavior. Atomic whole-candidate persistence applies.

The configuration contains at most 32 volumes and 256 placement rules. Volume IDs use
1–64 lowercase ASCII letters, digits, `_`, or `-`; the `legacy-` prefix is reserved.
Roots are absolute paths or supported secret references. String fields, including IDs,
candidate IDs, and source/group selectors, preserve supported secret references in
requests, persistence, and responses. Validation applies to resolved values; responses
do not return those private values. Priority fits `u16`; byte caps
are positive when present, and byte thresholds fit signed TOML 64-bit integers. Source
and group allowlists each contain at most 256 distinct selectors of at most 256 bytes.

Roles are active, archive, export, thumbnail, and metadata. States are enabled, read-only,
draining, and disabled. Strategies are priority and free-space. Unknown and unspecified
enum values are rejected on writes. Rules select one source, one group, or the role
default, in that precedence order, with 1–8 distinct candidate IDs. A failed override
does not fall through to a broader rule. Fallback must be explicit. With fallback off,
only the first candidate is eligible. With fallback on, ranking considers all eligible
candidates and breaks ties by ID. Metadata placement has one global candidate and no fallback.

Volume configuration accepts enabled, read-only, draining, and disabled states. Changes
take effect after restart. Fresh installations initialize named roots and global policies
for recordings, exports, thumbnails, and metadata. Missing policies reject admission.
The runtime journals verified moves between named volumes; changing placement does not move
existing objects.

An explicit configuration update cannot remove a bound volume until effective drain is set,
owned/reserved bytes are zero, and cleanup receipts are acknowledged. Enabled running volumes
require operator drain; unbound offline volumes require disabling and restarting first.
Running archive rules and pending captured archive policies also block destination removal.
Remove the running rule reference and restart, then finish captured work before retrying.
These checks run before filesystem probes or configuration persistence. Omission still preserves
definitions; successful removal retains immutable catalog bindings and completed history.

`StorageVolumeCommand` (request field 29) is Administrator-only. Responses use
`Ok.storage_volume_result` (field 43). The operations are:

- `list`: configured volumes with online status, available bytes, owned bytes, reservations,
  configuration revision, and whether the running volume configuration matches saved settings.
- `probe`: inspect one configured root without creating directories or media files. An unavailable
  root reports offline; this is a capacity probe, not a write-permission guarantee.
- `set_draining`: set or clear the operational drain flag using the current configuration revision.
  The flag persists across restarts and configuration rebinding. Setting it immediately blocks
  new placements; existing writers and admitted moves may finish. Clearing it does not override
  configured draining or read-only state. The response is a refreshed volume list, with separate
  `configured_draining` and `operator_draining` status fields. This command does not migrate objects.
- `placement`: evaluate a prospective role/source/byte allocation without reserving it. Camera
  groups come from server configuration. Rejections explain state, role, source, or capacity limits.
- `objects`: list at most 64 authoritative objects on one volume, ordered by kind and object ID.
  Use `next_after` for another page. Pending writers and retired move sources are excluded.
- `preview_move`: capture one owned object, destination, byte count, and configuration revision.
  The server resolves camera ownership and group eligibility; clients cannot supply those claims.
- `confirm_move`: submit the preview token and unchanged configuration revision. Tokens belong
  to the requesting Administrator, expire after 300 seconds, and are limited to 64 per server.
  The token is also the durable job ID. Admission precedes notification of the existing move worker.
- `moves` and `get_move`: inspect durable job state. History pages contain at most 16 jobs and
  return `next_after_job_id`. Phases are `reserved`, `verified`, `file_published`, `published`,
  `retiring`, `complete`, and `cancelled`.
- `cancel_move`: request cancellation through the same journal. Cancellation does not imply
  rollback of an already published destination; inspect the returned job state.

- `preview_metadata`: inspect a disabled metadata-only destination without camera restrictions.
  Returns a conservative snapshot/history byte bound and explicit restart/downtime requirements.
  The preview belongs to its Administrator, expires after 300 seconds, and does not copy files.
- `confirm_metadata`: stage that preview in `config.toml` using its unchanged revision. Catalog
  and export history move together during the next service startup, before workers start.
  Current files remain authoritative until that stopped handoff; old source files are retained.
- `metadata`: report the current metadata volume, optional pending destination, restart requirement,
  and metadata configuration revision. The response identifies the current metadata owner when configured.
- `cancel_metadata`: remove a pending plan using the latest metadata status revision. Cancellation
  is available only while the running source remains authoritative, before restarting the service.

Metadata revisions include the pending handoff; use the revision from metadata preview/status,
not the general settings revision. Confirmation rechecks persisted history, capacity, authority,
and root identity. Pending state survives server restart and freezes storage-setting changes.
After a completed transfer, returning to a previous metadata volume uses a new preview and
confirmation with a new authority generation; it never reactivates the retained old catalog.
Unknown, changed, or historically conflicting roots fail without changing their bindings.

All responses are limited to 48 KiB. Volume IDs preserve configured secret references, and object
responses omit physical paths and file identities. Configuration changes, changed object locations,
unavailable capacity, or conflicting work reject confirmation. If settings differ from the running
Manager configuration, placement and new move admission require a restart. A repeated confirmation
with its original unexpired token returns the same admitted job. After a timeout or restart, query
that job ID before preparing another move. A preview never changes default placement or moves data.

## Event pre-recording

Clients must require `keeppeek.recording.pre-roll.v1` before offering event-only
mode or sending pre-recording settings. Older servers omit this capability.

`CameraRecordingMode.EVENT_ONLY` (`6`) records accepted event windows only.
`EventRecordingStream` selects `SUB` (`1`) or `MAIN` (`2`, effective default).
Unknown and `UNSPECIFIED` values are rejected on writes. `event_pre_recording_duration_secs`
is bounded to `0..30`, defaults to `0`, and enables no history allocation when zero.
The existing post-event duration remains `1..3600` seconds with default `60`.

Camera updates, default and camera patches, templates, effective configuration,
and camera settings expose `event_pre_recording_duration_secs` and
`event_recording_stream`. Optional values preserve existing settings when omitted.
Patch wrappers support set or clear; clear restores inheritance. Effective values
report configured defaults, overrides, source and runtime application status.
Existing field numbers and older client behavior are unchanged.

`RuntimeStorageConfiguration.pre_recording_stream_max_bytes` defaults to 64 MiB;
`pre_recording_global_max_bytes` defaults to 256 MiB. Both must be positive,
representable on the server platform and as a TOML signed 64-bit integer, and the per-stream limit must not exceed
the global limit. Omitted runtime updates preserve current budgets. Writes use
existing Administrator authorization, revision checks, whole-candidate validation,
and atomic configuration persistence. Camera changes use the existing source restart path when available; otherwise
the response reports that a restart is required. Memory-budget changes require
an application restart.

`CameraHealthSnapshot.pre_recording` reports typed `PreRecordingDiagnostics`:
enabled and active state, selected stream, requested and available milliseconds,
retained encoded bytes, and a bounded `PreRecordingReason`. Reasons distinguish
startup, missing keyframes, duration eviction, per-stream and global pressure,
ready history, pending replay, disabled history, malformed order, stream
discontinuity, privacy, storage pause, and writer failure. Pending replay is not
committed coverage. The diagnostic contains no media, credentials or host paths
and follows existing camera read filtering.

For EventBoost, enabled pre-roll introduces an opt-in persistence horizon of up
to the requested duration; a crash can lose that pending horizon. Event-only uses
an exclusive post-event endpoint. Replay starts with a decodable keyframe and
includes only complete audio packets inside video coverage. Repeated events
extend the current deadline. The hard history ceiling is 30 seconds.

## Local fourth-tier archive

`keeppeek.local-archive.v1` advertises the local filesystem archive implementation.
This capability is separate from the planned offsite provider contract. The first
implementation supports one mounted local destination. It does not expose cloud
providers or credentials.

`RuntimeStorageConfiguration.archive` (field 19) carries optional `ArchiveSettings`.
Administrator reads preserve supported `{secret:KEY}` references. Writes use the
existing configuration revision, whole-candidate validation, atomic persistence,
and restart activation. An omitted archive field preserves existing configuration;
disable explicitly with `enabled = false`. Bounds and defaults are documented in
the [configuration reference](../book/src/configuration-reference.md#fourth-tier-local-archive).
The configured root must already exist, remain separate from primary and metadata
roots, and match the durable target binding. Reusing a bound target ID with another
root is rejected. Configuration does not store root inode or volume ownership state.

`Request.archive_command` (field 30) returns `Ok.archive_result` (field 44).
Every action requires Administrator authorization before accessing archive state:

| Action    | Result and behavior                                                                                                              |
| --------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `probe`   | Queues one background destination probe and returns `ArchiveStatus`.                                                             |
| `list`    | Returns one page of `ArchiveJobList`, including current destination status.                                                      |
| `get`     | Returns the durable job identified by `job_id`.                                                                                  |
| `copy`    | Queues finalized recording or completed export media using a caller-generated canonical UUID job ID and catalog object identity. |
| `cancel`  | Requests cancellation of queued transfer work or a cancellable restore action.                                                   |
| `retry`   | Retries an eligible failed or cancelled job within configured attempt bounds.                                                    |
| `restore` | Queues restoration of the retained archive object to its original primary destination.                                           |
| `evict`   | Queues explicit retirement of the primary file after archive verification and current hold and reader checks.                    |

Commands never accept media paths. Copy acknowledges a durable intent; it does not
wait for transfer completion. A lost acknowledgment must be reconciled with `get`
using the same job ID. Reusing an ID for another object is rejected. List uses an
exclusive `after_job_id` cursor, defaults to 16 jobs, and accepts at most 64. The
response is bounded to 48 KiB. Internal probe jobs are not exposed as media jobs.

`ArchiveStatus.runtime_available` distinguishes a running worker from a saved draft.
`online` is the latest destination result, while `probe_pending` explicitly reports
an accepted probe that has not completed. A queued probe is not a successful test.
Clients refresh status to observe completion. Errors use fixed safe codes and do
not include filesystem roots, source paths, secret values, or raw worker errors.

`ArchiveJob` reports object identity, kind, configured target alias, state, byte
length, copy attempts, action and action attempts, safe error code, and primary-copy
state. A verified archive replica and the primary copy have independent lifecycles.
Eviction requires a separate operator confirmation or the explicit saved eviction
policy. `EVICTING` is a durable retirement intent that must reconcile; cancellation
is rejected after that intent. Failed transfers preserve visible job evidence and
do not authorize primary eviction. Queue, byte, deadline, and attempt limits bound
background work independently of recording ingestion.

Retrying a cancelled copy retains the original job and object IDs. If cancellation
cleanup is still pending, retry wakes cleanup and the job remains cancelled. A new
copy starts only after cleanup acknowledgment and fresh source-evidence validation.
Clients refresh the same job to distinguish cleanup progress from resumed copying.

Archived recording access uses the existing authorized `OpenStoredMedia`, seek,
refill, and close commands. `StoredMediaState.archive` (field 11) is true when the
accepted cursor or batch includes archived media. Clients display that archive
access and seeking may be slower. Timeline metadata remains indexed after primary
eviction, and direct local archive playback does not require a full restore first.
Existing waiting, error, seek-generation, and cancellation behavior still applies.

### Archive expiry and confirmed deletion

`keeppeek.local-archive-retention.v1` advertises these additional controls.

`ArchiveSettings.retention_days` (13) is an optional positive number of days
since durable verification. A new configuration defaults to indefinite retention.
An update that omits this field preserves the existing policy. Send
`clear_retention_days` (14) to return to indefinite retention. Setting both
fields is invalid. A legacy ready replica without a timestamp stays ineligible
for age-based removal until the local worker completes a fresh verified readback.

`ArchiveCommand.preview_deletion` (9) accepts a single explicit `job_id`, or
`retention_page` with an exclusive job cursor and a limit of 1–16 (default 16).
The age-based selection requires a configured retention period. Each page is
independent. `ArchiveResult.deletion_preview` (4) reports the target alias,
job and object IDs, byte counts, known verification times and eligibility.
The result includes the selected count and bytes and the next cursor. A retention
page with no eligible objects has an empty plan ID, revision and nonce. The client
can continue browsing with the cursor without consuming an outstanding plan.
An explicit job selection is available with indefinite retention.

`ArchiveCommand.confirm_deletion` (10) requires the same Administrator,
plan ID, revision and confirmation nonce within ten minutes. The server
rechecks the selected versions, primary catalog ownership, retention policy
and active readers. A matching repeat confirmation returns the existing batch
for the reconciliation period of 30 days. Clients can retry a lost response
with exactly the same values. Confirmation queues work for the archive
worker. The worker opens the pinned primary, checks its full SHA-256, fences
retirement and removes only the authorized archive version using a durable receipt.

Item states include `eligible`, `retained`, `verification_date_unknown`,
`restore_required`, `primary_unavailable`, `active_reader`, `preservation_hold`
and `busy`. Confirmed items progress through `queued`, `claimed`, `retired`
and `acknowledged`. Before the worker claims an item, an Administrator can withdraw its
queued deletion with `ArchiveCommand.cancel`. Withdrawal keeps both copies and returns
the item to `blocked`. Deleting it later requires a new preview and confirmation.
Disabling or replacing the target requires each queued deletion to be withdrawn or processed.
A claimed or retired item keeps its target until its durable receipt is acknowledged.
An item blocked before claiming also requires a new preview.
Each batch requires an explicit Administrator confirmation. A recording with
an evicted primary requires successful restore first. A completed export with
an expired or unavailable primary retains its archive copy.
Windows holds a read handle that excludes writers through archive removal. On Linux,
the surviving primary requires fs-verity and the immutable inode flag. An ordinary mutable Linux file,
macOS and other server platforms retain both copies. After the job reaches `acknowledged`, a Linux
filesystem administrator can verify the surviving primary's catalog identity and digest, then clear
its immutable flag with `chattr -i -- /absolute/path/to/the/verified-primary.mp4` if normal moves or
retention must resume. The file's fs-verity content protection persists. Leave the flag set while
the job is queued, claimed or awaiting acknowledgement. The job reports
`archive_primary_write_protection_required` when this prevents removal.
The catalog retains an acknowledged deletion tombstone for that recording or export.
Both automatic admission and the manual copy picker exclude its object identity.
The picker sets `ListStorageObjects.archive_copy_candidates_only` (field 3). The
catalog applies archive source eligibility before sorting and limiting the page.
The default volume inventory continues to include retained primary objects.

## Guest evidence review

`keeppeek.guest-review.v1` advertises `ShareCommand` (request tag 31) and
`ShareResult` (success tag 45). All sharing management requires Administrator and
current source/export authorization. Guest sessions do not use this channel.

| Action             | Result and bounds                                                                                                                                                                 |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `get_policy`       | Current `[sharing]` deployment policy, revision and availability; no grant secret                                                                                                 |
| `configure_policy` | Compare the expected revision and atomically persist enabled/origin settings; invalidate active guest contexts                                                                    |
| `preview_export`   | One current creator-owned Ready export, immutable artifact generation and SHA256, measured file envelope, bytes, coverage and expiry                                              |
| `create`           | Revalidate that exact preview generation/digest, then create one bounded grant and disclose its bearer URL once                                                                   |
| `list`             | UUID-ordered live pages; default 50, maximum 100; encoded pages stay below 48 KiB and may contain fewer grants; `all_creators` remains Administrator-only; no token or token hash |
| `revoke`           | Exact grant revision; durable invalidation precedes active transport cancellation                                                                                                 |
| `revoke_evidence`  | Revoke the current active grants for one immutable artifact or persistent camera identity, at most 256 in one atomic batch                                                        |

`CreateShareGrant.request_id` is a UUID used as the durable grant identity and
creation retry fence. Repeating it returns a conflict and never returns the old
secret or silently creates another link. An indeterminate result requires listing
and revoking the grant before starting a new creation intent.

Without `recording_range`, the export path grants the complete immutable MP4. Its preview reports the
measured media envelope, rounded outward to milliseconds across all emitted
tracks. It can begin before the original requested start because of codec
preroll, or end after the requested end because whole samples are retained. It must not be described as exact recording-range sharing. A
mutable export job ID is insufficient: `artifact_id` and `expected_sha256` must
still match the Ready generation. Guest admission also requires a persisted
media-envelope proof bound to that artifact, digest and byte length. Legacy
exports without captured source/owner identity or measured bounds cannot be
shared; ordinary authenticated download remains available.

`keeppeek.guest-range.v1` advertises recording-range enforcement on `preview_export` and `create`.
Range clients require this capability and send the same `ShareRecordingRange` with both commands.
Fresh range jobs set `CreateExportJob.guest_range_preparation` to true only after negotiating
this capability. The recorder checks encoded sample sizes before reading payloads and limits output writes to 512 MiB. It discards any incomplete file
and excludes unrestricted running jobs from deduplication with bounded jobs. Omitting or
clearing the field retains ordinary export behavior.
The completed-export duration uses the output presentation envelope. Range proof separately
records the outward-rounded original source extents of the emitted, unshifted samples. A completed export with an older output-only proof remains
available to completed-export clients and requires fresh preparation for an exact range.
The guard names the selected source and exact half-open Unix millisecond interval, up to two minutes.
The recorder verifies that the export request named this source and interval, that the current camera
has the captured identity, and that both the source and output extents fit wholly inside the selection.
Range previews and grant creation also verify the retained MP4 uses the guest viewer's supported
H.264 video and optional AAC audio. Codec preroll or a final sample extending past an edge makes
the range unavailable. A nonzero applied recorded-audio offset also prevents guarded sharing:
the output envelope cannot establish the original source times of corrected audio. Missing footage
can shorten the file; the preview returns its measured bounds and reports catalog gaps. A successful
grant binds the verified immutable file digest and these bounds for every guest access.

A grant lasts at most 24 hours and never later than export expiry. Evidence remains
subject to deletion, privacy and retention; sharing creates no retention hold.
The initial bounds are 256 active grants/server, 32/creator, two-minute media,
512 MiB, 128 UTF-8 bytes for display name and 512 for the optional note. Creation
must enable streaming, download, or both. Optional successful-view/download
maxima are positive integers. Stream accounting commits on first validated
positive media read; seeks in that established session reuse the view. Downloads
count separately per transfer. A partial transfer is not refunded after first
byte, including across a crash.

`IssuedShareGrant.url` is a bearer secret. It appears only in the successful
creation result, uses the configured HTTPS origin and `/share#<token>`, and must
remain only in the creator component's memory until copy/close. Never log the
response, include it in diagnostics, persist it in browser storage, or try to
recover it through list/retry. The full URL is redacted by Rust Debug formatting.

The guest handoff, status and bounded media contracts are defined separately in
[openapi.yaml](openapi.yaml). The guest cookie never authenticates normal HTTP,
WebRTC, logs, search, controls, health or settings. The public session UUID binds
each tab to its cookie; it is not a bearer credential. Opening another link in a
second tab cannot silently switch the first tab to different evidence.

## Recorded frame stepping

A recorder advertises `keeppeek.stored-frame-step.v1` when its lookup and delivery paths are
available. Send `StoredMediaCommand.step_frame` on a paused, authorized recorded-media cursor
with its current generation and a fresh step ID. The first request identifies the displayed
picture by its presentation callback's time on the stored timeline. An ambiguous timestamp
returns `AMBIGUOUS_ANCHOR`. Subsequent requests use the opaque token from the last successfully
displayed step. The token is scoped to the session, cursor, source, stream, recording and
catalog revision. A superseded token returns `STALE`.

A ready response gives the target's absolute presentation time, signed source ticks and clock
rate, stored playback time, target presentation rank, codec configuration, sample count and
total encoded bytes. The reliable data channel delivers `StoredFrameStepChunk` messages for
that step ID and cursor generation in decode order. Each access unit declares its full byte
length. All chunks before its last contain 32 KiB. The first sample is a random
access point. Presentation rank follows the evidenced picture order of the decode window.
Source timestamps can coincide even when two access units have distinct identities. For a
closed progressive H.264 GOP with single-slice pictures and type-0 picture-order counts,
the recorder can establish the order from encoded slice headers. If the
recorder cannot establish their display order, it returns `AMBIGUOUS_ANCHOR`. Give each
encoded chunk its sample's unique rank as the WebCodecs timestamp, then match the returned
VideoFrame timestamp to the target rank. Keep the source time with the sample token.

Chunk zero of each sample can carry `stored_time` and `stored_end_time` in
absolute recording time. The start comes from its MP4 presentation timestamp.
The exclusive end comes from that timestamp plus the sample’s stored duration,
converted with the track timescale. When the measured endpoints map to the same
nanosecond, the end is absent.
Later chunks omit both coordinates. Older servers can omit both on every chunk.
A client can use these bounds to probe a paused seek and confirm the selected
picture with a presentation callback before resuming playback.

One player may have one active operation and up to 32 coalesced repeats. The decoder window
is limited to 4,096 samples, 10 seconds and 32 MiB encoded, including any reorder lookahead.
The client retains at most one decoder and two output VideoFrames. The first-response deadline
is two seconds and the decode deadline is five seconds. Drops, timeouts, unsupported decoder
configurations, missing source evidence and gaps leave the displayed frame unchanged. Closing
or changing the cursor invalidates its token and pending output. At a configuration change,
the client must close the previous decoder and configure the new one before showing a frame.

## Activity analytics

A recorder advertises `keeppeek.activity-analytics.v1` when bounded event activity summaries are
available. `Request.activity_analytics_command` (field `32`) accepts four typed actions:

- `query` (`QueryActivitySummary`): Authorized for Administrators and Users, strictly scoped to
  the session's authorized cameras and principal-local workflow state. The control channel returns
  `Ok.activity_analytics_result.delivery` (field `50`) and delivers the serialized
  `ActivitySummaryResponse` over the reliable data channel (`Message.activity_analytics`, field `9`)
  in `ActivityAnalyticsChunk` payloads of at most 48 KiB each, capped at 1 MiB total. Failures are
  delivered as `ActivityAnalyticsError`.
- `cancel_query` (`CancelActivityAnalyticsQuery`): Cancels an in-flight query owned by the session
  and releases its worker slot.
- `get_status` (`GetActivityAnalyticsStatus`): Authorized for Administrators and Users. Returns
  `ActivityAnalyticsStatus` directly on the control channel, including configured site timezone,
  week-start preference, IANA tzdata version, rollup health state, generation, and row quota.
- `rebuild` (`RebuildActivityAnalytics`): Administrator-only. Starts a bounded shadow-table
  rebuild from canonical `recording_events` without modifying source events and returns
  `ActivityAnalyticsStatus`.

Query bounds are enforced server-side: UTC half-open `[start_time, end_time)` spanning at most
10 years, at most 366 returned buckets, 64 series, 64 ranked breakdown rows per dimension, 127
authorized cameras, 8 allowlisted `group_by` dimensions, 2 active queries per principal, 8 active
queries server-wide, and a 5-second deadline. Counts represent producer-reported event metadata
within current retention and authorization scope, never authoritative identity or threat totals.

`EventMetadataSearch` adds `confidence_bands` (field `10`, repeated `EventConfidenceBand`) and
`include_missing_zone` (field `11`, `bool`) so every analytics bucket and breakdown row opens an
exact server-filtered Events query without client-side full-history filtering.

## Usage reporting

`keeppeek.usage-reporting.v1` advertises `UsageReportingCommand` (request tag 33) and
`UsageReportingResult` (ok tag 51). Every action requires Administrator authorization; User and
unauthenticated sessions are rejected server-side with `REJECTED`.

- `UsageReportingCommand.get` returns `UsageReportingState`: current `configuration_revision`,
  saved category consent (`basic`, `camera_compatibility`, `feature_adoption`,
  `consented_disclosure_revision`), informed-consent disclosure metadata (`receiver_origin`,
  published schema/documentation/aggregate/receiver links, `max_retention_days = 60`,
  `aggregate_min_installations = 10`, `max_payload_bytes = 65536`, and `renewal_required` with
  `pending_renewal_fields`), and bounded non-sensitive `UsageReportingDeliveryStatus`.
- `UsageReportingCommand.update` requires a matching `expected_configuration_revision`, enforces
  that `basic` is enabled before `camera_compatibility` or `feature_adoption`, validates
  `accepted_disclosure_revision` for opt-in or disclosure renewal, atomically writes
  `[usage_reporting]` to `config.toml`, generates a dedicated telemetry UUID only on explicit
  opt-in, and immediately stops sends plus attempts bounded receiver deletion when all categories
  are turned off.
- `UsageReportingCommand.preview` builds `UsageReportingPreview` from existing authoritative
  snapshots without probing cameras/storage/network, generating a persisted UUID, or sending a
  report. `payload_json` is bounded to at most 65,536 UTF-8 bytes and matches the exact serialized
  v1 telemetry wire format defined outside `api/` in `schemas/usage-reporting/v1.schema.json`.
- `UsageReportingCommand.reset_identity` requires a matching `expected_configuration_revision`,
  rotates the dedicated telemetry UUID and proof token, queues deletion of the prior installation
  row (capped at 16 pending deletions; returns an error rather than dropping undeleted rows), and
  attempts immediate bounded receiver deletion.
- `UsageReportingCommand.delete_data` requires a matching `expected_configuration_revision` and
  explicitly retries any pending receiver deletions without starting a hidden periodic collector
  when disabled.

Delivery status and errors use closed `UsageReportingLifecycleState` and
`UsageReportingFailureKind` enums and never expose proof tokens, pending-deletion UUIDs, raw
receiver response bodies, or sensitive configuration values.

## Cloud mobile push signaling

`keeppeek.cloud-notifications.v1` advertises `CloudNotificationCommand` (request tag 34) and
`CloudNotificationResult` (success tag 52). The server advertises this capability only when the
bounded cloud-signaling runtime and durable state are available. Settings default to
`enabled = false` and `image_previews_enabled = false`.

| Action            | Authorization                     | Result and bounds                                                                                                                        |
| ----------------- | --------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `get_settings`    | Administrator                     | Current `revision`, `enabled`, and `image_previews_enabled`; contains no secrets, NVR ID, or service origin                              |
| `update_settings` | Administrator                     | Optimistic `expected_revision` match; atomically persists both booleans; rejects `image_previews_enabled = true` if disabled or unpaired |
| `get_status`      | Administrator                     | Bounded `CloudNotificationState`, rolling hour/day accepted and suppressed counts, timestamps, and closed `CloudNotificationFailureCode` |
| `test`            | Administrator                     | Sends one separately rate-limited (exact rolling 3/hour) signed test signal without affecting production event counters                  |
| `resolve`         | Authenticated paired mobile token | Maps one exact 16-byte `cloud_event_id` to the current event revision and canonical still-image descriptor while previews are enabled    |

`ResolveCloudNotification` requires an active paired-mobile credential bound to the current NVR ID
and current camera authorization for the event source. Disabled signaling, disabled previews,
unknown or expired aliases, wrong endpoint kind, wrong NVR ID, and unauthorized cameras fail with
the same generic error. Still-image bytes travel only through existing authenticated event media
delivery (`EventSearchCommand.fetch_media`); Keeppeek Service never receives media bytes, media
URLs, attachment descriptors, local event IDs, camera metadata, or free text. Video, animated
image, and audio notification previews are unsupported.

## Bounded timelapse review and export

A recorder advertises `keeppeek.timelapse.v1` when bounded sparse timelapse planning and lazy
sample delivery are available. It additionally advertises `keeppeek.timelapse-export.v1` when the
local silent MP4 encoder worker is available. Normal recording and evidence export never require
`keeppeek.timelapse-export.v1`.

### Sparse planning and lazy sample delivery

Send `StoredMediaCommand.plan_timelapse` (field `9`) with a source ID, stream ID, half-open UTC
range (`<= 31 days`), cadence (`interval` or `target_sample_count`, yielding `<= 3,600` targets),
optional tolerance (`default 10 s`, `max 300 s`), optional pagination (`page_size <= 128`,
`page_token`), and optional `output_preview`. The server returns `Ok.timelapse_plan` (field `48`)
containing `source_fingerprint`, `catalog_revision`, `TimelapseEstimate`, and an ordered page of
`TimelapsePlanItem` entries (`TimelapseSample` or explicit `TimelapseGap` with reason `MISSING`,
`RETAINED`, `PRIVACY`, `UNSUPPORTED_CODEC`, `CORRUPT`, or `OPEN_RECORDING`). Each sample carries
its exact recording, fragment sequence, sample ordinal, actual UTC timestamp, and an opaque
`sample_token` bound to `(source_id, stream_id, recording_id, fragment_sequence, sample_ordinal,
fragment_fingerprint, source_fingerprint)`.

To load thumbnails lazily, send `StoredMediaCommand.fetch_timelapse_samples` (field `10`) with a
fresh `transfer_id`, source and stream IDs, up to 16 `sample_tokens`, and `reliable-data`. The
server re-checks camera authorization, active privacy permits, catalog reader leases, and fragment
fingerprints for every token and returns `Ok.timelapse_sample_delivery` (field `49`) with accepted
count and per-token rejections. Accepted samples stream on `reliable-data` as
`StoredMediaMessage.timelapse_sample_chunk` (field `6`, carrying bounded decode-window access units
in decode order with `target_presentation_rank`, `sample_count`, and `MediaDataConfiguration`),
terminated by `StoredMediaMessage.timelapse_sample_end` (field `7`). Send
`StoredMediaCommand.cancel_timelapse_samples` (field `11`) to cancel an in-flight transfer.

### Silent timelapse export and provenance manifest

When `CreateExportJob.timelapse` (field `10`) is absent, `ExportCommand.create` preserves the
existing two-minute evidence export contract unchanged. When `CreateExportJob.timelapse` is present,
the server admits a distinct silent timelapse job kind under Administrator authorization:

- Bounds: input range `<= 31 days`, `<= 3,600` samples, `64x64` to `1920x1080` even dimensions,
  `1..=30` output FPS, `<= 512 MiB` output size, `1` generating timelapse job globally and `1` per
  requester, and storage safety-reserve headroom enforcement.
- Missing or unavailable intervals require explicit `allow_partial = true`; expensive jobs require
  `confirmed_expensive = true`.
- Deduplication keys include cadence, tolerance, output FPS, dimensions, timestamp overlay,
  partial-range behavior, and manifest schema version.
- Completed jobs expose `ExportJob.timelapse` (field `20`) with `silent = true`, `site_timezone`,
  `source_fingerprint`, `manifest_schema_version = 1`, `manifest_file_name`, `manifest_sha256`, and
  `manifest_bytes`.
- `DownloadExport.artifact` (field `3`) selects `EXPORT_ARTIFACT_KIND_MEDIA` (default when
  unspecified or `1`) for the silent MP4 or `EXPORT_ARTIFACT_KIND_MANIFEST` (`2`) for the
  SHA-256-verified JSON provenance manifest delivered over `ExportFileChunk` on `reliable-data`.
  `ExportDownloadResult` reports `artifact` (field `4`), `file_name` (field `5`), and `sha256`
  (field `6`).

## MCP access governance

`keeppeek.mcp-access.v1` advertises `McpAccessCommand` (request tag `35`) and `McpAccessResult`
(success tag `53`). The server advertises this capability when persisted `config.toml` storage is
available. Every action requires Administrator authorization; non-admin `User` principals receive
`ERROR_CODE_REJECTED` (`403`).

| Action                          | Authorization                                                                                                                                                                 | Result and guarantees                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `get`                           | Administrator                                                                                                                                                                 | Returns `McpAccessState` with `configuration_revision`, `enabled`, `allow_writes`, `allow_snapshots`, `allow_camera_device_writes`, `allow_camera_debugging`, `debug_camera_ids`, `allow_data_management`, `allow_destructive_data_writes`, `data_camera_ids`, `max_timeline_sample_frames`, `data_access_warning_active`, `enabled_at_unix_secs`, `enabled_duration_secs`, `long_enabled_warning_threshold_secs` (`604800`), `long_enabled_warning_active`, `long_enabled_warning_silenced`, and `human_control_allowed`. |
| `set_enabled` (`enabled=true`)  | Human Administrator only (trusted local network or interactive OIDC/identity-proxy browser session; rejects Bearer access-key credentials with `ERROR_CODE_REJECTED` / `403`) | Requires matching `expected_configuration_revision` and explicit `confirm = true`. Stamps a fresh `enabled_at_unix_secs`, clears warning silences, persists `[mcp]` atomically to `config.toml`, and enables `/mcp` + `/mcp/secret-entry` live without restart.                                                                                                                                                                                                                                                            |
| `set_enabled` (`enabled=false`) | Any Administrator (human or Bearer)                                                                                                                                           | Requires matching `expected_configuration_revision`. Clears `enabled_at_unix_secs` and warning silences, persists `[mcp]` atomically (and still disables MCP live fail-safe on non-conflict persistence errors), drops pending `/mcp/secret-entry` handoffs, and immediately returns `404` for new `/mcp` + `/mcp/secret-entry` requests without restart (in-flight `/mcp` calls finish within `request_timeout_seconds`).                                                                                                 |
| `set_data_access`               | Human Administrator to raise `allow_data_management` or `allow_destructive_data_writes` (`confirm = true`); any Administrator (human or Bearer) to lower or disable them      | Requires matching `expected_configuration_revision`. Persists updated `[mcp].allow_data_management` and `[mcp].allow_destructive_data_writes` atomically, applies them live without restart, and re-arms data-access warning silences whenever either flag rises.                                                                                                                                                                                                                                                          |
| `silence_long_enabled_warning`  | Human Administrator only (trusted local network or interactive OIDC/identity-proxy browser session; rejects Bearer access-key credentials with `ERROR_CODE_REJECTED` / `403`) | Requires matching `expected_configuration_revision` and `[mcp].enabled == true` (otherwise rejected with `ERROR_CODE_REJECTED` / `409`). Silences the 7-day warning and snapshots active `debug_camera_ids` and `data_camera_ids` warning scopes for the current enabled stretch; disabling MCP or expanding scope re-arms warnings.                                                                                                                                                                                       |

Remote browser sessions signed in with a Bearer access key authenticate as Bearer credentials
(`human_control_allowed = false`) and cannot enable MCP, raise data-access flags, silence MCP
warnings, or plan/apply `[external_auth]` changes via `ConfigurationCommand` (`ERROR_CODE_REJECTED`
/ `403`).

When `[mcp].enabled` remains `true` for at least 7 days (`604,800` seconds) unsilenced, or when
`allow_camera_debugging`, `allow_data_management`, or `allow_destructive_data_writes` is enabled
for an unsilenced scope, `ServerHealthSnapshot.issues` includes an Administrator-only warning issue
(`severity = "warning"`, `scope = "mcp"`). Non-admin `User` health snapshots omit `scope = "mcp"`
issues and recompute `status` without them.

## Camera Still Snapshot (`CameraControlCommand.get_snapshot`)

Clients with `AccessRole::User` permission for a camera may request a bounded still image over the
WebRTC control channel using `CameraControlCommand.get_snapshot` (tag `7`), addressed by stable
`source_id` and optional `max_dimension` (`160..=1280`, default `640`) plus
`allow_data_channel_chunking` (tag `3`, optional `bool`). KeepPeek enforces camera-access
authorization and fail-closed privacy checks before and after capture, returns
`Ok.camera_snapshot_result` (tag `54`) either inline (`payload <= 48 KiB`) or—when
`allow_data_channel_chunking = true` and the encoded JPEG exceeds `48 KiB` (up to `512 KiB`)—with
`chunked = true`, `chunk_transfer_id`, `chunk_count`, and `total_bytes`, streaming `CameraSnapshotChunk`
messages (`Message.camera_snapshot.chunk`) over `reliable-data`. Requests are coalesced within a
single-flight server cache (`605` seconds for battery-powered `sleep_when_idle` cameras and `10`
seconds for wired cameras) so periodic dashboard polling wakes a sleeping camera at most once
every ~10 minutes.

## Doorbell Talkback, Settings, and Chime Control

### Duplex capability and Administrator force-stop

- `CameraDeviceCapabilities` exposes `talkback_duplex` (`TalkbackDuplexMode`: unspecified,
  `HALF_DUPLEX`, `FULL_DUPLEX`), optional `doorbell` (`DoorbellCapabilities`) flags reporting
  read-only support for `auto_reply`, `doorbell_volumes`, `button_sound`, `doorbell_led`,
  `chime_settings`, and `hardwired_chime`, and optional `talkback` (`TalkbackCapability`, tag `11`)
  reporting the canonical server-evaluated talkback status (`SUPPORTED`, `UNSUPPORTED`, `PENDING`),
  protocol method (`HIKVISION_ISAPI`, `DAHUA_CGI`, `TAPO_8800`, `TAPO_HUB_8800`,
  `REOLINK_BAICHUAN`), duplex mode, codec, display `label`, and evaluation `reason`.
- `TalkbackCommand.force_stop` (`tag 3`, `ForceStopTalkback`) lets an `AccessRole::Administrator`
  session clear any active talkback route for recovery (notifying an evicted owner with an updated
  `TalkbackState` carrying empty `active_source_ids`), returning idempotently if idle.

### Doorbell and Chime settings (`CameraControlCommand` tags `8..11`)

- `get_doorbell_settings` (tag `8`, `AccessRole::User`) / `set_doorbell_settings` (tag `9`,
  `AccessRole::Administrator`) read and update supported auto-reply configuration
  (`DoorbellAutoReply`), independent volumes (`talk_and_reply_volume`, `visitor_volume`,
  `speaker_volume`, validated `0..=100`), button sound (`button_sound_enabled`), and status LED
  (`indicator_led_enabled`), returning `Ok.doorbell_settings_result` (tag `55`).
- `get_chime_settings` (tag `10`, `AccessRole::User`) / `set_chime_settings` (tag `11`,
  `AccessRole::Administrator`) read and update paired wireless chime settings (`volume` `0..=4`,
  `led_enabled`, `silent_secs` `0..=43200`, per-event `ChimeEventRule` entries) and hardwired
  chime type (`HardwiredChimeType`), returning `Ok.chime_settings_result` (tag `56`). Changing
  hardwired chime type is explicit-set only and never runs during discovery.
- **Note on hardware verification:** Reolink doorbell settings, wireless/hardwired chime CGI
  paths, half-duplex reporting, and BCUDP battery talkback are implemented best-effort against
  protocol fixtures and have **not yet been verified on physical Reolink doorbell or chime
  hardware**.

## Canonical Camera Detection Controls (`CameraControlCommand` tags `2`, `4`)

- `get_motion_detection` (tag `4`, `AccessRole::User`) and `set_motion_detection` (tag `2`,
  `AccessRole::Administrator`) return `Ok.motion_detection_result` (tag `10`).
- Top-level `MotionDetectionResult.{supported, controllable, enabled, error}` continues to
  represent base `"motion"` detection for backwards compatibility.
- `MotionDetectionResult.detections` (tag `5`, `repeated DetectionControl`) reports aligned
  per-detector availability (`supported`, `controllable`, `enabled`, `error`) across all 8 canonical
  detection types: `motion`, `person`, `vehicle`, `animal`, `package`, `line_crossing`,
  `intrusion`, and `tamper`.
- `SetMotionDetection.detection_type` (tag `3`, `optional string`) targets a specific canonical
  detector when set; when omitted or `"motion"`, it toggles base motion detection. Unsupported
  detector toggles reject with `UNAVAILABLE`.

## Live Video Dependency Descriptor and Stream Metadata RTP Extensions

Live RTP video streams always use RTP and carry the AOM Dependency Descriptor
(`https://aomediacodec.github.io/av1-rtp-spec/#dependency-descriptor-rtp-header-extension`,
negotiated at RFC 8285 ID `12`). KeepPeek writes `frame_number` alongside active/start/end frame
flags on H.264 and H.265 RTP packets so analytics and browser consumers correlate decoded RTP frames
without DataChannel live video transport.

Live RTP audio packets carry RFC 6464 audio levels (`urn:ietf:params:rtp-hdrext:ssrc-audio-level`,
standard ID `10`) with dBov attenuation (`0..=127`) and a voice-activity flag when camera audio is
present.

Live RTP video packets also carry the single custom KeepPeek `motion` RFC 8285 one-byte header
extension (preferred ID `9`, URI `https://keeppeek.app/rtp-ext/motion-v1`, fixed 4-byte big-endian
`u32` payload). Both sender and receiver share this exact `u32` table:

| Code                       | Label / Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| -------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `0`                        | none / idle (also emitted fail-closed under privacy mode or after TTL expiry)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `1`                        | `motion` (generic motion)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `2..=81`                   | COCO-80 classes in canonical 0-indexed order (`code = coco_index + 2`): `2`=`person`, `3`=`bicycle`, `4`=`car`, `5`=`motorcycle`, `6`=`airplane`, `7`=`bus`, `8`=`train`, `9`=`truck`, `10`=`boat`, `11`=`traffic light`, `12`=`fire hydrant`, `13`=`stop sign`, `14`=`parking meter`, `15`=`bench`, `16`=`bird`, `17`=`cat`, `18`=`dog`, `19`=`horse`, `20`=`sheep`, `21`=`cow`, `22`=`elephant`, `23`=`bear`, `24`=`zebra`, `25`=`giraffe`, `26`=`backpack`, `27`=`umbrella`, `28`=`handbag`, `29`=`tie`, `30`=`suitcase`, `31`=`frisbee`, `32`=`skis`, `33`=`snowboard`, `34`=`sports ball`, `35`=`kite`, `36`=`baseball bat`, `37`=`baseball glove`, `38`=`skateboard`, `39`=`surfboard`, `40`=`tennis racket`, `41`=`bottle`, `42`=`wine glass`, `43`=`cup`, `44`=`fork`, `45`=`knife`, `46`=`spoon`, `47`=`bowl`, `48`=`banana`, `49`=`apple`, `50`=`sandwich`, `51`=`orange`, `52`=`broccoli`, `53`=`carrot`, `54`=`hot dog`, `55`=`pizza`, `56`=`donut`, `57`=`cake`, `58`=`chair`, `59`=`couch`, `60`=`potted plant`, `61`=`bed`, `62`=`dining table`, `63`=`toilet`, `64`=`tv`, `65`=`laptop`, `66`=`mouse`, `67`=`remote`, `68`=`keyboard`, `69`=`cell phone`, `70`=`microwave`, `71`=`oven`, `72`=`toaster`, `73`=`sink`, `74`=`refrigerator`, `75`=`book`, `76`=`clock`, `77`=`vase`, `78`=`scissors`, `79`=`teddy bear`, `80`=`hair drier`, `81`=`toothbrush` |
| `82`                       | `vehicle`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `83`                       | `animal`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `84`                       | `package`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `85`                       | `face`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `86`                       | `doorbell_press`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `87`                       | `line_crossing`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `88`                       | `intrusion`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `89`                       | `tamper`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `90..=0xFFFF_FFFE`         | reserved for future common objects                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `0xFFFF_FFFF` (`u32::MAX`) | `other` (active object without a dedicated code)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |

Live hints include generic camera motion even when `record_generic_motion_events = false`, because
hints are decoupled from persisted `LiveEvent` storage and recording triggers. When camera privacy
mode is active, KeepPeek clears cached hints, detected objects, and audio levels and fails closed by
emitting `0` on `motion-v1` and empty/silent notifications.

Browser viewers and control-channel clients also receive throttled ephemeral
`Notification.live_stream_metadata` (`LiveStreamMetadata`, tag `19`) updates over
`control-channel` with the same privacy fail-closed guarantees.

## Consolidated Control Commands and Typed Errors

- **Metrics snapshot (`HealthCommand.get_metrics`)**: Administrator-only request returning
  `Ok.metrics_snapshot_result` with Prometheus exposition text and `generated_at_ms`.
- **Logs (`LoggingCommand`)**: `get_snapshot` returns `Ok.log_snapshot_result`; `subscribe_logs`
  and `unsubscribe_logs` stream `Notification.log_entry` notifications over `control-channel`
  (replacing legacy HTTP `/logs` and `/logs/snapshot`).
- **Recording coverage (`RecordingCoverageCommand`, tag `36`)**: Replaces HTTP `/recording-coverage`
  and returns `Ok.recording_coverage_result`, enforcing per-camera `User` access and filtering
  unknown requested `camera_id` filters cleanly.
- **Bug reporting (`ReportingCommand`, tag `37`)**: Administrator-only status, upload-grant
  issuance, and lifecycle audit actions returning `Ok.reporting_result` (replacing HTTP
  `/reporting/*`).
- **Graduated UI control commands**: `PeekLayoutCommand` (tag `38`, `Ok.peek_layout_result`),
  `CameraAccessCommand` (tag `39`, `Ok.camera_access_result`), and `MqttIntegrationCommand` (tag
  `40`, `Ok.mqtt_integration_result`) provide typed commands instead of generic `StateStoreCommand`
  documents while enforcing Administrator role checks and returning conflict/validation errors.
- **Saved-credential login probe (`CameraConfigurationCommand.probe_login`, tag `11`)**:
  Administrator-only command (`ProbeCameraLogin` carrying only `source_id`) that tests an
  already-configured camera's saved credentials server-side across Reolink, ONVIF, or RTSP under a
  bounded request deadline and returns `Ok.camera_login_probe_result` (`CameraLoginProbeResult`,
  tag `66`) with `ok`, `method`, `failure_kind`, a redacted `summary`, and `elapsed_ms`. The
  request never accepts credentials, and responses and logs never expose saved passwords,
  usernames, or URL userinfo.
- **Retention-protected bookmarks (`RetentionBookmarkCommand`, tag `41`, `Ok.retention_bookmark_result`, capability `keeppeek.bookmarks.v1`)**:
  Requires `AccessRole::User` and enforces per-camera read access on `create`, `list`, and `delete`
  (plus creator-or-Administrator ownership on `delete`). `create` validates bounded timestamps
  (`0 <= start_ms <= end_ms`, span at most 366 days), camera existence, and catalog capacity, and
  atomically marks overlapping finalized recordings protected (`recording_files.protected = 1`);
  if any overlapping finalized recording is already claimed for cleanup/eviction, creation fails
  without persisting an unprotected pin. `delete` removes the pin and clears protection on
  overlapping recordings only when no remaining pin or manual protection covers them.
- **External analysis worker metrics (`ReportWorkerMetrics`, tag `42`)**:
  Administrator-only fire-and-forget command (returns empty `Ok`) that lets an external analysis
  worker report what it is currently working on (per-source `state`, `variant_id`, `active_models`,
  `active_classes`, active tracks, scene queue depth, and `scene_in_flight`), cumulative counters,
  per-model runs/items/timings (`WorkerModelMetrics`), cumulative and latest per-stage timings
  (`decode`, `gpu_handoff`, `motion`, `preprocessing`, `inference`, `result_readback`,
  `postprocessing`, `model_request`, `jpeg_encode`, `scene_description`), and per-source rolling `effective_fps`
  and p50/p95 latency every ~60 seconds. Each report replaces the worker's stored snapshot keyed
  by `worker_id` (reconnecting transfers ownership to the new session; idle `keepalive = true`
  reports must still carry current cumulative totals). Transient `Rejected` (`409`) errors during
  concurrent session admission are retryable. Active entries (fresh within 180s) are exported on
  KeepPeek's Prometheus `/metrics` endpoint under `keeppeek_external_analysis_worker_*`.
- **Typed error details**: `ConfigurationError` uses
  `type_url = "type.googleapis.com/keeppeek.webrtc.v1.ConfigurationError"`; duplicate/conflicting
  notification rules return `NotificationRuleConflictError` (`type_url` under `keeppeek.webrtc.v1`).
- **System metadata & supervisor updates (`SystemHealthSnapshot` tags `20..23`, `ServerCommand.check_for_updates` tag `14`, `ServerCommand.set_update_settings` tag `15`, `ServerCommand.apply_update` tag `16`)**:
  - `SystemHealthSnapshot` includes additive server metadata: `timezone_name` (host IANA zone when
    known), `timezone_offset_seconds` (current UTC offset in seconds), `config_file_path`
    (sanitized active `config.toml` path), and `supervisor` (`SupervisorStatusSnapshot` reporting
    supervised vs standalone mode, active and configured channel, `[updates].mode`, running and
    pending slot versions, last check timestamp, and update-check availability). Non-admin MCP
    `get_server_health` omits `system` as before.
  - `SupervisorUpdateMode` supports `SUPERVISOR_UPDATE_MODE_NOTIFY` (`1`),
    `SUPERVISOR_UPDATE_MODE_AUTO` (`2`), and `SUPERVISOR_UPDATE_MODE_MANUAL` (`3`).
    `SupervisorUpdateState` reports lifecycle status as `IDLE` (`1`), `CHECKING` (`2`),
    `DOWNLOADING` (`3`), `STAGED` (`4`), `APPLYING` (`5`), or `ERROR` (`6`).
  - `SupervisorStatusSnapshot` includes additive provenance, status, and breaking-runner fields
    (tags `14..=29`): `build_commit_sha` (`14`), `build_seq` (`15`), `build_channel` (`16`),
    `supervisor_version` (`17`), `runner_protocol_version` (`18`), `up_to_date` (`19`),
    `update_available` (`20`), `remote_tag` (`21`), `remote_version` (`22`), `remote_build_seq`
    (`23`), `remote_commit_sha` (`24`), `requires_fresh_install` (`25`), `breaking_runner_reason`
    (`26`), `installer_url` (`27`), `update_state` (`28`), and `last_update_error` (`29`).
  - `ServerCommand.check_for_updates` (tag `14`) requires `AccessRole::Administrator`, validates a
    remote channel (`release` or `main`), fails closed (`UNAVAILABLE`) when running standalone or
    on a `local` developer slot without a remote channel, runs a bounded GitHub Releases check
    through `keeppeek-supervisor`, and returns `Ok.check_for_updates_result` (tag `65`).
    `CheckForUpdatesResult` adds tags `13..=19`: `compatible_build_seq` (`13`),
    `compatible_commit_sha` (`14`), `up_to_date` (`15`), `breaking_runner_reason` (`16`),
    `installer_url` (`17`), `current_commit_sha` (`18`), and `current_build_seq` (`19`).
  - `ServerCommand.set_update_settings` (tag `15`, `SetUpdateSettings` carrying `channel` and
    `mode`) requires `AccessRole::Administrator`, persists `[updates].channel` and `[updates].mode`
    in `config.toml`, updates the supervisor runtime policy, and returns
    `Ok.set_update_settings_result` (tag `68`, `SetUpdateSettingsResult` carrying `supervisor`).
    `channel = SUPERVISOR_UPDATE_CHANNEL_UNSPECIFIED` is accepted only when
    `mode = SUPERVISOR_UPDATE_MODE_MANUAL` and preserves the currently configured channel.
  - `ServerCommand.apply_update` (tag `16`, `ApplyUpdate` carrying `channel`) requires
    `AccessRole::Administrator`, fails closed when running standalone or when the candidate update
    requires a fresh installer, requests an on-demand supervised update through
    `keeppeek-supervisor`, and returns `Ok.apply_update_result` (tag `69`, `ApplyUpdateResult`
    carrying `channel`, `queued`, `detail`, and `supervisor`).

## Remote relay signaling

The `keeppeek.remote-relay.v1` capability gates Administrator-only configuration and pairing for
optional outbound remote relay signaling (`RemoteRelayCommand` on `Request` tag `42`, returning
`RemoteRelayResult` on `Ok` tag `70`). See [relay-signaling.md](relay-signaling.md) for the wire
protocol.

- `GetRemoteRelaySettings` returns the current non-secret `[remote_relay]` settings (`revision`,
  `enabled`, `service_origin`, `keepalive_secs`, `nvr_id`, `paired`, `static_ice_server_count`).
- `UpdateRemoteRelaySettings` requires `expected_revision` and updates `enabled`, optional
  `service_origin` (`https://` only), and optional `keepalive_secs` (clamped `30..=45`).
- `GetRemoteRelayStatus` returns live tunnel state, `active_sessions`, `max_sessions`, reconnect
  counters, and the recorder Ed25519 public key.
- `RedeemPairingCode` claims a short-lived single-use pairing code over HTTPS with an Ed25519
  proof and saves tokens to `secrets.toml`.
- `UnpairRemoteRelay` clears stored relay tokens, stops the tunnel, and revokes the paired mobile
  binding.
