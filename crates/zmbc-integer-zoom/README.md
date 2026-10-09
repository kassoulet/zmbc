# zmbc-integer-zoom

Standalone CLI that detects integer zoom scaling (e.g. a 320×200 game captured at 640×400) in any video by sampling frames and analysing pixel blocks.

## Usage

```bash
zmbc-integer-zoom -i capture.avi            # human-readable result
zmbc-integer-zoom -i capture.mkv -f 20 --json
```

Needs `ffmpeg`/`ffprobe` on `PATH` for frame extraction. Used by `scripts/zmbv-to-av1.sh` (`ZMBC_INTEGER_ZOOM_BIN`). The `.zmbc` encoder does not depend on it — it has its own per-GOP detection in [`zmbc-avi`](../zmbc-avi/README.md).
