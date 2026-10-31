#!/usr/bin/env python3
"""ZMBC S3 Presigned POST — lightweight upload relay.

Receives presigned-POST-style requests from the upload portal and relays
each upload to an S3-compatible object store via `put_object` with SigV4.

Two routes:
  POST /          → return { url, fields, bucket, objectKey }
                     (the upload portal calls this to "negotiate" credentials)
  POST /upload    → receive the actual multipart file upload, relay to S3
  GET  /health    → health-check / liveness probe

Both POST routes require `Authorization: Bearer <PRESIGN_API_TOKEN>` — the
relay writes into the media bucket, so unauthenticated writes are refused
fail-closed (503 when the token is unset, 401 on mismatch).

Environment variables:
  S3_ACCESS_KEY       — S3 access key                      [default: rustfsadmin]
  S3_SECRET_KEY       — S3 secret key                      [default: rustfsadmin]
  S3_REGION           — AWS region                         [default: us-east-1]
  S3_ENDPOINT_URL     — Custom endpoint (for RustFS, MinIO, etc.)
  UPLOAD_BUCKET       — Bucket to receive uploads          [default: upload.example.invalid]
  OBJECT_KEY_PREFIX   — Prefix prepended to every object key [default: media.example.invalid/]
  PORT                — HTTP listen port                    [default: 8001]
  PRESIGN_API_TOKEN   — bearer token required on POST / and POST /upload
                        (required — no default; unset = write routes 503)
  CORS_ALLOW_ORIGINS  — comma-separated allowed origins     [default: http://localhost:5173]
  MAX_UPLOAD_BYTES    — max video payload the relay accepts   [default: 8 GiB]
  RELAY_PUBLIC_URL    — public URL of POST /upload returned by POST /
                        [default: derived from the request's Host header]
  MAX_CONCURRENT_ZMBC — `.zmbc` uploads validated at once    [default: 2]

Object policy: the relay writes these object kinds under the prefix —
`<stem>.zmbc`, `<stem>.mkv` (an AV1 + Opus rendition), 
`<stem>-thumbgrid.avif`, `<stem>.meta.json` — with server-chosen
Content-Type / Cache-Control (client values are ignored). An existing
video is never overwritten (409). A thumbgrid is only accepted with the
upload grant returned by that stem's `.zmbc` upload, so a token holder
cannot replace another video's grid.

An `.mkv` is validated on the way in (`zmbc-inspect container`: a
Matroska file with AV1 video + Opus audio, real geometry and duration)
and stored, but deliberately NOT catalogued: no META stamp, no thumbgrid,
no manifest entry. It stays invisible until the playback work lands — a
card that cannot play is worse than no card. The poller in `catalog-sync`
only ever looks at `.zmbc` keys, so such an object cannot leak into the
catalogue either.

Usage:
  python app.py
  # or
  uvicorn app:app --host 0.0.0.0 --port 8001
"""

import os
import asyncio
import hashlib
import hmac
import json as json_lib
import math
import re
import secrets
import shutil
import struct
import subprocess
import tempfile
import time
import logging
from typing import BinaryIO

import boto3
from botocore.config import Config
from fastapi import FastAPI, HTTPException, UploadFile, File, Form, Request
from fastapi.middleware.cors import CORSMiddleware
from fastapi.responses import JSONResponse
from pydantic import BaseModel, Field

logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(message)s")
log = logging.getLogger("zmbc-s3-presign")

# ── Config from environment ──────────────────────────────────────────────────

ACCESS_KEY = os.environ.get("S3_ACCESS_KEY", "rustfsadmin")
SECRET_KEY = os.environ.get("S3_SECRET_KEY", "rustfsadmin")
REGION = os.environ.get("S3_REGION", "us-east-1")
ENDPOINT_URL = os.environ.get("S3_ENDPOINT_URL", None)
# Placeholder defaults: this code stays platform-generic — real bucket
# names are deployment-specific and must come from env vars / deploy
# scripts (see scripts/dev/up.sh). An unset variable fails loudly
# with a bogus-looking bucket rather than silently adopting upstream's.
UPLOAD_BUCKET = os.environ.get("UPLOAD_BUCKET", "upload.example.invalid")
OBJECT_KEY_PREFIX = os.environ.get("OBJECT_KEY_PREFIX", "media/")
PORT = int(os.environ.get("PORT", "8001"))

# ── Auth / hardening ─────────────────────────────────────────────────────────
# The relay is a WRITE endpoint into the media bucket: both POST routes
# (`/` and `/upload`) require `Authorization: Bearer <PRESIGN_API_TOKEN>`.
# Fail-closed: when the token is unset the write routes refuse to serve
# with a clear 503 instead of silently accepting unauthenticated writes.
# CORS is pinned to the configured site origin(s) (comma-separated), and
# object keys are validated to stay inside the prefix. MAX_UPLOAD_BYTES
# bounds how large a payload the relay will spool to disk.
PRESIGN_API_TOKEN = os.environ.get("PRESIGN_API_TOKEN", "")
CORS_ALLOW_ORIGINS = [
    o.strip()
    for o in os.environ.get("CORS_ALLOW_ORIGINS", "http://localhost:5173").split(",")
    if o.strip()
]
try:
    MAX_UPLOAD_BYTES = int(os.environ.get("MAX_UPLOAD_BYTES", str(8 * 1024 * 1024 * 1024)))
except ValueError:
    log.warning("MAX_UPLOAD_BYTES=%r is not numeric — using 8 GiB",
                os.environ.get("MAX_UPLOAD_BYTES"))
    MAX_UPLOAD_BYTES = 8 * 1024 * 1024 * 1024
MAX_UPLOAD_BYTES = max(MAX_UPLOAD_BYTES, 1)

# Public URL of `POST /upload`, returned by `POST /`. Derived from the Host
# header when unset, which only reflects back to the caller but is wrong
# behind a shared cache — set it in production.
RELAY_PUBLIC_URL = os.environ.get("RELAY_PUBLIC_URL", "").strip()

try:
    MAX_CONCURRENT_ZMBC = max(int(os.environ.get("MAX_CONCURRENT_ZMBC", "2")), 1)
except ValueError:
    MAX_CONCURRENT_ZMBC = 2

# ── Object policy ────────────────────────────────────────────────────────────
# The upload token ships in the public JS bundle (the upload page is
# anonymous), so the token alone must not be enough to damage the catalog.
# The relay therefore writes only these kinds of object, sets their headers
# itself, never overwrites a video, and requires a per-upload grant (below)
# to replace a thumbgrid or poster. `manifest.json`, `.html` or any other
# name is refused: a client-chosen key + Content-Type used to let a token
# holder replace the public catalog or plant `text/html` on the site origin
# (media is proxied same-origin).
_FILENAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,159}$")

