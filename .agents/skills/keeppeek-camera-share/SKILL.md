---
name: keeppeek-camera-share
description: Export sanitized IP camera compatibility reports and config.toml blocks from a running KeepPeek server over MCP, and optionally publish one Hardware discussion per camera model to xnorpx/keeppeek with working, partial, or not working labels.
license: MIT
---

# KeepPeek Camera Share

Use this skill to export a sanitized compatibility report for one or more cameras on a running KeepPeek instance through MCP and optionally publish it directly to the **Hardware** category on `xnorpx/keeppeek` GitHub Discussions.

Entries posted in **Hardware** sync into the community camera directory at `https://keeppeek.app/cameras`.

## 1. Read Camera State Through KeepPeek MCP

Use read-only MCP calls first. This workflow never requires `[mcp].allow_writes = true`.

1. Call `get_configuration` to read each configured camera's backend, transport, recording mode, ports, audio offsets, RTSP URLs, and `{secret:KEY}` references.
2. Call `get_server_health` to inspect live connection state, active codecs, stream frame progress, recording progress, audio streams, and battery sleep state.
3. Call `get_homekit_status` to check which cameras are exported to Apple HomeKit.
4. Optionally call `get_camera_device_settings` on a target camera when you need to confirm PTZ or detection support.

Skip built-in public demo cameras (`strbske_pleso`, `uc_san_diego`, `vaison_la_romaine`, `western_cape`, `wowza_demo`, or public demo stream hosts) unless the user asks to include them.

## 2. Sanitize Every Field Before Drafting

Never include sensitive or private network values in any draft, chat output, or GitHub post:

- Replace every IPv4 address, IPv6 address, and private LAN hostname with `<camera_ip>`, including hosts inside `main_rtsp_url` and `sub_rtsp_url`.
- Replace any username or password with `{secret:CAMERA_USERNAME}` and `{secret:CAMERA_PASSWORD}`. Inside RTSP URLs, use `{secret:CAMERA_USERNAME|url}:{secret:CAMERA_PASSWORD|url}`.
- Replace any camera P2P `uid` with `95270001EXAMPLE0`.
- Replace any `tls_sha256` leaf digest with `0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef`.
- Omit serial numbers, MAC addresses, hardware IDs, LAN hostnames, and `secrets.toml` contents.
- Never read `secrets.toml` from disk.
- Replace an IP-based TOML table key (such as `[cameras."192.168.1.42"]`) with a model slug (such as `[cameras.reolink_rlc_811a]`).

## 3. Format the Hardware Discussion Post

Prepare **one discussion per camera model** (use `<Vendor> <Model>` as the discussion title, for example `Reolink RLC-811A`).

Choose one overall status tag:

- `working`: Live video and core features work cleanly.
- `partial`: Core video works, but one or more listed features fail.
- `not working`: Camera fails to stream or record cleanly.

Format the body to match the canonical Hardware Discussions template:

````markdown
Camera: Reolink RLC-811A
Protocol: reo-proto (TCP)
Status: working
Firmware: v3.1.0.2356

- [x] Live video
- [x] Recording
- [x] Audio
- [x] Native AI / motion events
- [x] Browser Talk
- [x] Apple HomeKit
- [ ] PTZ
- [ ] Home Assistant
- [ ] Battery / solar push

Not working: none

```toml
[cameras.reolink_rlc_811a]
ip = "<camera_ip>"
display_name = "Front Porch"
manufacturer = "Reolink"
username = "{secret:CAMERA_USERNAME}"
password = "{secret:CAMERA_PASSWORD}"
backend = "reo-proto"
transport = "tcp"
recording_mode = "event-boost"
```
````

Supported `Protocol:` values:

- `reo-proto (TCP)` or `reo-proto (UDP)`
- `TP-Link Tapo`
- `Dahua / EmpireTech CGI`
- `Hikvision / Annke ISAPI`
- `ONVIF / RTSP`
- `Battery / solar push`

List only features that were tested and failed under `Not working:` (use `none` when no tested feature failed). Do not list features the hardware lacks (for example, do not list `PTZ` under `Not working:` on a fixed bullet camera).

## 4. Review and Get Explicit Approval

Show the user every proposed discussion title, label (`working`, `partial`, or `not working`), and full sanitized Markdown body before posting anything.

Ask the user to confirm:

- Overall status (`working`, `partial`, or `not working`).
- Features that MCP cannot observe directly (such as Home Assistant card playback or Browser Talk audio quality).
- Any short compatibility note to include under `Notes:`.

Do not publish any GitHub Discussion until the user explicitly approves the exact text.

## 5. Publish Directly to GitHub Discussions (Optional)

Check whether the user is signed in to the GitHub CLI:

```sh
gh auth status
```

If `gh` is not installed or not authenticated:

- Provide the approved Markdown block to copy, or open `https://github.com/xnorpx/keeppeek/discussions/new?category=hardware` (or advise using the **Export for discussion** button on the camera page in KeepPeek's web UI).
- Tell the user they can run `gh auth login` if they want the assistant to publish directly next time.

If `gh` is authenticated and the user approved posting:

1. Check existing discussions in `xnorpx/keeppeek` **Hardware** first so you do not create duplicate threads for the same camera model:

   ```sh
   gh api graphql -f query='
     query {
       repository(owner: "xnorpx", name: "keeppeek") {
         id
         discussionCategories(first: 25) { nodes { id slug name } }
         labels(first: 50) { nodes { id name } }
         discussions(first: 50, orderBy: {field: UPDATED_AT, direction: DESC}) {
           nodes { id number title url category { slug } }
         }
       }
     }
   '
   ```

2. Choose whether to **create a new discussion** or **append a comment to an existing model discussion**:
   - If no Hardware discussion exists for `<Vendor> <Model>`, create a new discussion in the `hardware` category (`createDiscussion`):

     ```sh
     gh api graphql \
       -f query='mutation($repoId: ID!, $catId: ID!, $title: String!, $body: String!) {
         createDiscussion(input: {repositoryId: $repoId, categoryId: $catId, title: $title, body: $body}) {
           discussion { id url }
         }
       }' \
       -f repoId="$REPO_ID" \
       -f catId="$HARDWARE_CATEGORY_ID" \
       -f title="$TITLE" \
       -f body="$BODY"
     ```

   - If a Hardware discussion already exists for `<Vendor> <Model>`, ask whether to append a comment to that existing discussion (`addDiscussionComment`) with the same canonical template (for example, a newer firmware, alternate protocol, or second confirmation):

     ```sh
     gh api graphql \
       -f query='mutation($discussionId: ID!, $body: String!) {
         addDiscussionComment(input: {discussionId: $discussionId, body: $body}) {
           comment { id url }
         }
       }' \
       -f discussionId="$EXISTING_DISCUSSION_ID" \
       -f body="$BODY"
     ```

   Both new discussions and appended comments use the same template and are indexed by `keeppeek.app/cameras`.

3. Apply the matching repository label (`working`, `partial`, or `not working`) when the user has permission to label discussions:

   ```sh
   gh api graphql \
     -f query='mutation($labelableId: ID!, $labelIds: [ID!]!) {
       addLabelsToLabelable(input: {labelableId: $labelableId, labelIds: $labelIds}) {
         clientMutationId
       }
     }' \
     -f labelableId="$DISCUSSION_ID" \
     -f labelIds="[\"$STATUS_LABEL_ID\"]"
   ```

   If `addLabelsToLabelable` returns a permission error (for example, non-maintainer accounts), keep the created discussion and rely on the `Status:` field in the post body.

4. Return the live GitHub Discussion URL for every published camera.
