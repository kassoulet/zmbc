#!/usr/bin/env python3
"""ZMBC S3 Presigned POST — lightweight upload relay.

Receives presigned-POST-style requests from the upload portal and relays
each upload to an S3-compatible object store via `put_object` with SigV4.

Two routes:
  POST /          → return { url, fields, bucket, objectKey }
                     (the upload portal calls this to "negotiate" credentials)
  POST /upload    → receive the actual multipart file upload, relay to S3
  GET  /health    → health-check / liveness probe

Environment variables:
  S3_ACCESS_KEY       — S3 access key                      [default: rustfsadmin]
  S3_SECRET_KEY       — S3 secret key                      [default: rustfsadmin]
  S3_REGION           — AWS region                         [default: us-east-1]
  S3_ENDPOINT_URL     — Custom endpoint (for RustFS, MinIO, etc.)
  UPLOAD_BUCKET       — Bucket to receive uploads          [default: upload.lowres.stream]
  OBJECT_KEY_PREFIX   — Prefix prepended to every object key [default: lowres-stream/]
  PORT                — HTTP listen port                    [default: 8001]

Usage:
  python app.py
  # or
  uvicorn app:app --host 0.0.0.0 --port 8001
"""

import os
import logging

import boto3
from botocore.config import Config
from fastapi import FastAPI, HTTPException, UploadFile, File, Form, Request
from fastapi.middleware.cors import CORSMiddleware
from pydantic import BaseModel, Field

logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(message)s")
log = logging.getLogger("zmbc-s3-presign")

# ── Config from environment ──────────────────────────────────────────────────

ACCESS_KEY = os.environ.get("S3_ACCESS_KEY", "rustfsadmin")
SECRET_KEY = os.environ.get("S3_SECRET_KEY", "rustfsadmin")
REGION = os.environ.get("S3_REGION", "us-east-1")
ENDPOINT_URL = os.environ.get("S3_ENDPOINT_URL", None)
UPLOAD_BUCKET = os.environ.get("UPLOAD_BUCKET", "upload.lowres.stream")
OBJECT_KEY_PREFIX = os.environ.get("OBJECT_KEY_PREFIX", "lowres-stream/")
PORT = int(os.environ.get("PORT", "8001"))

# ── FastAPI app ───────────────────────────────────────────────────────────────

app = FastAPI(title="ZMBC S3 Presign/Relay")

app.add_middleware(
    CORSMiddleware,
    allow_origins=["*"],
    allow_credentials=True,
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


# ── Security: sanitize filenames ─────────────────────────────────────────────

def sanitize_filename(name: str) -> str:
    """Sanitize a user-supplied filename for safe use as an S3 object key suffix.

    Strips any leading directory components (path traversal protection),
    collapses multiple slashes, and removes any `..` segments.  The result
    is a safe file-name string that cannot escape the object-key prefix.

    Examples:
      "../../etc/passwd.zmbc"         → "passwd.zmbc"
      "/absolute/path/file.zmbc"      → "file.zmbc"
      "normal_file.zmbc"               → "normal_file.zmbc"
      "foo/../bar.zmbc"                → "bar.zmbc"
      ".../.../evil.zmbc"              → "evil.zmbc"
    """
    # 1. Replace backslashes with forward slashes (Windows path separator)
    name = name.replace("\\", "/")

    # 2. Normalise: collapse repeated slashes and resolve dot segments
    parts = []
    for part in name.split("/"):
        if part == ".." or part == ".":
            continue  # strip parent-ref and self-ref
        if part:
            parts.append(part)

    # 3. If nothing remains, fall back to a safe placeholder
    if not parts:
        return "uploaded_file.zmbc"

    # 4. Only the final component is the filename — strip any directory prefix
    safe_name = parts[-1]

    # 5. Reject empty filenames or names that start with a dot (hidden files)
    if not safe_name or safe_name.startswith("."):
        return "uploaded_file.zmbc"

    return safe_name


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
    safe_name = sanitize_filename(req.filename)
    object_key = f"{OBJECT_KEY_PREFIX}{safe_name}"

    # Log original vs sanitized for audit
    if safe_name != req.filename:
        log.warning("Filename sanitized: '%s' → '%s'", req.filename, safe_name)

    # Derive relay URL from the incoming request so it works regardless
    # of port, TLS termination, or reverse-proxy setup.
    scheme = request.url.scheme
    host = request.headers.get("host", f"localhost:{PORT}")
    relay_url = f"{scheme}://{host}/upload"

    log.info("Presign request: filename=%s size=%s → key=%s relay=%s",
             safe_name, req.fileSize, object_key, relay_url)

    return PresignResponse(
        url=relay_url,
        fields={"key": object_key},
        bucket=UPLOAD_BUCKET,
        objectKey=object_key,
    )


@app.post("/upload")
async def upload_file(
    key: str = Form(...),
    content_type: str = Form("application/octet-stream", alias="Content-Type"),
    cache_control: str = Form("public, max-age=31536000, immutable", alias="Cache-Control"),
    file: UploadFile = File(...),
):
    """Receive a multipart file upload from the browser and relay it to S3."""
    client = get_s3_client()
    body = await file.read()
    size_kb = len(body) / 1024

    log.info("Relay upload: key=%s filename=%s content-type=%s size=%.1f KB",
             key, file.filename or "?", content_type, size_kb)

    try:
        client.put_object(
            Bucket=UPLOAD_BUCKET,
            Key=key,
            Body=body,
            ContentType=content_type,
            CacheControl=cache_control,
        )
    except Exception as exc:
        log.error("S3 put_object failed: key=%s error=%s", key, exc)
        raise HTTPException(status_code=500, detail=f"S3 upload failed: {exc}")

    log.info("S3 upload complete: key=%s size=%.1f KB", key, size_kb)
    return {"status": "ok", "key": key, "size": len(body)}


# ── Main ──────────────────────────────────────────────────────────────────────

if __name__ == "__main__":
    import uvicorn

    uvicorn.run(app, host="0.0.0.0", port=PORT)