# suffix → (kind, Content-Type, Cache-Control, max bytes)
_OBJECT_KINDS: tuple[tuple[str, str, str, str, int], ...] = (
    (".zmbc", "zmbc", "application/octet-stream",
     "public, max-age=31536000, immutable", MAX_UPLOAD_BYTES),
    # AV1 renditions: a Matroska file carrying AV1 video + Opus audio, for
    # captures too large or too noisy for the lossless `.zmbc` budget.
    # Catalogued like a `.zmbc` once it has a grid: the uploader may stage the
    # in-pass grid/poster, otherwise the relay renders the grid server-side.
    (".mkv", "mkv", "video/x-matroska",
     "public, max-age=31536000, immutable", MAX_UPLOAD_BYTES),
    ("-thumbgrid.avif", "thumbgrid", "image/avif",
     "public, max-age=31536000, immutable", 32 * 1024 * 1024),
    (".thumb.avif", "poster", "image/avif",
     "public, max-age=31536000, immutable", 32 * 1024 * 1024),
    (".meta.json", "meta", "application/json",
     "public, max-age=86400, stale-while-revalidate=3600", 256 * 1024),
)

# Multipart envelope allowance on top of the payload when checking
# Content-Length before the body is read.
_FORM_OVERHEAD_BYTES = 64 * 1024

# Lifetime of the grant a video upload returns for its own sidecars.
GRANT_TTL_S = 3600

# ── Server-side upload validation + thumbnails ─────────────────────────────
# Before relaying a `.zmbc` upload to S3, the relay runs the fast
# accept/reject checks (`zmbc-inspect validate` — header chunk + ZIDX
# walk + first-GOP CRC spot-check) on a temp file. Invalid or corrupt
# uploads are rejected with 422 and never reach the bucket, so the
# catalog / CDN can never serve a bad file.
#
# After validation passes, the relay also renders the per-GOP keyframe
# thumbnails (`zmbc-inspect thumbgrid`) and stores the AVIF contact
# sheet alongside the `.zmbc` — the canonical server-side grid that
# moderation emails and PDQ screening consume. The grid is
# always 8 columns × N rows of 160×120 cells (fixed geometry — no
# layout.json sidecar) and every GOP is rendered (no cap).
#
#   ZMBC_INSPECT_BIN  — path to the `zmbc-inspect` binary (default:
#                       `zmbc-inspect` on PATH).
#   VALIDATE_UPLOADS  — "0" disables validation entirely (dev escape
#                       hatch; not recommended). Default: enabled.
#   VALIDATE_TIMEOUT_S— per-file validation timeout (default: 60s).
#   GENERATE_THUMBGRID— "0" skips thumbnail generation (default:
#                       enabled). Best-effort: a thumbgrid failure logs
#                       an error but does NOT reject the (already
#                       validated) `.zmbc` upload.
#   THUMBGRID_TIMEOUT_S — per-file thumbgrid timeout (default: 120s).
ZMBC_INSPECT_BIN = os.environ.get("ZMBC_INSPECT_BIN", "zmbc-inspect")

# ── Stamp .meta.json metadata into the sibling .zmbc's META chunk ────────
# When a `.meta.json` sidecar is uploaded (the studio and upload portal both
# save metadata this way), the relay rewrites the sibling `<stem>.zmbc`'s
# META chunk so the metadata lives inside the .zmbc file itself — not only
# in the sidecar. Uses `zmbc-encoder tags set`, the same mechanism the
# encode farm uses at encode time. Best-effort: a stamp failure is
# logged and never fails the sidecar upload (the sidecar stays the
# authoritative source for display).
ZMBC_ENCODER_BIN = os.environ.get("ZMBC_ENCODER_BIN", "zmbc-encoder")
STAMP_META = os.environ.get("STAMP_META", "1") == "1"
try:
    STAMP_TIMEOUT_S = float(os.environ.get("STAMP_TIMEOUT_S", "60"))
except ValueError:
    log.warning("STAMP_TIMEOUT_S=%r is not numeric — using 60",
                os.environ.get("STAMP_TIMEOUT_S"))
    STAMP_TIMEOUT_S = 60.0
STAMP_TIMEOUT_S = max(STAMP_TIMEOUT_S, 1.0)

# Copy size when spooling an upload to disk. Bounds the relay's memory to this
# regardless of payload size — see `spool_temp_zmbc`.
SPOOL_CHUNK_BYTES = 4 * 1024 * 1024

VALIDATE_UPLOADS = os.environ.get("VALIDATE_UPLOADS", "1") == "1"
try:
    VALIDATE_TIMEOUT_S = float(os.environ.get("VALIDATE_TIMEOUT_S", "60"))
except ValueError:
    log.warning("VALIDATE_TIMEOUT_S=%r is not numeric — using 60",
                os.environ.get("VALIDATE_TIMEOUT_S"))
    VALIDATE_TIMEOUT_S = 60.0
# A non-positive timeout would make every validation TimeoutExpired → 503.
VALIDATE_TIMEOUT_S = max(VALIDATE_TIMEOUT_S, 1.0)

GENERATE_THUMBGRID = os.environ.get("GENERATE_THUMBGRID", "1") == "1"
try:
    THUMBGRID_TIMEOUT_S = float(os.environ.get("THUMBGRID_TIMEOUT_S", "120"))
except ValueError:
    log.warning("THUMBGRID_TIMEOUT_S=%r is not numeric — using 120",
                os.environ.get("THUMBGRID_TIMEOUT_S"))
    THUMBGRID_TIMEOUT_S = 120.0
THUMBGRID_TIMEOUT_S = max(THUMBGRID_TIMEOUT_S, 1.0)

# ── FastAPI app ───────────────────────────────────────────────────────────────

app = FastAPI(title="ZMBC S3 Presign/Relay")


@app.middleware("http")
async def _limit_upload_body(request: Request, call_next):
    """Refuse an oversized `POST /upload` from its Content-Length, before
    Starlette spools the multipart body to disk. Checking the size inside
    the handler came too late: the whole body (up to anything) had already
    been received and written to a temp file. Registered before the CORS
    middleware so the 411/413 still carries CORS headers."""
    if request.method == "POST" and request.url.path == "/upload":
        raw = request.headers.get("content-length")
        if raw is None:
            return JSONResponse({"detail": "Content-Length required"}, status_code=411)
        try:
            length = int(raw)
        except ValueError:
            return JSONResponse({"detail": "invalid Content-Length"}, status_code=400)
        if length > MAX_UPLOAD_BYTES + _FORM_OVERHEAD_BYTES:
            return JSONResponse(
                {"detail": f"upload exceeds MAX_UPLOAD_BYTES ({MAX_UPLOAD_BYTES})"},
                status_code=413,
            )
    return await call_next(request)


app.add_middleware(
    CORSMiddleware,
    allow_origins=CORS_ALLOW_ORIGINS,
    allow_credentials=False,
    allow_methods=["*"],
    allow_headers=["*"],
)


# ── S3 client (lazy initialised) ──────────────────────────────────────────────

_s3_client = None


def get_s3_client():
    global _s3_client
    if _s3_client is None:
        kwargs: dict = {
            "aws_access_key_id": ACCESS_KEY,
            "aws_secret_access_key": SECRET_KEY,
            "region_name": REGION,
            "config": Config(
                signature_version="s3v4",
                s3={"addressing_style": "path"},
            ),
        }
        if ENDPOINT_URL:
            kwargs["endpoint_url"] = ENDPOINT_URL
        _s3_client = boto3.client("s3", **kwargs)
        log.info("S3 client initialised — endpoint=%s bucket=%s",
                 ENDPOINT_URL or f"s3.{REGION}.amazonaws.com", UPLOAD_BUCKET)
    return _s3_client


