# External sample video data

The object-detection integration test and the `keeppeek-fake-cameras` container image
(`Dockerfile.fake-cameras`) use five H.264 surveillance clips from Intel's archived
[`intel-iot-devkit/sample-videos`](https://github.com/intel-iot-devkit/sample-videos)
repository.

- Upstream commit: `57978890822836f2b4743852f04f62fc511757e4`
- Upstream license: CC-BY-4.0
- `person-bicycle-car-detection.mp4` SHA-256: `452b11b7e0efbd019f1d9570d0c790e90416ad4ad29eec6003872d08443140ef`
- `car-detection.mp4` SHA-256: `d31e0ebf194cc16e50eea784e7c3b0b1bb7976a4fb9b3fec26cb92a6704cca34`
- `people-detection.mp4` SHA-256: `18ffe8672d741e3e29c9d891d22c59d453720b086c25b35c88b393d55f92f693`
- `face-demographics-walking.mp4` SHA-256: `91af68da819a9c0caab06c6c21414e6ebdb378ff28fee90e1f937165bc1007c6`
- `face-demographics-walking-and-pause.mp4` SHA-256: `d88ab9aa03634f66f8815db3dc940e1cdd80b098440effb20882e814fd206bf5`
- Upstream `LICENSE` SHA-256: `e7edaaaeb0cd6da6a3dd97c54f3e8443ef027be685253fab64bf6eed2419ee7e`
- Upstream `README.md` SHA-256: `77eac5b69b1901e7d349005dcdb118d83b1fa592b346f5f985fbae61a7a1123b`

Clone the repository intact from the KeepPeek repository root:

```sh
git clone --depth 1 https://github.com/intel-iot-devkit/sample-videos.git data/sample-videos
test "$(git -C data/sample-videos rev-parse HEAD)" = "57978890822836f2b4743852f04f62fc511757e4"
```

Keep the upstream `data/sample-videos/LICENSE` and `data/sample-videos/README.md` beside the
videos. The external clone is ignored so its 234 MiB of third-party media and nested Git metadata
are not committed to KeepPeek. CI recreates the clone for the real-model integration job and
verifies the pinned commit and hashes before use.
