# External Dependencies

What you need installed on the host, why the notable dependencies were chosen,
and how licences and security advisories are policed. Exact versions are not
repeated here: `Cargo.toml`, `Cargo.lock` and each `package.json` are the
source of truth.

`scripts/dev/setup.sh` checks and installs most of this on Debian/Ubuntu.

---

## A. Toolchains

| Tool | Version | Needed for |
|---|---|---|
| Rust (`rustup`) | pinned in [`rust-toolchain.toml`](../rust-toolchain.toml) | every crate; CI hardcodes the same version, bump them together |
| `wasm32-unknown-unknown` target | — | `rustup target add wasm32-unknown-unknown` for the WASM crates |
| `wasm-pack` | ≥ 0.13 (CI pins 0.13.1, checksum-verified) | `npm run build:wasm*`, `wasm-pack test --node` |
| Node.js + npm | ≥ 20; CI uses 22 | the web platform, the shared player library, `worker-ts/` |
| C toolchain + `cmake` | — | the `opus` crate's `audiopus_sys` builds a bundled libopus when no system libopus is found via `pkg-config` |
| Python 3 | — | the optional FastAPI backends under `backend/` (`pip install -r requirements.txt`) |
| nightly Rust + `cargo-fuzz` | — | fuzzing only (see [`TESTS.md`](TESTS.md)) |

**Dev-profile exception:** the root `Cargo.toml` builds `rav1e` and `ravif`
at `opt-level = 3` even in dev profiles. Unoptimized rav1e is ~70× slower,
which turned a ~1 s thumbgrid AVIF encode into ~35 s.

## B. ffmpeg

`zmbc-encoder` needs `ffmpeg` and `ffprobe` (≥ 4.x, any stock build) **only
for non-ZMBV sources**: MKV, MPEG-TS, NUT, WebM, arbitrary audio files passed
to `--from-video` or as external audio. It pipes decoded frames from ffmpeg
and uses ffprobe for stream metadata and exact frame counts.

ZMBV+PCM DOSBox captures (`.avi`) do **not** need ffmpeg: they are demuxed
and decoded in-process by `zmbc-avi` and `zmbv-decoder`. The ffmpeg ZMBV
decoder is therefore not required either.

```bash
ffmpeg -version >/dev/null && ffprobe -version >/dev/null   # both must exit 0
```

The `#[ignore]`d e2e tests and `scripts/zmbv-gen-fixtures.sh` also use
ffmpeg.

## C. Browser requirements

The web player has no fallbacks for these; each is checked at first use:

| API | Used for |
|---|---|
| WebAssembly | the decoder and encoder |
| Web Workers | off-main-thread decode and encode |
| `fetch()` with `Range` | streaming playback (a server that ignores `Range` and returns the whole file with `200` is refused) |
| WebGL2 | rendering; there is no 2D-canvas fallback |
| Web Audio (`AudioContext.decodeAudioData`) | FLAC audio |
| WebCodecs `AudioDecoder` | Opus audio — the only Opus path; without it Opus plays silent |
| IndexedDB, `localStorage` | local uploads, preferences (failures are tolerated) |

---

## D. Notable dependency choices

**Codec and container (`zmbc-core`, shared by native and WASM).**
- `zstd` with its `wasm` feature: the same compressor builds for native and
  `wasm32-unknown-unknown`, so encoder and browser decoder share one code
  path. zstd is the default compression.
- `flate2`: zlib is kept for **decoding** existing files; `--mode zlib`
  encoding still works but warns, and zstd is recommended.
- `crc32c`: per-chunk CRC-32C (header, index, every GOP, META), hardware
  accelerated where available.
- `byteorder` for the little-endian wire format; nothing heavier.

**No ffmpeg for DOSBox captures.** `zmbc-avi` (AVI demux + content-zoom
detection) and `zmbv-decoder` are small in-tree crates so the common input
never leaves the process, and so the browser encoder (`zmbc-encoder-wasm`)
can ingest the same AVIs.

**Audio.**
- FLAC: `flacenc` (encode) and `claxon` (decode, used by `verify` and the
  desktop player) — both pure Rust, so they also build for WASM.
- Opus: the `opus` crate (libopus bindings) for **encoding** and for desktop
  playback. In the browser, Opus is decoded by WebCodecs, not WASM: a
  pure-Rust WASM Opus decoder was tried and removed because it ran below
  real-time (see [`PERF.md`](PERF.md) §6). `opus` is only a dev-dependency of
  `zmbc-decoder-wasm`, for synthesising test packets.