# ── Upload validation + thumbnails ────────────────────────────────────────────


def _new_temp_zmbc_path() -> str:
    """Reserve an empty temp `.zmbc` path for something else to write into."""
    with tempfile.NamedTemporaryFile(
        prefix="zmbc-stamp-", suffix=".zmbc", delete=False
    ) as tf:
        return tf.name


def _unlink_quietly(path: str | None) -> None:
    """Delete `path` if set, ignoring a missing file or permission error."""
    if not path:
        return
    try:
        os.unlink(path)
    except OSError:
        pass


def spool_temp_zmbc(src: BinaryIO) -> tuple[str, int]:
    """Stream an upload to one temp `.zmbc` file, returning ``(path, size)``.

    Never holds the payload in memory. `await file.read()` would, and a
    multi-gigabyte `.zmbc` — which the upload page can now produce, since it
    streams the file straight off disk instead of reading it into a buffer —
    would take the service down with it.

    The temp file is what validation, thumbgrid rendering and the S3 transfer
    all read from, so the payload touches disk exactly once.
    """
    src.seek(0)
    with tempfile.NamedTemporaryFile(
        prefix="zmbc-upload-", suffix=".zmbc", delete=False
    ) as tf:
        shutil.copyfileobj(src, tf, length=SPOOL_CHUNK_BYTES)
        return tf.name, tf.tell()


def _run_validator(subcommand: str, label: str, path: str) -> tuple[bool, str]:
    """Run one `zmbc-inspect <subcommand>` check on an uploaded temp file.

    Returns ``(ok, detail)`` — ``detail`` carries the validator's reason
    on rejection (first failed check) or the VALID summary on success.

    Raises ``HTTPException(503)`` if validation is configured but the
    validator binary cannot be executed (fail-closed: we must never
    silently accept an unvalidated upload).
    """
    try:
        proc = subprocess.run(
            [ZMBC_INSPECT_BIN, subcommand, path],
            capture_output=True,
            text=True,
            timeout=VALIDATE_TIMEOUT_S,
        )
        if proc.returncode == 0:
            return True, (proc.stdout or "").strip()
        reason = (proc.stderr or proc.stdout or "").strip()
        # Log the exit code so a misconfigured/stale validator binary
        # (e.g. one without the subcommand, exit 2) is distinguishable
        # from a genuinely invalid file (exit 1).
        log.warning(
            "Validator rejected %s upload: exit=%d reason=%s",
            label,
            proc.returncode,
            reason.splitlines()[0] if reason else "(no output)",
        )
        return False, reason or f"validator exited with code {proc.returncode}"
    except FileNotFoundError:
        log.error(
            "zmbc-inspect binary '%s' not found — refusing unvalidated upload "
            "(set ZMBC_INSPECT_BIN or VALIDATE_UPLOADS=0)",
            ZMBC_INSPECT_BIN,
        )
        raise HTTPException(status_code=503, detail="upload validator unavailable")
    except subprocess.TimeoutExpired:
        log.error("zmbc-inspect %s timed out after %.0fs", subcommand, VALIDATE_TIMEOUT_S)
        raise HTTPException(status_code=503, detail="upload validator timed out")


def validate_zmbc(path: str) -> tuple[bool, str]:
    """`zmbc-inspect validate` — header chunk + ZIDX walk + CRC spot-check."""
    return _run_validator("validate", ".zmbc", path)


def validate_container(path: str) -> tuple[bool, str]:
    """`zmbc-inspect container` — an AV1-rendition check on an MKV upload:
    EBML magic + DocType, the Segment size rule, `Info` (Duration,
    TimestampScale) and `Tracks` (AV1 video + Opus audio, real geometry).
    A few hundred bytes off the front, so multi-gigabyte renditions are
    checked without reading them.
    """
    return _run_validator("container", ".mkv", path)


def generate_thumbgrid(src_path: str) -> bytes | None:
    """Render the per-GOP keyframe grid for the validated temp video.

    Runs ``zmbc-inspect thumbgrid`` (both containers) on the given temp file
    (reused from validation — the body is never written to disk twice) and
    returns the AVIF grid bytes (8 columns × N rows of 160×120 cells, every
    GOP rendered — no layout.json sidecar). Best-effort: returns ``None``
    (with a logged error) on any failure — the caller has already
    validated the file, so thumbnails are supplementary and must never
    block the upload.
    """
    out_path = None
    try:
        with tempfile.NamedTemporaryFile(
            prefix="zmbc-thumbgrid-", suffix=".avif", delete=False
        ) as tf:
            out_path = tf.name
        cmd = [ZMBC_INSPECT_BIN, "thumbgrid", src_path, "--output", out_path]
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=THUMBGRID_TIMEOUT_S,
        )
        if proc.returncode != 0:
            reason = (proc.stderr or proc.stdout or "").strip()
            log.error("thumbgrid failed (exit=%d): %s", proc.returncode,
                      reason.splitlines()[0] if reason else "(no output)")
            return None

        avif = open(out_path, "rb").read()
        log.info("thumbgrid rendered → %d-byte AVIF", len(avif))
        return avif
    except FileNotFoundError:
        log.error("zmbc-inspect binary '%s' not found — skipping thumbgrid",
                  ZMBC_INSPECT_BIN)
        return None
    except subprocess.TimeoutExpired:
        log.error("thumbgrid timed out after %.0fs — skipping", THUMBGRID_TIMEOUT_S)
        return None
    except OSError as exc:
        log.error("thumbgrid I/O error: %s — skipping", exc)
        return None
    finally:
        if out_path:
            try:
                os.unlink(out_path)
            except OSError:
                pass


# ── Stamp sidecar metadata into the .zmbc META chunk ────────────────────


def _sidecar_const_fields(sidecar: dict) -> list[tuple[str, str]]:
    """Map a `.meta.json` sidecar to the constant META-chunk fields.

    Mirrors the encode farm's `_stamp_zmbc_meta_chunk` key selection
    (title, author, type, platform, pouet_id, release_date, release_party,
    compo, ranked, popularity). Values become strings — the META chunk is a
    string→string map. Empty values are dropped (removal semantics belong
    to `tags set`; the sidecar never asks to delete a key).
    """
    fields: list[tuple[str, str]] = []
    if not isinstance(sidecar, dict):
        return fields

    def add(key: str, value: object) -> None:
        if value is None:
            return
        if isinstance(value, (str, int, float)) and not isinstance(value, bool):
            if isinstance(value, float) and not math.isfinite(value):
                return
            s = str(value).strip()
            if s and s.lower() not in ("nan", "inf", "-inf"):
                fields.append((key, s))

    def first_string(val: object) -> str | None:
        if isinstance(val, str):
            s = val.strip()
            return s if s else None
        if isinstance(val, list):
            for item in val:
                if isinstance(item, str):
                    s = item.strip()
                    if s:
                        return s
        return None

    add("title", sidecar.get("title"))
    # `author` is the META-chunk convention; the sidecar stores it as
    # `group` (or the first string entry of `groups`, like the farm does).
    add("author", first_string(sidecar.get("group")) or first_string(sidecar.get("groups")))
    # Prefer the full `platforms` list; fall back to the legacy single
    # `platform` field (META stores the primary platform).
    add("platform", first_string(sidecar.get("platforms")) or first_string(sidecar.get("platform")))
    add("type", sidecar.get("type"))
    add("pouet_id", sidecar.get("pouet_id"))
    add("release_date", sidecar.get("releaseDate"))
    add("release_party", sidecar.get("releaseParty"))
    add("compo", sidecar.get("compo"))
    add("ranked", sidecar.get("ranked"))
    add("popularity", sidecar.get("popularity"))
    return fields


