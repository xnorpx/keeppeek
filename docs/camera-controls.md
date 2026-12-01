# Camera controls and vendor alignment

KeepPeek shares motion detection, PTZ commands, and browser **Talk** across
Hikvision/Annke ISAPI, Dahua/EmpireTech HTTP CGI, and Reolink. Camera media
selection does not select the control protocol: Hikvision uses ISAPI HTTP, Dahua
uses HTTP CGI, and the current Reolink server adapter uses Reolink HTTP even
when media uses `reo-proto`. No vendor SDK binary is required.

## Shared controls

| Meaning                 | Hikvision/Annke ISAPI                                                 | Dahua/EmpireTech HTTP CGI                                                                           | Reolink HTTP in KeepPeek                         | `reo-proto` library                                                 |
| ----------------------- | --------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ------------------------------------------------ | ------------------------------------------------------------------- |
| Detector enabled        | `MotionDetection/enabled`                                             | `MotionDetect[<idx>].Enable`                                                                        | `GetAlarm/Alarm/enable`                          | `GetMotionDetect` / `SetMotionDetect`, `MotionDetectConfig.enabled` |
| Current motion activity | Active/inactive VMD notifications                                     | `Start`/`Stop`/`Pulse` notifications (`VideoMotion`, smart events)                                  | `GetMdState`                                     | `AlarmEventList`                                                    |
| Event subscription      | Persistent alert stream or configured callback                        | Persistent `eventManager.cgi?action=attach&codes=[All]` multipart stream                            | Separate from detector configuration             | `StartMotionAlarm`                                                  |
| Continuous PTZ          | Independent signed pan/tilt/zoom speeds, bounded by reported spaces   | `ptz.cgi?action=start` (`Up`/`Down`/`Left`/`Right`/diagonals/`ZoomTele`/`ZoomWide`, `1..=8`)        | Direction plus speed 1..64                       | `PtzCommand::Move` with direction and speed 1..64                   |
| Stop                    | Zero-speed continuous command                                         | `ptz.cgi?action=stop` for active command code                                                       | `PtzCtrl` Stop                                   | `PtzCommand::Stop`                                                  |
| Preset list/recall      | Typed preset list and `goto`                                          | `ptz.cgi?action=getPresets` and `GotoPreset`                                                        | Existing preset list/recall                      | `PresetList` / `PresetGoto`                                         |
| Preset save/delete      | Available in the ISAPI library                                        | Available in `crates/dahua` (`SetPreset`/`ClearPreset`), not in shared handlers                     | Not connected to shared commands                 | `PresetSave` / `PresetDelete` in the library                        |
| Device evidence         | Device, PTZ, motion and two-way audio queries                         | `magicBox.cgi`, `Encode`, `encode.cgi`, `devAudioOutput.cgi`, `ptz.cgi`, `VideoColor`               | Existing ability permissions                     | `GetAbilitySupport` and `GetCapabilityDetails`                      |
| Speaker audio           | Raw G.711 A-law or mu-law over discovered ISAPI `TwoWayAudio` session | Raw G.711 A-law or mu-law (`POST audio.cgi?action=postAudio`) over capability-gated chunked session | Integrated via Reolink HTTP / Baichuan channel 0 | Negotiated IMA ADPCM talkback connection                            |

The motion switch controls detector configuration, not current activity. An idle
camera can have detection enabled. The Hikvision, Dahua, and Reolink server
adapters read the alarm configuration, change the enabled field, preserve
unrelated fields, and read back the result. A failed or mismatched read-back is
reported as an error. KeepPeek does not automatically reboot a camera to apply
the setting.

`record_generic_motion_events` is a separate KeepPeek retention policy. It does
not disable camera detection or event subscriptions. Smart classifications can
depend on those subscriptions even when generic motion is not retained.

The shared PTZ axes are finite values in -1..1. Hikvision scales each axis against
its advertised signed range, up to -100..100, and rejects unavailable axes or
directions. Dahua maps normalized `(pan, tilt, zoom)` inputs to discrete
`PtzCode` actions (`Up`, `Down`, `Left`, `Right`, diagonals, `ZoomTele`,
`ZoomWide`) with integer speed `1..=8`, tracking active codes for clean stop.
Reolink exposes directional movement rather than independently scaled axes; its
adapter retains that behavior and rejects unsupported combinations. Equal slider
values therefore mean relative device speed, not equal physical degrees per
second. Preset identifiers are device identifiers, not list indexes. Relative
movement and preset save/delete remain unavailable in the shared handler; their
presence in a protocol library does not advertise application support.

Continuous movement belongs to one WebRTC connection. Stop and disconnect cleanup
use the original camera endpoint, channel and credentials even after a settings
replacement. An uncertain movement or preset acknowledgement triggers a safety
stop. Ownership remains reserved when that stop cannot be confirmed; failures are
logged without camera response bodies. A reboot-required status is not an
immediate PTZ success. PTZ transitions are serialized, and concurrent commands are
rejected while another command is in progress. These controls do not replace a
device-side movement timeout or an operator's physical safety precautions.

## Capability evidence

