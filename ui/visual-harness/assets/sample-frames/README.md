# Sample camera frames (CC-BY-4.0)

These JPEG stills are extracted from Intel's archived [`intel-iot-devkit/sample-videos`](https://github.com/intel-iot-devkit/sample-videos) repository at pinned commit `57978890822836f2b4743852f04f62fc511757e4` for KeepPeek Storybook demo stories and book screenshots.

- **License:** [Creative Commons Attribution 4.0 International (CC-BY-4.0)](./LICENSE-INTEL-CC-BY-4.0.txt)
- **Upstream `LICENSE` SHA-256:** `e7edaaaeb0cd6da6a3dd97c54f3e8443ef027be685253fab64bf6eed2419ee7e`
- **Upstream `README.md` SHA-256:** `77eac5b69b1901e7d349005dcdb118d83b1fa592b346f5f985fbae61a7a1123b`
- **Modifications:** Individual keyframes were extracted as JPEG stills and scaled to compact web-ready sizes by `ui/scripts/prepare-demo-media-fixtures.ts`.

| Still                     | Upstream video                     | Timestamp | Dimensions | Scene                                                              |
| ------------------------- | ---------------------------------- | --------- | ---------- | ------------------------------------------------------------------ |
| `front-door-person.jpg`   | `people-detection.mp4`             | `17.4s`   | `768×432`  | Overhead doorway entry with two people walking across the frame    |
| `driveway-car.jpg`        | `car-detection.mp4`                | `16.5s`   | `768×432`  | Two passenger vehicles crossing an exterior driveway lane          |
| `backyard-cyclist.jpg`    | `person-bicycle-car-detection.mp4` | `47.0s`   | `768×432`  | Exterior parking lot with a cyclist and a passing vehicle          |
| `storefront-activity.jpg` | `store-aisle-detection.mp4`        | `39.2s`   | `720×404`  | Retail aisle camera view with active shoppers                      |
| `side-gate-evening.jpg`   | `worker-zone-detection.mp4`        | `26.6s`   | `960×540`  | Marked concrete bay perimeter with a person crossing the zone line |
| `hallway-entry.jpg`       | `face-demographics-walking.mp4`    | `21.3s`   | `768×432`  | Interior entry hallway with two people approaching the camera      |

Regenerate these stills from a verified clone of `data/sample-videos/`:

```sh
bun ui/scripts/prepare-demo-media-fixtures.ts
```