def file_digest(path: str) -> str:
    """SHA-256 of a file, read in chunks so size does not matter."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(SPOOL_CHUNK_BYTES), b""):
            h.update(chunk)
    return h.hexdigest()


def stamp_meta_in_file(path: str, fields: list[tuple[str, str]]) -> bool | None:
    """Rewrite the META chunk of the `.zmbc` at `path`, in place.

    Runs `zmbc-encoder tags set` on the file (the same mechanism the farm uses
    at encode time). Returns ``True`` when the file's contents changed,
    ``False`` when the stamp was a no-op, and ``None`` on failure (logged) —
    the caller must never fail the upload because of a stamp error.

    Takes a path rather than bytes: the sibling `.zmbc` can be gigabytes, and
    the CLI needs a file anyway, so passing bytes meant holding the whole file
    in memory three times over (the download, this function's temp copy, and
    the re-upload body) for a metadata edit that touches a few hundred bytes.
    """
    try:
        before = file_digest(path)
        cmd = [ZMBC_ENCODER_BIN, "tags", "set", "--input", path]
        for k, v in fields:
            cmd.extend(["--meta", f"{k}={v}"])
        proc = subprocess.run(
            cmd, capture_output=True, text=True, timeout=STAMP_TIMEOUT_S
        )
        if proc.returncode != 0:
            reason = (proc.stderr or proc.stdout or "").strip()
            log.error("META stamp failed (exit=%d): %s", proc.returncode,
                      reason.splitlines()[0] if reason else "(no output)")
            return None
        return file_digest(path) != before
    except FileNotFoundError:
        log.error("zmbc-encoder binary '%s' not found — skipping META stamp "
                  "(set ZMBC_ENCODER_BIN or STAMP_META=0)", ZMBC_ENCODER_BIN)
        return None
    except subprocess.TimeoutExpired:
        log.error("META stamp timed out after %.0fs — skipping", STAMP_TIMEOUT_S)
        return None
    except OSError as exc:
        log.error("META stamp I/O error: %s — skipping", exc)
        return None


# ── Manifest update (post-upload catalog) ──────────────────────────────────
# After a .zmbc file is successfully uploaded to S3, the relay updates the
# bucket's manifest.json so the web player's browse grid reflects the new
# video without a manual catalog rebuild.
#
# The manifest lives at `{OBJECT_KEY_PREFIX}manifest.json` (default
# `lowres-stream/manifest.json`) — the SAME key nginx proxies for
# `/manifest.json` (examples/self-host/prod/nginx.conf and
# examples/self-host/staging/nginx.conf) and the key documented as the global
# catalog in examples/self-host/staging/README.md. Writing it at the bucket
# root instead would make the catalog invisible to the web player.

MANIFEST_KEY = os.environ.get(
    "MANIFEST_KEY", f"{OBJECT_KEY_PREFIX}manifest.json"
)
UPLOAD_MANIFEST = os.environ.get("UPLOAD_MANIFEST", "1") == "1"

# ── Startup self-check: MANIFEST_KEY vs nginx proxy target ──────────────
# nginx proxies `/manifest.json` to `{OBJECT_KEY_PREFIX}manifest.json`
# (examples/self-host/prod/nginx.conf and examples/self-host/staging/nginx.conf).
# An explicitly overridden MANIFEST_KEY that points anywhere else would make
# the web player fetch a key the relay never writes — an empty catalog that
# only shows up at runtime. Warn loudly at startup so a misconfiguration is
# caught on deploy, not after a user reports missing videos.
def _check_manifest_key_alignment() -> None:
    expected = f"{OBJECT_KEY_PREFIX}manifest.json"
    if MANIFEST_KEY != expected:
        log.warning(
            "MANIFEST_KEY=%r does not match the key nginx proxies for "
            "/manifest.json (%r) — the web player would not see the catalog. "
            "Leave MANIFEST_KEY unset or set it to %r.",
            MANIFEST_KEY, expected, expected,
        )
    else:
        log.info(
            "Manifest key aligned with nginx proxy target: %s", MANIFEST_KEY
        )


_check_manifest_key_alignment()


# ── Stable video ids (title slug + short hash) ────────────────────────────
# Every catalog entry gets a stable `id` — `"<title-slug>-<4-hex>"` — used
# as the web player's `#/watch?id=...` route key so links survive file
# renames. The algorithm is shared with the web player (`entryId()` in
# manifest.ts), the encode farm, and the operator catalog tooling: FNV-1a 32-bit over the
# object key / url (low 16 bits) for uniqueness, plus a slug of the title
# for readability. Deterministic per (title, url), so regenerating a
# manifest keeps ids stable — and a writer that preserves existing entries
# keeps their ids across title edits.


def slugify_title(text: str, max_len: int = 48) -> str:
    """Deterministic URL slug for a video title: lowercase, runs of non
    alphanumerics collapsed to `-`, trimmed, capped at `max_len`. Mirrors
    the web player's `titleSlug()`."""
    slug = re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")
    slug = slug[:max_len].rstrip("-")
    return slug or "video"


def make_media_id(title: str, url: str) -> str:
    """`<title-slug>-<4-hex>` unique video id for a manifest entry."""
    h = 0x811C9DC5
    for b in url.encode("utf-8"):
        h ^= b
        h = (h * 0x01000193) & 0xFFFFFFFF
    return f"{slugify_title(title)}-{h & 0xFFFF:04x}"


def _read_zmbc_header_from_path(path: str | None) -> dict | None:
    """Parse a `.zmbc` header by reading only the first 44 bytes of a file.

    The manifest update needs the header, not the payload — reading the whole
    file for it would reintroduce exactly the memory problem that spooling to
    disk removes.
    """
    if not path:
        return None
    try:
        with open(path, "rb") as f:
            return parse_zmbc_header_from_bytes(f.read(44))
    except OSError as exc:
        log.warning("Cannot read .zmbc header from %s: %s", path, exc)
        return None


def parse_zmbc_header_from_bytes(data: bytes) -> dict | None:
    """Parse ZMBC header info from raw bytes (in-memory, no subprocess).

    Returns a dict with width, height, frame_count, framerate_num,
    framerate_den, pixel_format, compression, audio_codec, or None if the
    data doesn't look like a valid ZMBC file.
    """
    if len(data) < 44:
        return None
    # Verify chunk envelope: fourcc "ZMBC" at offset 0.
    if data[0:4] != b"ZMBC":
        return None
    # Content starts at offset 12 (past the 12-byte chunk envelope).
    content = data[12:44]
    if len(content) < 32:
        return None

    version, width, height, pixel_format, compression = struct.unpack_from(
        "<HHHBB", content, 0
    )
    if version != 1:
        return None

    audio_codec, audio_channels, audio_bits, audio_sample_rate = (
        struct.unpack_from("<BBBI", content, 8)
    )
    # Sanitize and validate audio metadata parameters to prevent malformed values
    if audio_channels > 32 or audio_sample_rate > 1000000 or audio_bits > 64:
        return None

    framerate_num, framerate_den, frame_count, flags, dar = struct.unpack_from(
        "<IIIBB", content, 15
    )
    # u24 gop_count in the 3 bytes right after `dar` (offset 29..32).
    gop_count = (
        content[29] | (content[30] << 8) | (content[31] << 16)
    ) if len(content) >= 32 else 0

    return {
        "width": width,
        "height": height,
        "frameCount": frame_count,
        "gopCount": gop_count,
        "framerateNum": framerate_num,
        "framerateDen": framerate_den,
        "pixelFormat": pixel_format,
        "compression": compression,
        "audioCodec": audio_codec,
    }