For eligible Hikvision and Dahua cameras, startup and successful live camera
activation queue read-only metadata discovery. One shared pool runs at most four
workers with 128 pending entries; queued updates for a camera are coalesced. No
probe opens an audio session, moves PTZ, or changes camera settings. Results
from a replaced camera generation are discarded for ONVIF identity, ISAPI
capabilities, and Dahua CGI capabilities.

The selected camera channel is queried for PTZ spaces and detector configuration;
audio discovery returns separate microphone and speaker evidence. A successful
negative response updates the corresponding flags. Failed queries are logged as
unverified and do not erase previous successful evidence for that configuration.
The existing Boolean API cannot express unknown or probe freshness: initial false
does not prove hardware absence, and cached true does not prove current reachability.
Command responses remain authoritative for whether an operation succeeded.

Hikvision PTZ support is not assumed from a brand or RTSP path. Continuous zoom,
pan/tilt and preset capacity are read from `PTZChanelCap` (also accepting the
`PTZChannelCap` spelling). The usable shared PTZ flags are derived independently.
An audio microphone alone never sets `two_way_audio`; an explicit speaker channel
does. Stream/ONVIF audio evidence remains separate from ISAPI microphone evidence.
The audio channel's enabled flag is configuration, not proof of current ownership.

For multi-channel devices, IDs are not interchangeable. ISAPI `101/102` RTSP stream
IDs identify video input 1; `201/202` identify input 2. Video input, PTZ and audio
channel IDs are queried in their respective namespaces. Explicit audio/video
associations take precedence; without one, only an equal channel ID is used for
the camera's capability projection. Dahua mixes 1-based channel parameters in
RTSP `/cam/realmonitor?channel=<n>`, `snapshot.cgi`, `ptz.cgi`, and `audio.cgi`
with 0-based table indices in `Encode[0]`, `MotionDetect[0]`, `VideoColor[0]`,
`encode.cgi?action=getConfigCaps`, and event `index=0`; `crates/dahua` enforces
explicit conversion via `Channel`. `reo-proto` channels are zero-based. The
current Reolink HTTP adapter controls channel 0; generalized NVR channel mapping
is not implemented by this change.

On Dahua devices, PTZ support is probed via `ptz.cgi?action=getPresets` and
degrades cleanly when unsupported. `two_way_audio` is advertised only when
`dahua::audio::negotiate_talkback` receives positive evidence from
`devAudioOutput.cgi?action=getCollect` (`AudioOutputCaps.supported == true`) and
a confirmed G.711 codec and sample rate from `AudioOutputCaps` or
`EncodeConfig`.

## Two-way audio transport

`isapi::blocking::Client::open_audio(channel, lifetime)` consumes one client and
returns an owned `Talk` session. It reads the channel, requires it to be enabled,
checks codecs, then opens it. It never resets another busy owner or enables audio
automatically. `AudioChannel::list/query`, `AudioChannel::open/close`,
`AudioSession::send_request/receive_request` and `Endpoint::Audio` also expose the
Sans-I/O request and parsing layer.

`Talk::speaker()` sends the empty binary PUT handshake, validates the response,
and retains that exact connection for raw audio. It does not send a separate HTTP
request per audio block. `Talk::microphone()` opens an independent HTTP receive
stream. The handles can run concurrently on different threads. The camera's
`audioCompressionType` is its speaker output codec; `audioInboundCompressionType`
is its microphone codec, falling back to the common codec when absent.

Only 8 kHz mono G.711 A-law and mu-law are accepted by these media handles. Other
codec names and advertised options remain available for discovery but are not
silently converted or treated as G.711. Callers supply already encoded samples:
this transport does not capture a microphone, resample PCM, encode codecs, or add
WAV/RTP framing. It does not alter volume or noise reduction. The camera may impose
additional model-specific duplex restrictions despite the separate transport paths.

Bounds per session:

- Lifetime: greater than zero and at most 300 seconds, including setup.
- Encoded audio: at most the remaining lifetime times 8,000 bytes per second in
  each direction; at most 1,600 bytes in a speaker write or microphone read.
- Speaker pacing follows the sample clock. A delay over 200 ms resets the pacing
  reference instead of causing an unbounded catch-up burst.
- Each speaker write has a 100 ms absolute budget, shortened by the session
  deadline. Partial writes check cancellation and remaining time before continuing.
- Microphone reads have a two-second idle deadline and the session deadline.
  Unsupported media types, sample rates and transfer codings are rejected.
- XML/JSON setup/status responses retain the normal 256 KiB bound and verified
  device-status parsing. TLS stays verified; proxies and redirects are disabled.

Call `Talk::close()` to observe the bounded close result. Dropping the session
cancels local handles and attempts one close within two seconds; drop cannot report
an error. An uncertain write or close is not automatically replayed. Already
transmitted audio cannot be retracted by cancellation.

ISAPI closes an entire channel without a session-scoped conditional close. The
caller must coordinate exclusive use with other applications. If another client
has externally closed/replaced the session, use `Talk::abandon()` to cancel local
handles without closing that replacement. The library cannot detect or fence an
unreported external takeover. A lifetime deadline stops further I/O; retain a
responsible owner that calls close or drops the session when finished.

