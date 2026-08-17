# kf256 Compression benchmarks — raw data

Real-world results from 18 demoscene and DOS captures encoded at
`--keyframe-interval 256` in both modes. All files are lossless — bit-identical
to the source.

> **Interval note:** these runs predate §E.7, which capped GOPs at 255 frames
> and made 255 the encoder default (values above 255 are now clamped to it) —
> re-running today yields ~255-frame GOPs with effectively identical ratios.

See [`README.md`](../README.md) for the condensed takeaways.

> **Note on ZMBV vs. ZMBZ:** the prior `ZMBV` codec (DOSBox) used
> a stateful zlib decoder inside an `.avi` container. The modern
> `ZMBZ` codec keeps zlib as an option (via `--mode zlib`, the closest proxy
> for the prior codec's compression) alongside zstd (the default). All
> `.zmbc` files in this benchmark use the `ZMBZ` codec — the zlib
> column is the apples-to-apples baseline with the prior
> codec's compression engine, while the flatter container layout
> (no RIFF/EBML framing) contributes a further ~2–5 % overhead
> reduction.

## Zstd vs. zlib (video codec)

| Fixture | Frames | Resolution | Format | zlib | zstd | Savings |
|:---|---:|---:|:---|---:|---:|---:|
| astral\_001 | 291 | 720×400 | XRGB8888 | 52 KB | 26 KB | 50% |
| drift\_002 | 647 | 320×200 | XRGB8888 | 2.5 MB | 176 KB | 93% |
| no\_001 | 266 | 640×480 | XRGB8888 | 343 KB | 115 KB | 66% |
| astral\_005 | 672 | 640×400 | XRGB8888 | 7.0 MB | 4.9 MB | 29% |
| dope\_003 | 9,832 | 320×200 | XRGB8888 | 103 MB | 73 MB | 30% |
| drift\_001 | 2,437 | 640×400 | XRGB8888 | 34 MB | 20 MB | 40% |
| no\_004 | 3,091 | 320×200 | XRGB8888 | 38 MB | 28 MB | 28% |
| stuff | 3,838 | 640×400 | XRGB8888 | 74 MB | 47 MB | 37% |
| xtal\_004 | 3,258 | 640×400 | XRGB8888 | 46 MB | 34 MB | 25% |
| astral\_006 | 1,103 | 384×272 | Pal8 | 13 MB | 11 MB | 15% |
| 1337 | 50,817 | 384×272 | Pal8 | 123 MB | 106 MB | 14% |
| andropolis | 19,302 | 384×272 | Pal8 | 50 MB | 42 MB | 17% |
| the-wild-bunch | 17,368 | 384×272 | Pal8 | 45 MB | 37 MB | 17% |
| women\_007 | 11,634 | 320×240 | RGB565 | 64 MB | 48 MB | 25% |

```mermaid
flowchart LR
  subgraph S["zlib vs zstd — size comparison"]
    direction TB
    A["astral_001: 52 KB → 26 KB"]
    B["drift_002: 2.5 MB → 176 KB"]
    C["no_001: 343 KB → 115 KB"]
    D["dope_003: 103 MB → 73 MB"]
    E["drift_001: 34 MB → 20 MB"]
    F["stuff: 74 MB → 47 MB"]
    G["1337: 123 MB → 106 MB"]
    H["the-wild-bunch: 45 MB → 37 MB"]
    I["women_007: 64 MB → 48 MB"]
    J["xtal_004: 46 MB → 34 MB"]
  end
  style S fill:#f0f4ff,stroke:#4a78c8
```

*10 of 14 table fixtures shown; the full table above has all data.*

## FLAC vs. Opus (audio codec)

Video payload is identical between the two variants (both use zstd).

| Fixture | Video payload | Audio (FLAC) | Audio (Opus) | Audio savings |
|:---|---:|---:|---:|---:|
| 1337 | 14 MB | 96 MB | 25 MB | −74 % |
| dope\_003 | 66 MB | 9.6 MB | 2.6 MB | −72 % |
| stuff | 49 MB | 14 KB | 2 KB | −86 % |

## RAW ZMBV-in-AVI vs. repack (pipeline)

The `scripts/zmbv-repack.sh` helper converts the original DOSBox ZMBV-in-AVI
captures into Matroska+FLAC containers with max-level zlib re-compression.
The batch wrapper `scripts/zmbv-repack-all.sh` processes every file in
`avi-raw/`.

| Fixture | Raw AVI | Repack MKV | Change |
|:---|---:|---:|---:|
| 1337 | 225 MiB | 124 MiB | −45 % |
| andropolis | 95 MiB | 51 MiB | −46 % |
| astral\_001 | 0.85 MiB | 0.09 MiB | −90 % |
| astral\_004 | 3.7 MiB | 14 MiB | +271 % |
| astral\_005 | 9.3 MiB | 7.8 MiB | −16 % |
| astral\_006 | 13 MiB | 15 MiB | +18 % |
| dope\_003 | 452 MiB | 409 MiB | −9 % |
| drift\_001 | 219 MiB | 161 MiB | −27 % |
| drift\_002 | 14 MiB | 0.77 MiB | −94 % |
| no\_001 | 1.3 MiB | 0.30 MiB | −76 % |
| no\_003 | 10 MiB | 8.7 MiB | −15 % |
| no\_004 | 45 MiB | 45 MiB | +0 % |
| stuff\_001 | 112 MiB | 83 MiB | −26 % |
| stuff\_002 | 3.5 MiB | 2.7 MiB | −23 % |
| stuff\_003 | 269 MiB | 202 MiB | −25 % |
| the-wild-bunch | 81 MiB | 45 MiB | −45 % |
| women\_007 | 101 MiB | 109 MiB | +8 % |
| xtal\_004 | 495 MiB | 399 MiB | −19 % |
| **Total** | **2.1 GB** | **1.6 GB** | **−22 %** |

## Full pipeline: raw → repack → zmbc zlib → zmbc zstd → zmbc zstd+opus

All `.zmbc` variants use `--keyframe-interval 256`. Sizes in MiB; percentages
show cumulative savings from raw AVI.

| Fixture | Raw AVI (ZMBV+PCM) | Repacked MKV (ZMBV+FLAC) | ZMBC (Zlib+FLAC) | ZMBC (Zstd+FLAC) | ZMBC (Zstd+Opus) |
|:---|---:|---:|---:|---:|---:|
| 1337 | 225 | 124 (−45%) | 123 (−45%) | 106 (−53%) | 36.7 (−84%) |
| andropolis | 94.7 | 51.4 (−46%) | 50.2 (−47%) | 41.6 (−56%) | 19.8 (−79%) |
| dope\_003 | 452 | 409 (−9%) | 103 (−77%) | 72.6 (−84%) | 65.0 (−86%) |
| drift\_001 | 219 | 161 (−26%) | 33.7 (−85%) | 20.1 (−91%) | 20.0 (−91%) |
| drift\_002 | 13.8 | 0.77 (−94%) | 2.5 (−82%) | 0.17 (−99%) | 0.13 (−99%) |
| no\_001 | 1.28 | 0.30 (−76%) | 0.33 (−74%) | 0.11 (−91%) | 0.11 (−91%) |
| no\_003 | 10.3 | 8.71 (−15%) | 10.7 (−4%) | 8.14 (−21%) | 7.68 (−25%) |
| no\_004 | 44.9 | 45.0 (+0%) | 38.5 (−14%) | 27.7 (−38%) | 27.6 (−39%) |
| stuff | 112 | 82.7 (−26%) | 74.5 (−33%) | 46.7 (−58%) | 46.3 (−59%) |
| stuff\_002 | 3.47 | 2.67 (−23%) | 2.99 (−14%) | 2.37 (−32%) | 2.37 (−32%) |
| the-wild-bunch | 81.0 | 44.9 (−45%) | 45.0 (−44%) | 37.4 (−54%) | 14.5 (−82%) |
| women\_007 | 101 | 109 (+8%) | 64.4 (−36%) | 48.5 (−52%) | 46.7 (−54%) |
| xtal\_004 | 495 | 399 (−19%) | 45.8 (−91%) | 34.3 (−93%) | 31.5 (−94%) |
| **Total** | **1,851** | **1,438 (−22%)** | **594 (−68%)** | **446 (−76%)** | **318 (−83%)** |