# Serialises the manifest read-modify-write. Two concurrent uploads each
# read the old manifest and the last write won, dropping the other entry.
# (One relay process; a second writer such as the operator catalog tooling is not covered.)
_manifest_lock = asyncio.Lock()


async def update_manifest_in_s3(
    client,
    bucket: str,
    object_key: str,
    header_info: dict,
    thumbgrid_key: str | None,
) -> None:
    """Read the bucket's manifest.json, upsert an entry for the new .zmbc,
    and write it back. Best-effort: failures are logged but never fail the
    upload (the file is already in the bucket)."""
    async with _manifest_lock:
        await _update_manifest_in_s3_locked(client, bucket, object_key, header_info, thumbgrid_key)


async def _update_manifest_in_s3_locked(
    client, bucket: str, object_key: str, header_info: dict, thumbgrid_key: str | None
) -> None:
    try:
        # 1. Read current manifest from S3 (or start fresh).
        manifest: dict
        try:
            resp = await asyncio.to_thread(
                client.get_object,
                Bucket=bucket,
                Key=MANIFEST_KEY,
            )
            body = await asyncio.to_thread(resp["Body"].read)
            manifest = json_lib.loads(body.decode("utf-8", "replace"))
        except Exception:
            # No existing manifest — create an empty one.
            manifest = {
                "version": 1,
                "baseUrl": "/",
                "entries": [],
            }

        entries: list[dict] = manifest.get("entries", [])

        # 2. Derive display title from the object key stem.
        stem = object_key.rsplit("/", 1)[-1]
        if stem.endswith(".zmbc"):
            stem = stem[:-5]
        title = stem.replace("_", " ").replace("-", " ").title().strip()

        # 3. Build the manifest entry.
        entry: dict = {
            "url": object_key,
            "title": title,
            **header_info,
        }
        if thumbgrid_key:
            entry["thumbnail"] = thumbgrid_key

        # 4. Upsert: replace existing entry with the same url, or append.
        #    Preserve the entry's stable id across re-uploads (a title edit
        #    must not break `#/watch?id=` links); assign one for new videos.
        found = False
        for i, existing in enumerate(entries):
            if existing.get("url") == object_key:
                entry["id"] = existing.get("id") or make_media_id(title, object_key)
                entries[i] = entry
                found = True
                break
        if not found:
            entry["id"] = make_media_id(title, object_key)
            entries.append(entry)

        manifest["entries"] = entries

        # 5. Write back to S3.
        await asyncio.to_thread(
            client.put_object,
            Bucket=bucket,
            Key=MANIFEST_KEY,
            Body=json_lib.dumps(manifest, indent=2).encode("utf-8"),
            ContentType="application/json",
            CacheControl="no-cache",
        )
        log.info(
            "Manifest updated: %s — %d entries total",
            object_key,
            len(entries),
        )
    except Exception as exc:
        log.error("Manifest update failed (non-fatal): key=%s error=%s",
                  object_key, exc)


# ── Manifest metadata merge (.meta.json sidecar → manifest entry) ─────────────
# The `.zmbc` upsert above only carries the header + a filename-derived title.
# The metadata the upload portal / studio collect (platforms, type, groups,
# uploader, release party, year, …) arrives in the `.meta.json` sidecar that
# follows — and the browse page builds its filter categories (platform / type /
# group / uploader / party / year) from manifest entries only. Without this merge
# relay-written catalogs render every filter menu empty even though the watch
# page shows the tags (it reads the sidecar directly). Mirror the field set the
# operator catalog regenerator preserves; `uploader` and `rankStatus` are frontend-only
# (the META chunk has no slot for them).

_SIDECAR_MANIFEST_FIELDS = (
    "title", "description", "tags", "group", "groups", "pouet_id",
    "platform", "platforms", "type", "releaseDate", "releaseParty",
    "compo", "ranked", "rankStatus", "popularity", "visibility", "uploader",
)


_SIDECAR_LIST_FIELDS = {"tags", "groups", "platforms"}
_SIDECAR_INT_FIELDS = {"pouet_id", "ranked"}
_SIDECAR_FLOAT_FIELDS = {"popularity"}
_SIDECAR_VISIBILITY = {"public", "unlisted", "private"}
_SIDECAR_MAX_STR = 2000
_SIDECAR_MAX_LIST = 64


def _sidecar_field_value(field: str, value):
    """Type-check one sidecar value; `None` drops it.

    The sidecar is untrusted JSON: a dict, a huge string or a
    non-numeric `pouet_id` used to be copied into the public manifest
    as-is, where the browse page renders it and catalog tooling
    coerces it with `int()`.
    """
    if field in _SIDECAR_LIST_FIELDS:
        if not isinstance(value, list):
            return None
        items = [v.strip()[:200] for v in value if isinstance(v, str) and v.strip()]
        return items[:_SIDECAR_MAX_LIST] or None
    if field in _SIDECAR_INT_FIELDS:
        if isinstance(value, bool):
            return None
        if isinstance(value, int):
            return value
        if isinstance(value, str) and value.strip().isdigit():
            return int(value.strip())
        return None
    if field in _SIDECAR_FLOAT_FIELDS:
        # A bool is an int in Python, and a numeric *string* arrives from the
        # studio's form fields — both used to be dropped (or accepted, for the
        # bool), so a legitimate popularity was silently lost.
        if isinstance(value, bool):
            return None
        if isinstance(value, (int, float, str)):
            try:
                val = float(value)
                if math.isfinite(val):
                    return val
            except (ValueError, TypeError):
                return None
        return None
    if field == "visibility":
        return value if value in _SIDECAR_VISIBILITY else None
    if isinstance(value, str):
        v = value.strip()
        return v[:_SIDECAR_MAX_STR] or None
    return None


def _sidecar_manifest_fields(sidecar: dict) -> dict:
    """Whitelist and type-check the sidecar keys that belong in a manifest
    entry.

    Empty or ill-typed values are dropped (absent field). Lists keep up to
    64 string items — the entry's `groups` / `platforms` arrays are what the
    browse filter menus are built from.
    """
    out: dict = {}
    if not isinstance(sidecar, dict):
        return out
    for field in _SIDECAR_MANIFEST_FIELDS:
        value = sidecar.get(field)
        if value is None:
            continue
        clean = _sidecar_field_value(field, value)
        if clean is not None:
            out[field] = clean
    return out