### Dahua CGI talkback

`dahua::blocking::Client::open_speaker(selection, lifetime)` opens a dedicated
HTTP/1.1 connection outside the pooled client and sends
`POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=<1-based>`
with `Transfer-Encoding: chunked` and `Content-Type: Audio/G.711Mu` or
`Audio/G.711A`. `Speaker` accepts 1..1,600 bytes per write at negotiated sample
rates (`8000`, `16000`, `32000`, `44100`, or `48000` Hz), enforces sample-clock
pacing and single-owner routing, and sends `0\r\n\r\n` plus closes the socket on
`Speaker::close()`, write failure, or drop. See
[Dahua HTTP CGI notes](dahua-cgi.md) for bounds and hardware validation status.

## Reolink options

The existing `reo-proto` library already exposes these related controls:

- Device-level PTZ, talk, recording and alarm support, plus per-channel
  main/sub-stream, audio and PTZ details.
- Detector enabled/sensitivity, RF alarm, PIR, tracking configuration, and AI
  flags for person, vehicle, dog/cat, face and package where the camera supports them.
- Directional movement, preset CRUD, zoom/focus operations and guard position.
- `OpenTalkback` / `CloseTalkback`, talk-ability query, configuration, ADPCM block
  send and reset. `TalkAudioProfile` carries sample rate, precision, samples per
  encoder block and channel layout. `select_adpcm` selects a reported complete
  profile and prefers full-duplex speaker mode (`FDX` or `fullDuplex`); `ImaAdpcmEncoder`
  supplies its block encoder. Quick-reply and chime playback are mutually exclusive with
  active talkback on the server. This is not interchangeable with Hikvision's raw G.711
  stream. See [Reolink doorbells and talkback](./reolink-doorbells.md) for capability,
  event, timeout recovery, and hardware validation details.

Alignment belongs at the shared meaning level: detector enabled, normalized
movement, device preset ID, speaker/microphone availability and negotiated audio
format. Keep vendor-specific sensitivity scales, AI categories, focus/guard
settings and codec framing explicit. Do not invent support or overwrite a richer
vendor configuration to fit a common Boolean. Moving server controls to native
Baichuan requires a separate adapter using these existing commands; it is not
implied by choosing `backend = "reo-proto"` for media.

## Application and test coverage

For Reolink (`reo-proto` ADPCM), Hikvision/Annke ISAPI (`G.711` mu-law/A-law),
and Dahua/EmpireTech HTTP CGI (`G.711` mu-law/A-law) cameras, an administrator
can explicitly start **Talk** from the focused live view after granting browser
microphone permission:

- On Hikvision/Annke devices, KeepPeek discovers `TwoWayAudio` channels via
  `/ISAPI/System/TwoWayAudio/channels`, preferring channels explicitly mapped to the
  camera's video input channel via `<associateVideoInputs>` and requiring an openable
  8 kHz G.711 codec.
- On Dahua/EmpireTech devices, KeepPeek requires positive
  `devAudioOutput.cgi?action=getCollect` support plus a confirmed G.711 codec
  and sample rate before advertising `two_way_audio` or opening a dedicated
  chunked `postAudio` upload.
- The browser microphone tone path is verified end-to-end against `FakeHikvision`
  in Chromium (`ui/e2e/hikvision-talkback.e2e.ts`), alongside Rust integration tests
  covering Administrator RBAC enforcement, single-owner busy rejection and microphone
  isolation, associated channel selection, and upload closure across Stop, session
  disconnect, owner replacement, and worker shutdown.
- Physical camera speaker duplex hardware remains conditional on testing a
  TwoWayAudio-equipped Hikvision device or a speaker-equipped Dahua VTO/IPC device.

The independent `test-hikvision` fixture verifies Digest, motion read-back (including
Motion 2.0 layout, `targetType`, and linkage), capability changes, PTZ ownership,
original-target cleanup, audio busy/open/close, raw speaker bytes, gated full-duplex
progress, `notActivated` error handling, cancellation, expiry, and malformed responses.
The independent `test-dahua` (`FakeDahua`) fixture and `tests/dahua_*.rs`
integration suites verify Digest/stale-nonce and opt-in Basic auth, 1-based vs
0-based channel mapping, `MotionDetect` read-back, PTZ ownership and stop cleanup,
G.711 talkback upload closure (`audio_upload_closed_count`), multipart event
quirks, and MCP snapshot/device-settings read-back. Reolink tests distinguish
idle activity from enabled configuration and preserve existing PTZ behavior.

Source references: [Dahua HTTP CGI notes](./dahua-cgi.md), [Reolink doorbells and talkback](./reolink-doorbells.md), [ISAPI guide](isapi.pdf), sections 8.3, 15.10.185-190, 16.2.245 and 16.2.301-304; [ISAPI crate](../crates/isapi/README.md); [Dahua crate](../crates/dahua/README.md); [Reolink alarm](../crates/reo-proto/src/alarm.rs), [device](../crates/reo-proto/src/device.rs), [PTZ](../crates/reo-proto/src/ptz.rs) and [talk](../crates/reo-proto/src/talk.rs) modules.