**Images.** `ravif` (+ `rgb`) encodes the AVIF thumbgrids and report
snapshots with `default-features = false`; `png` + `base64` produce inline
PNG snapshots in HTML reports.

**Desktop player.** `eframe`/`egui` + `glow` (CRT shader pass) + `cpal`
(audio output). These pull in the Linux system libraries in §F.

**WASM bindings.** `wasm-bindgen`, `js-sys`, `console_error_panic_hook`;
tests use `wasm-bindgen-test` under Node.

**Cloudflare Worker (`worker-ts/`).**
- `hono` for routing.
- `wrangler` is floored at **^4.36.0**: older versions silently drop the
  `[[ratelimits]]` binding that implements edge rate limiting, taking the
  limiter offline with no error. CI's `wrangler deploy --dry-run` prints the
  resolved bindings so a missing `RATE_LIMITER` fails the build.
- `@cloudflare/workers-types` tracks wrangler's peer range; bumping wrangler
  across a major means bumping it too, or `npm ci` fails with `ERESOLVE`.
- vitest needs `skipLibCheck`: its bundled types reference Node globals, and
  adding `@types/node` would collide with the Workers types
  (`EventTarget`/`EventListener`).

**Frontend.** Vite + TypeScript + vitest + Playwright; `jsdom` for DOM unit
tests. The WASM packages (`pkg/`, `pkg-encoder/`) and
`zmbc-web-player-shared` are local `file:` dependencies, not published
packages.

---

## E. Licences and security advisories

**Licences.** [`deny.toml`](../deny.toml) holds the allow-list — permissive
licences only (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, CC0, 0BSD,
BSL-1.0 and a few font licences pulled in by the desktop UI). No copyleft
(GPL/LGPL/AGPL) dependency is admitted. Unknown registries warn and git
sources are denied. CI runs `cargo deny --all-features check all`.

**RustSec advisories.** Two gates run in CI and as a pre-push hook:
`cargo audit` (configured by [`.cargo/audit.toml`](../.cargo/audit.toml)) and
`cargo deny`. Their ignore lists **must stay identical**; `deny.toml` carries
the reason for each accepted advisory, `audit.toml` points at it. The accepted
ones are all unmaintained-crate notices or build-time-only issues with no
safe upgrade:

- `audiopus_sys` (via `opus`) unmaintained — no successor; used for encode
  and desktop playback.
- `paste` unmaintained — trivial proc-macro, no patched release.
- `ttf-parser` unmaintained — font parsing in the desktop player only.
- `quick-xml` DoS advisories — build-time Wayland protocol parsing only;
  the upgrade is blocked by the winit → wayland-scanner pin.
- `zbus_names`, `zvariant`, `zvariant_derive` unmaintained — the Linux
  accessibility path (eframe → egui-winit → accesskit → atspi → zbus).
  `accesskit_unix` is at its latest release and still requires atspi 0.29 /
  zbus 5, so zbus 6 is not selectable until accesskit ports to it.

When adding an ignore, add it to **both** files with a reason in `deny.toml`.

The video fixtures under `crates/zmbc-encoder/test-fixtures/` are **not**
covered by the project licence; see [`NOTICE`](../NOTICE).

---

## F. Linux system packages

Needed to build the desktop player (`zmbc-player`: eframe → winit
(X11/Wayland), egui fonts, GTK file dialogs, cpal → ALSA) — and therefore
`cargo build --workspace` — plus ffmpeg (§B). These are exactly the packages
`scripts/dev/setup.sh` installs and CI's `apt-get` step uses.

Debian/Ubuntu:

```bash
sudo apt-get install -y \
  libx11-dev libxkbcommon-dev libwayland-dev \
  libfontconfig1-dev libfreetype-dev libssl-dev \
  libgtk-3-dev libasound2-dev \
  ffmpeg
```

| Package | Needed by |
|---|---|
| `libx11-dev`, `libxkbcommon-dev` | winit X11 backend, keyboard input |
| `libwayland-dev` | winit Wayland backend |
| `libfontconfig1-dev`, `libfreetype-dev` | font discovery and rasterisation |
| `libssl-dev` | TLS for crates that link OpenSSL |
| `libgtk-3-dev` | native file dialogs |
| `libasound2-dev` | cpal ALSA audio backend |
| `ffmpeg` | non-ZMBV encoder inputs, e2e tests, fixture generation |

Other distributions: install the equivalent development packages for each
row above (usually named `*-devel`). macOS and Windows need no
extra system packages for the desktop player beyond ffmpeg for non-ZMBV
inputs.