async def update_manifest_metadata_in_s3(
    client, bucket: str, zmbc_key: str, metadata: dict
) -> None:
    """Merge `.meta.json` sidecar metadata into the manifest entry for a
    `.zmbc` key.

    The `.zmbc` upload upserts the entry with header info + a derived title;
    the metadata form values arrive in the `.meta.json` sidecar that follows
    the `.zmbc` in the upload flow. This merge makes a freshly-uploaded (or
    studio-edited) video immediately filterable on the browse page. Best-
    effort: failures are logged but never fail the sidecar upload.
    """
    async with _manifest_lock:
        await _update_manifest_metadata_locked(client, bucket, zmbc_key, metadata)


async def _update_manifest_metadata_locked(
    client, bucket: str, zmbc_key: str, metadata: dict
) -> None:
    try:
        manifest: dict
        try:
            resp = await asyncio.to_thread(
                client.get_object, Bucket=bucket, Key=MANIFEST_KEY
            )
            body = await asyncio.to_thread(resp["Body"].read)
            manifest = json_lib.loads(body.decode("utf-8", "replace"))
        except Exception:
            # No manifest yet — nothing to merge into (the .zmbc upsert is
            # the only place that creates entries).
            return
        entries = manifest.get("entries", [])
        found = None
        for i, existing in enumerate(entries):
            if existing.get("url") == zmbc_key:
                found = i
                break
        if found is None:
            # The .zmbc upsert creates entries; a missing one means the video
            # never landed here (or its header failed to parse) — leave the
            # catalog alone rather than inventing a half-baked entry.
            log.debug("Manifest metadata merge skipped: no entry for %s", zmbc_key)
            return
        merged = {**entries[found], **metadata}
        if merged == entries[found]:
            return
        entries[found] = merged
        manifest["entries"] = entries
        await asyncio.to_thread(
            client.put_object,
            Bucket=bucket,
            Key=MANIFEST_KEY,
            Body=json_lib.dumps(manifest, indent=2).encode("utf-8"),
            ContentType="application/json",
            CacheControl="no-cache",
        )
        log.info(
            "Manifest metadata merged: %s — %d field(s)",
            zmbc_key, len(metadata),
        )
    except Exception as exc:
        log.error("Manifest metadata merge failed (non-fatal): key=%s error=%s",
                  zmbc_key, exc)


# ── Request / response schemas ────────────────────────────────────────────────


class PresignRequest(BaseModel):
    filename: str = Field(..., description="Object key suffix (file name)")
    fileSize: int = Field(0, description="File size in bytes")
    contentType: str = Field("application/octet-stream")
    cacheControl: str = Field("public, max-age=31536000, immutable")


class PresignResponse(BaseModel):
    url: str
    fields: dict[str, str]
    bucket: str
    objectKey: str


# ── Auth ──────────────────────────────────────────────────────────────────────


def _require_token(request: Request) -> None:
    """Enforce `Authorization: Bearer <PRESIGN_API_TOKEN>` on write routes.

    Fail-closed: an unset token refuses the request with a clear 503 (the
    relay must not silently accept unauthenticated writes); a wrong token
    is a 401.
    """
    if not PRESIGN_API_TOKEN:
        raise HTTPException(
            status_code=503,
            detail="PRESIGN_API_TOKEN is not configured — refusing unauthenticated upload",
        )
    auth = request.headers.get("authorization", "")
    if not auth.startswith("Bearer "):
        raise HTTPException(status_code=401, detail="missing bearer token")
    presented = auth[len("Bearer "):].strip()
    if not secrets.compare_digest(presented, PRESIGN_API_TOKEN):
        raise HTTPException(status_code=401, detail="invalid bearer token")


def _validate_object_key(key: str) -> str:
    """Validate an object key stays inside the configured prefix.

    The relay only ever writes `{OBJECT_KEY_PREFIX}{filename}`; anything
    that would escape the prefix (a `..` segment or any `/` beyond the
    prefix itself) is rejected rather than normalized. Returns the
    normalized key (prefix guaranteed) or raises 400.
    """
    if not key.startswith(OBJECT_KEY_PREFIX):
        log.warning("Key '%s' missing prefix — prepending '%s'", key, OBJECT_KEY_PREFIX)
        key = f"{OBJECT_KEY_PREFIX}{key}"
    rest = key[len(OBJECT_KEY_PREFIX):]
    if not rest:
        raise HTTPException(status_code=400, detail="empty object key")
    if ".." in rest or "/" in rest:
        raise HTTPException(
            status_code=400,
            detail="object key must be a bare filename inside the prefix",
        )
    # Letters, digits, `.`, `_`, `-` only: no control characters (log
    # injection), no spaces or quotes in public URLs.
    if not _FILENAME_RE.match(rest):
        raise HTTPException(
            status_code=400,
            detail="object filename may only contain letters, digits, '.', '_' and '-'",
        )
    return key


def _object_kind(key: str) -> tuple[str, str, str, int]:
    """`(kind, content_type, cache_control, max_bytes)` for an allowed key,
    else 400. The suffix alone decides the headers — never the client."""
    lower = key.lower()
    for suffix, kind, ctype, cache, max_bytes in _OBJECT_KINDS:
        if lower.endswith(suffix) and len(key) > len(OBJECT_KEY_PREFIX) + len(suffix):
            return kind, ctype, cache, max_bytes
    raise HTTPException(
        status_code=400,
        detail=(
            "only <name>.zmbc, <name>.mkv, <name>-thumbgrid.avif, "
            "<name>.thumb.avif and <name>.meta.json can be uploaded"
        ),
    )


_SIDECAR_SUFFIX = {
    "thumbgrid": "-thumbgrid.avif",
    "poster": ".thumb.avif",
}


def _video_keys_for(key: str, kind: str) -> tuple[str, ...]:
    """Video keys a sidecar belongs to (the key itself for a video).

    A grid/poster is derived from the stem, so it may belong to either a
    `.zmbc` or an AV1 `.mkv` rendition of the same capture. Both are valid
    grant targets; the caller accepts any one of them.
    """
    suffix = _SIDECAR_SUFFIX.get(kind)
    if suffix is None:
        return (key,)
    stem = key[: -len(suffix)]
    return (f"{stem}.zmbc", f"{stem}.mkv")


def _make_grant(video_key: str, now: float | None = None) -> str:
    """HMAC grant for the sidecars of a video this relay just stored:
    `<expiry>.<hex mac>`, keyed on the relay token (server-side secret —
    the grant cannot be forged from the public bundle, only obtained by
    uploading a NEW video)."""
    exp = int((now if now is not None else time.time()) + GRANT_TTL_S)
    mac = hmac.new(PRESIGN_API_TOKEN.encode(), f"{video_key}\n{exp}".encode(), hashlib.sha256)
    return f"{exp}.{mac.hexdigest()}"


def _grant_valid(video_key: str, grant: str, now: float | None = None) -> bool:
    try:
        exp_s, mac = grant.split(".", 1)
        exp = int(exp_s)
    except ValueError:
        return False
    if exp < (now if now is not None else time.time()):
        return False
    want = hmac.new(PRESIGN_API_TOKEN.encode(), f"{video_key}\n{exp}".encode(), hashlib.sha256)
    return hmac.compare_digest(mac, want.hexdigest())


