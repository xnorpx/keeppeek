# Digital zoom and pan

Zoom and pan already-decoded media (`1.0x`–`8.0x`) in the browser on Viewer (`/viewer`), Keep recorded playback (`/keep`), and Events detail images (`/events`). Digital zoom enlarges local pixels only. It never moves a camera, switches streams, changes source resolution, or changes recordings and exports.

![KeepPeek Viewer with browser-side digital zoom and pan controls](./images/screens/03-viewer-digital-zoom.png)

## Video walkthrough

Watch `1.0x`–`8.0x` browser-side **Digital** zoom, bounded drag and keyboard panning, and reset independent of physical PTZ:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/viewer.desktop.digital-zoom.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/viewer.desktop.digital-zoom.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/viewer.desktop.digital-zoom.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/viewer.desktop.digital-zoom.mp4">Download the digital zoom and pan demo</a>.
</video>

## Supported surfaces

| Surface                | Route     | Digital zoom supported | Notes                                                                   |
| ---------------------- | --------- | ---------------------- | ----------------------------------------------------------------------- |
| **Viewer**             | `/viewer` | Yes                    | Shares one top control row with Live/History, quality, and camera info. |
| **Keep player**        | `/keep`   | Yes                    | Playback controls, timeline, and fullscreen chrome stay outside zoom.   |
| **Event detail image** | `/events` | Yes                    | Event bounding boxes scale and pan with the canonical image.            |
| **Dashboard tiles**    | `/`       | No                     | Compact wall tiles do not capture inspection gestures. Open `/viewer`.  |
| **Camera filmstrip**   | `/viewer` | No                     | Select a camera into the focused viewport first.                        |

## Controls, gestures, and shortcuts

The **Digital** toolbar sits at the top-left above the media frame without blocking the image (scrolling horizontally in Viewer instead of wrapping). Magnification spans `1.0x` (full fitted frame) through `8.0x` and preserves aspect ratio. Panning stays clamped to the fitted image rectangle so you cannot drag media out of view.

| Input                                 | Behavior                                                                        |
| ------------------------------------- | ------------------------------------------------------------------------------- |
| **Digital zoom in** button            | Doubles magnification around center, up to `8.0x`.                              |
| **Digital zoom out** button           | Halves magnification around center, down to `1.0x`.                             |
| **Reset digital zoom** button         | Returns immediately to `1.0x`, centered.                                        |
| Two-finger pinch inside image         | Zooms around the finger midpoint. Moving the midpoint pans at the same time.    |
| Mouse, pen, or one-finger drag        | Pans while magnification is above `1.0x`.                                       |
| `Alt` + wheel/trackpad (`Option` Mac) | Zooms around pointer position.                                                  |
| Double-click or double-tap            | Toggles between `1.0x` and `2.0x` around pointer or tap point.                  |
| `+` or `=`                            | Zooms in when the inspection viewport has focus.                                |
| `-`                                   | Zooms out when the inspection viewport has focus.                               |
| `0`                                   | Resets to `1.0x` when focused.                                                  |
| Arrow keys                            | Pans by `40 px` per press while zoomed (`> 1.0x`) and focused.                  |
| `Escape`                              | Resets digital zoom first, before normal Viewer or event-detail close behavior. |

**Browser and accessibility behavior:**

- Ordinary wheel scrolling and `Ctrl`/`Cmd` zoom shortcuts stay browser-owned. The viewport captures touch gestures only inside the focused image.
- `Tab` reaches the named **Digital** buttons. Activating any button focuses the inspection surface for keyboard controls.
- Buttons show visible focus rings, disable at the `1.0x` and `8.0x` limits, and report the current magnification to screen readers. Zoom and reset apply immediately without animated transitions.

## Keep playback and fullscreen interaction

- **Unscaled transport chrome:** Keep's play/pause, skip, scrubber, volume, mute, speed, and fullscreen controls stay outside the zoomed video layer. Scrubbing the timeline always changes recording time, never the crop.
- **Arrow-key precedence:** When the zoomed image (`> 1.0x`) has focus, arrow keys pan. At `1.0x`, or when focus is outside the viewport, pause the recording and press `Left` or `Right` to step recorded frames. Older recorders or unsupported browsers fall back to approximate frame intervals.
- **Portrait phone layout:** The **Digital** bar stays above the image. **Playback options** opens volume, speed, and stream quality in a separate sheet without replacing the recording or moving the playhead. Changing stream quality requests different media. **Digital** enlarges only already-decoded pixels.
- **Fullscreen:** Expands the recorded player with its controls and recomputes pan and zoom bounds on entry and exit. Browser-native `Escape` can exit fullscreen before the page receives the key. A disabled fullscreen button means the Fullscreen API is unavailable in that context. Digital zoom still works.

## Reset rules and evidence boundaries

| Trigger                                              | Effect on digital zoom                                         |
| ---------------------------------------------------- | -------------------------------------------------------------- |
| Switch camera, recording segment, or canonical image | Resets to `1.0x`, centered.                                    |
| Play, pause, or normal playback progress             | Preserves current magnification and pan offset.                |
| Window resize, device rotation, decoded size change  | Recomputes pan bounds for the current viewport size.           |
| Copy moment link, create bookmark, export MP4        | KeepPeek never saves the crop. Exports contain original media. |

Event bounding boxes use the canonical image's coordinate space and move with it. Controls, camera info, and diagnostics never scale, and live camera information reports digital magnification separately from decoded resolution.

## Digital zoom vs. physical PTZ

Digital zoom is always labelled **Digital**, requires no PTZ permission or PTZ hardware, and works on recordings and offline-camera event snapshots. Physical pan, tilt, and optical zoom remain separate camera commands subject to device capability and access grants. See [Camera controls](./camera-controls.md).

Magnifying a low-resolution stream cannot recover detail absent from the encoded video. Switch to a higher stream quality when you need more decoded pixels.