def _object_exists(client, key: str) -> bool:
    """HEAD the key; False only on a definite 404."""
    try:
        client.head_object(Bucket=UPLOAD_BUCKET, Key=key)
        return True
    except Exception as exc:  # noqa: BLE001 - botocore ClientError or transport
        code = str(getattr(exc, "response", {}).get("Error", {}).get("Code", ""))
        if code in ("404", "NoSuchKey", "NotFound"):
            return False
        raise


def _upload_size(file: UploadFile) -> int:
    """Size of the (already spooled) upload without reading it."""
    f = file.file
    pos = f.tell()
    f.seek(0, os.SEEK_END)
    size = f.tell()
    f.seek(pos)
    return size


_zmbc_slots = asyncio.Semaphore(MAX_CONCURRENT_ZMBC)


# ── Routes ────────────────────────────────────────────────────────────────────


@app.get("/health")
async def health():
    return {"status": "ok", "service": "zmbc-s3-presign"}


@app.post("/", response_model=PresignResponse)
async def create_presigned_post(req: PresignRequest, request: Request):
    """Return upload credentials compatible with the upload portal's
    presigned-POST contract.

    In the dev environment we use a relay approach: return our own
    ``/upload`` endpoint as the upload URL.  The browser POSTs the
    multipart form to that endpoint, and we relay the file to S3 via
    ``put_object`` with AWS SigV4 signing.

    In production (with real S3) this route would instead call
    ``boto3.S3.Client.generate_presigned_post()`` and return the
    real presigned S3 URL + fields.
    """
    _require_token(request)
    object_key = _validate_object_key(f"{OBJECT_KEY_PREFIX}{req.filename}")
    _object_kind(object_key)  # refuse disallowed names up front

    # Prefer the configured public URL; otherwise derive it from the
    # request so dev works regardless of port or proxy.
    if RELAY_PUBLIC_URL:
        relay_url = RELAY_PUBLIC_URL
    else:
        scheme = request.url.scheme
        host = request.headers.get("host", f"localhost:{PORT}")
        relay_url = f"{scheme}://{host}/upload"

    log.info("Presign request: filename=%s size=%s → key=%s relay=%s",
             req.filename, req.fileSize, object_key, relay_url)

    return PresignResponse(
        url=relay_url,
        fields={"key": object_key},
        bucket=UPLOAD_BUCKET,
        objectKey=object_key,
    )


@app.post("/upload")
async def upload_file(
    request: Request,
    key: str = Form(...),
    grant: str = Form(""),
    file: UploadFile = File(...),
):
    """Receive a multipart file upload from the browser and relay it to S3.

    The client's `Content-Type` / `Cache-Control` form fields are ignored:
    headers come from the object kind (see `_OBJECT_KINDS`)."""
    _require_token(request)
    key = _validate_object_key(key)
    kind, content_type, cache_control, max_bytes = _object_kind(key)
    client = get_s3_client()

    # `zmbc` = the lossless container; `mkv` = an AV1 + Opus rendition of a
    # capture that does not fit it. Both are videos: spooled to disk, size
    # capped, validated — but only `.zmbc` is catalogued (phase A).
    is_zmbc = kind == "zmbc"
    is_video = kind in ("zmbc", "mkv")

    # Per-kind size cap, checked on the spooled upload before anything is
    # read into memory (sidecars used to be read whole, up to 8 GiB).
    declared_size = _upload_size(file)
    if declared_size > max_bytes:
        raise HTTPException(
            status_code=413,
            detail=f"{kind} upload exceeds {max_bytes} bytes",
        )

    # Never overwrite a video; replacing a grid/poster needs this stem's grant.
    if is_video:
        if await asyncio.to_thread(_object_exists, client, key):
            raise HTTPException(status_code=409, detail="a video with this name already exists")
    elif kind in _SIDECAR_SUFFIX:
        if not any(_grant_valid(video_key, grant) for video_key in _video_keys_for(key, kind)):
            raise HTTPException(
                status_code=403,
                detail=f"{kind} uploads need the grant returned by the video upload",
            )

    # `.zmbc` payloads are spooled to disk and never held in memory: they are the
    # large ones (the upload page streams multi-gigabyte files straight off disk),
    # and validation, thumbgrid and the S3 transfer all want a path anyway.
    # Sidecars (`.meta.json`, thumbnails) are small and are still read into
    # memory — the META-stamp step below parses the JSON.
    tmp_path = None
    body = b""
    if is_video:
        # Bounded concurrency: validation + thumbgrid run up to 60 + 120 s
        # each in the thread pool; unbounded parallel uploads starved it.
        await _zmbc_slots.acquire()
        try:
            tmp_path, size = await asyncio.to_thread(spool_temp_zmbc, file.file)
        except BaseException:
            _zmbc_slots.release()
            raise
    else:
        body = await file.read()
        size = len(body)
        if kind == "meta":
            try:
                parsed = json_lib.loads(body.decode("utf-8"))
            except (ValueError, UnicodeDecodeError):
                raise HTTPException(status_code=422, detail="metadata sidecar is not valid JSON")
            if not isinstance(parsed, dict):
                raise HTTPException(status_code=422, detail="metadata sidecar must be a JSON object")

    # ── Size cap: never spool/relay more than MAX_UPLOAD_BYTES ──
    # An anonymous caller must not be able to exhaust the relay's disk via
    # attacker-sized payloads (the `.zmbc` path streams to a temp file
    # before this check — the cap bounds how far that can go).
    if size > max_bytes:
        _unlink_quietly(tmp_path)
        if is_video:
            _zmbc_slots.release()
        log.warning("Upload rejected: too large key=%s size=%d > %d",
                    key, size, MAX_UPLOAD_BYTES)
        raise HTTPException(
            status_code=413,
            detail=f"upload exceeds MAX_UPLOAD_BYTES ({MAX_UPLOAD_BYTES})",
        )

    log.info("Relay upload: key=%s filename=%r content-type=%s size=%.1f KB",
             key, (file.filename or "?")[:200], content_type, size / 1024)

    if is_video and size == 0:
        _unlink_quietly(tmp_path)
        _zmbc_slots.release()
        raise HTTPException(status_code=422, detail="empty upload")
    thumb_key: str | None = None
    try:
        # ── Server-side validation before the object hits S3 ──
        # Only video payloads are validated (`.zmbc` by `validate`, an AV1
        # `.mkv` by `container`); sidecars (.meta.json, thumbnails) pass
        # through as before. The temp file spooled above is reused by
        # validation AND thumbgrid, so the payload is only written to disk
        # once.
        if VALIDATE_UPLOADS and is_video:
            validator = validate_zmbc if is_zmbc else validate_container
            extension = ".zmbc" if is_zmbc else ".mkv"
            ok, detail = await asyncio.to_thread(validator, tmp_path)
            if not ok:
                log.warning("Upload rejected by validator: key=%s reason=%s", key, detail)
                raise HTTPException(status_code=422, detail=f"invalid {extension}: {detail}")
            log.info("Upload validated: key=%s — %s", key,
                     detail.splitlines()[0] if detail else "OK")

        # Run the sync boto3 transfer in a worker thread — it must not stall
        # the event loop (same reasoning as validate/thumbgrid).
        #
        # `.zmbc` goes through `upload_file`, which streams from the path and
        # switches to multipart on its own for large objects. `put_object` would
        # have to hold the whole body in memory and is capped at 5 GB per object.
        try:
            if is_video:
                await asyncio.to_thread(
                    client.upload_file,
                    tmp_path,
                    UPLOAD_BUCKET,
                    key,
                    ExtraArgs={
                        "ContentType": content_type,
                        "CacheControl": cache_control,
                    },
                )
            else:
                await asyncio.to_thread(
                    client.put_object,
                    Bucket=UPLOAD_BUCKET,
                    Key=key,
                    Body=body,
                    ContentType=content_type,
                    CacheControl=cache_control,
                )
        except Exception as exc:
            # Details (endpoint, bucket) go to the log, not to the client.
            log.error("S3 upload failed: key=%s error=%s", key, exc)
            raise HTTPException(status_code=500, detail="S3 upload failed")

        # ── Stamp .meta.json metadata into the sibling .zmbc ──
        # Metadata edits land as `.meta.json` sidecars. When one arrives,
        # rewrite the sibling `<stem>.zmbc`'s META chunk so the metadata
        # lives inside the file itself, not only in the sidecar. Best-
        # effort: a stamp failure never fails the sidecar upload.
        if STAMP_META and key.lower().endswith(".meta.json") and body:
            try:
                sidecar = json_lib.loads(body.decode("utf-8", "replace"))
            except (ValueError, UnicodeDecodeError):
                sidecar = {}
            fields = _sidecar_const_fields(sidecar)
            if fields:
                stamp_tmp = None
                try:
                    # Round-trip the sibling through disk, never memory: it can
                    # be gigabytes, and `download_file`/`upload_file` stream
                    # (the latter also switching to multipart on its own).
                    stamp_tmp = await asyncio.to_thread(_new_temp_zmbc_path)
                    await asyncio.to_thread(
                        client.download_file, UPLOAD_BUCKET, zmbc_key, stamp_tmp
                    )
                    changed = await asyncio.to_thread(
                        stamp_meta_in_file, stamp_tmp, fields
                    )
                    if changed:
                        await asyncio.to_thread(
                            client.upload_file,
                            stamp_tmp,
                            UPLOAD_BUCKET,
                            zmbc_key,
                            ExtraArgs={
                                "ContentType": "application/octet-stream",
                                # The content changed (metadata embedded), so a
                                # year-long immutable cache header would serve
                                # the pre-stamp bytes to every client — use the
                                # sidecar's shorter TTL so the embedded metadata
                                # propagates instead of being masked by stale
                                # CDN/browser copies.
                                "CacheControl": "public, max-age=86400, stale-while-revalidate=3600",
                            },
                        )
                        log.info(
                            "META chunk stamped on %s: %d field(s) from sidecar %s",
                            zmbc_key, len(fields), key,
                        )
                    elif changed is None:
                        log.warning("META stamp skipped for %s (see stamp error above)", zmbc_key)
                except Exception as exc:
                    # A missing sibling (e.g. sidecar for a file never
                    # uploaded here) is the common case — log it distinctly
                    # from genuine stamp failures.
                    if "NoSuchKey" in str(exc) or "404" in str(exc):
                        log.warning("META stamp skipped: no sibling .zmbc for %s", zmbc_key)
                    else:
                        log.error("META stamp failed (non-fatal): key=%s error=%s", zmbc_key, exc)
                finally:
                    _unlink_quietly(stamp_tmp)

        # ── Manifest metadata merge: .meta.json sidecar → manifest entry ──
        # The browse page builds its filter categories (platform / type /
        # group / uploader / party / year) from manifest entries, and the relay's
        # .zmbc upsert above only carries the header + a derived title — the
        # metadata the upload form filled in arrives in this sidecar. Merge it
        # into the matching manifest entry so a freshly-uploaded video is
        # immediately filterable on browse (the watch page reads the sidecar
        # directly and was already showing these tags). Best-effort like the
        # META stamp: independent of STAMP_META and never fails the upload.
        if UPLOAD_MANIFEST and key.lower().endswith(".meta.json") and body:
            try:
                sidecar = json_lib.loads(body.decode("utf-8", "replace"))
            except (ValueError, UnicodeDecodeError):
                sidecar = {}
            meta_fields = _sidecar_manifest_fields(sidecar)
            if meta_fields:
                await update_manifest_metadata_in_s3(
                    client, UPLOAD_BUCKET, zmbc_key, meta_fields
                )

        # ── Server-side thumbgrid alongside the .zmbc ─────────
        # Best-effort: the .zmbc is already in the bucket; a thumbgrid
        # failure must never fail the upload (logged above/below). Grid
        # key follows the CLI naming: `<stem>-thumbgrid.avif` (fixed
        # 8-col geometry, no layout.json).
        #
        # Both formats: a browser-produced `.mkv` normally stages its in-pass
        # grid, but a direct upload has none. The grid is the signal that
        # catalog-sync lists the rendition, so render it when it is missing.
        if is_video and GENERATE_THUMBGRID and VALIDATE_UPLOADS:
            # Only video payloads are spooled; a sidecar (grid/poster/meta) has
            # no temp file and must not reach the server-side grid renderer.
            assert tmp_path is not None
            avif_bytes = await asyncio.to_thread(generate_thumbgrid, tmp_path)
            if avif_bytes is not None:
                stem = key.rsplit(".", 1)[0]
                thumb_key = f"{stem}-thumbgrid.avif"
                try:
                    await asyncio.to_thread(
                        client.put_object,
                        Bucket=UPLOAD_BUCKET,
                        Key=thumb_key,
                        Body=avif_bytes,
                        ContentType="image/avif",
                        CacheControl="public, max-age=31536000, immutable",
                    )
                    log.info("Thumbgrid stored: %s", thumb_key)
                except Exception as exc:
                    log.error("Thumbgrid S3 put failed (non-fatal): key=%s error=%s",
                              thumb_key, exc)

        # ── Update manifest.json so the web player sees the new video ──
        # `.zmbc` only: an AV1 `.mkv` has no ZMBC header to read the counts
        # from; catalog-sync adds it to the manifest on its next poll.
        if UPLOAD_MANIFEST and is_zmbc:
            # Read just the header off the spooled file. `body` is empty for a
            # `.zmbc` now that the payload is streamed to disk instead of held
            # in memory, and the header is the first 44 bytes anyway.
            header_info = await asyncio.to_thread(_read_zmbc_header_from_path, tmp_path)
            if header_info:
                await update_manifest_in_s3(
                    client, UPLOAD_BUCKET, key, header_info, thumb_key
                )
            else:
                log.warning(
                    "Cannot parse ZMBC header for manifest update: key=%s", key
                )
    finally:
        _unlink_quietly(tmp_path)
        if is_video:
            _zmbc_slots.release()

    log.info("S3 upload complete: key=%s size=%.1f KB", key, size / 1024)
    result: dict = {"status": "ok", "key": key, "size": size}
    if is_video:
        # Lets the uploader stage/replace this video's grid and poster.
        result["grant"] = _make_grant(key)
    return result


# ── Main ──────────────────────────────────────────────────────────────────────

if __name__ == "__main__":
    import uvicorn

    uvicorn.run(app, host="0.0.0.0", port=PORT)
