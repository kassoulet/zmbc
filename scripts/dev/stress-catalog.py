#!/usr/bin/env python3
"""
stress-catalog.py — catalog stress-test generator for the local dev app.

Simulates a catalog of thousands of entries in the LOCAL dev object store
(RustFS, see backend/deploy/dev/up.sh) by multiplying the existing manifest:

  * every real catalog entry is duplicated N× (total = N × original count);
  * each duplicate gets its own id, title and **own thumbgrid AVIF** (the
    original's bytes uploaded under a new key — distinct URLs, so the browser
    fetches and decodes each one, exactly like a real catalog where every
    video has its own grid);
  * the `.zmbc` video URL is kept identical — all duplicates play the same
    video, so no new video data is needed.

Use it to measure browse-grid memory at scale (the grid currently renders
every card into the DOM at once — no paging/virtualization) before adding
paging. `--measure` drives the headless browser via
`measure-browse-memory.mjs` and reports the JS heap / DOM nodes / renderer
memory per scale.

Requires:
  - The local dev stack running: RustFS on :9000 (bucket defaults to up.sh's
    `lowres-media-dev`) and the Vite dev server on :5173 (started with
    `MEDIA_BUCKET=lowres-media-dev` so the proxy hits that bucket).
  - The repo venv (`backend/.venv`, has boto3). The script re-execs itself
    with the venv python when run with a plain `python3`.
  - Node + the frontend's playwright-core (devDependency) for `--measure`.

Examples:
  # 1000× entries in the store, then measure the app:
  python3 scripts/dev/stress-catalog.py --multiplier 1000 --measure

  # Memory sweep (1×..1000×): uploads + measures each step, restores at end:
  python3 scripts/dev/stress-catalog.py --sweep 1,10,50,100,250,500,1000 --measure

  # Restore the original catalog after a single run (and delete stress objects):
  python3 scripts/dev/stress-catalog.py --restore --clean
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# ── boto3 (repo venv) ─────────────────────────────────────────────────────
try:
    import boto3
    from botocore.config import Config
    from botocore.exceptions import ClientError
except ImportError:
    venv_py = ROOT / "backend" / ".venv" / "bin" / "python3"
    if venv_py.exists():
        os.execv(str(venv_py), [str(venv_py), "-u", *sys.argv])
    sys.exit(
        "boto3 is required — create the repo venv first:\n"
        "  bash scripts/dev/setup.sh --python\n"
        "or run this script with backend/.venv/bin/python3"
    )

MEASURE_SCRIPT = ROOT / "scripts" / "dev" / "measure-browse-memory.mjs"
DEFAULT_PREFIX = "lowres-stream/"
STRESS_PREFIX = "stress/"
THUMB_CONTENT_TYPE = "image/avif"
THUMB_CACHE_CONTROL = "public, max-age=86400, stale-while-revalidate=3600"
MANIFEST_CONTENT_TYPE = "application/json"
MANIFEST_CACHE_CONTROL = "no-cache"


# ── S3 helpers ────────────────────────────────────────────────────────────

def make_client(args):
    return boto3.client(
        "s3",
        endpoint_url=args.endpoint,
        aws_access_key_id=args.access_key,
        aws_secret_access_key=args.secret_key,
        region_name=args.region,
        config=Config(
            signature_version="s3v4",
            max_pool_connections=64,
            retries={"max_attempts": 3},
        ),
    )


def manifest_key(args):
    return f"{args.prefix}manifest.json"


def fetch_manifest(client, args):
    """Return (parsed manifest, raw json text) from the store."""
    resp = client.get_object(Bucket=args.bucket, Key=manifest_key(args))
    raw = resp["Body"].read().decode("utf-8")
    return json.loads(raw), raw


def put_manifest(client, args, manifest_text: str):
    client.put_object(
        Bucket=args.bucket,
        Key=manifest_key(args),
        Body=manifest_text.encode("utf-8"),
        ContentType=MANIFEST_CONTENT_TYPE,
        CacheControl=MANIFEST_CACHE_CONTROL,
    )


def delete_prefix(client, args, prefix: str) -> int:
    """Best-effort delete of every object under `prefix`. Returns count."""
    deleted = 0
    token = None
    while True:
        kwargs = {"Bucket": args.bucket, "Prefix": prefix, "MaxKeys": 1000}
        if token:
            kwargs["ContinuationToken"] = token
        resp = client.list_objects_v2(**kwargs)
        keys = [o["Key"] for o in resp.get("Contents", [])]
        if keys:
            client.delete_objects(
                Bucket=args.bucket,
                Delete={"Objects": [{"Key": k} for k in keys], "Quiet": True},
            )
            deleted += len(keys)
        if not resp.get("IsTruncated"):
            break
        token = resp.get("NextContinuationToken")
    return deleted


# ── Catalog generation ────────────────────────────────────────────────────

def build_catalog(manifest, fold: int, run_id: str, args):
    """Build the multiplied manifest and the list of thumbgrid uploads.

    Copy 0 of each original entry is kept verbatim (fold=1 reproduces the
    original catalog exactly — a clean baseline). Copies 1..N-1 get a unique
    id, a unique title and their own thumbgrid AVIF key; the video `url` is
    unchanged. `featured` is stripped from duplicates so the hero section
    does not balloon with the stress copies.
    """
    orig_entries = manifest.get("entries", [])
    if not orig_entries:
        sys.exit("catalog is empty — nothing to multiply")
    entries = []
    uploads = []  # (target_key, source_key)
    for copy in range(fold):
        for j, orig in enumerate(orig_entries):
            if copy == 0:
                entries.append(orig)
                continue
            idx = copy * len(orig_entries) + j
            dup = dict(orig)
            dup.pop("featured", None)
            base_id = orig.get("id") or f"{slugify(orig.get('title', 'video'))}-{fnv16(orig.get('url', ''))}"
            dup["id"] = f"{base_id}-{fold}x-{idx:05d}"
            dup["title"] = f"{orig.get('title', 'video')} #{idx + 1}"
            if orig.get("thumbnail"):
                target = (
                    f"{args.prefix}{STRESS_PREFIX}{run_id}/{fold}x/"
                    f"{idx:07d}-thumbgrid.avif"
                )
                dup["thumbnail"] = target
                uploads.append((target, orig["thumbnail"]))
            entries.append(dup)
    new_manifest = dict(manifest)
    new_manifest["entries"] = entries
    return new_manifest, uploads


def upload_catalog(client, args, new_manifest, uploads, parallel: int):
    if uploads:
        # Fetch each unique original thumbgrid once, then put the copies.
        source_cache = {}

        def fetch_bytes(src):
            if src not in source_cache:
                try:
                    resp = client.get_object(Bucket=args.bucket, Key=src)
                except ClientError as exc:
                    code = exc.response.get("Error", {}).get("Code", "")
                    if code == "NoSuchKey":
                        sys.exit(
                            f"source thumbnail missing: {src}\n"
                            "  the catalog currently in the store is probably a leftover\n"
                            "  stress catalog whose objects were deleted — restore first:\n"
                            "  python3 scripts/dev/stress-catalog.py --restore"
                        )
                    raise
                source_cache[src] = resp["Body"].read()
            return source_cache[src]

        def put(pair):
            target, src = pair
            client.put_object(
                Bucket=args.bucket,
                Key=target,
                Body=fetch_bytes(src),
                ContentType=THUMB_CONTENT_TYPE,
                CacheControl=THUMB_CACHE_CONTROL,
            )

        with ThreadPoolExecutor(max_workers=parallel) as ex:
            list(ex.map(put, uploads))
    put_manifest(client, args, json.dumps(new_manifest, indent=2))


def restore_catalog(client, args, work_dir: Path, clean: bool):
    backup = work_dir / "manifest.original.json"
    if not backup.exists():
        sys.exit(f"no backup at {backup} — nothing to restore")
    put_manifest(client, args, backup.read_text("utf-8"))
    if clean:
        deleted = delete_prefix(client, args, f"{args.prefix}{STRESS_PREFIX}")
        print(f"  deleted {deleted} stress object(s)")
    backup.unlink()
    (work_dir / "manifest.info.json").unlink(missing_ok=True)
    print(f"restored original manifest at {manifest_key(args)}")


# ── Measurement ───────────────────────────────────────────────────────────

def measure(app_url: str, entries: int, timeout_s: int):
    """Run the node browser measurer; returns its JSON dict or None."""
    node = shutil_which("node")
    if not node:
        print("  [measure] node not found — skipped", file=sys.stderr)
        return None
    proc = subprocess.run(
        [node, str(MEASURE_SCRIPT), "--url", app_url, "--entries", str(entries),
         "--timeout", str(timeout_s)],
        capture_output=True, text=True, timeout=timeout_s + 180,
    )
    if proc.returncode != 0:
        print(f"  [measure] failed: {proc.stderr.strip()[-500:]}", file=sys.stderr)
        return None
    raw = proc.stdout.strip()
    try:
        return json.loads(raw)
    except ValueError:
        # Fall back to the last JSON-looking line (warnings may precede).
        for line in reversed(raw.splitlines()):
            try:
                return json.loads(line)
            except ValueError:
                continue
    print("  [measure] no JSON output", file=sys.stderr)
    return None


# ── Small helpers ─────────────────────────────────────────────────────────

def shutil_which(name):
    return shutil.which(name)


def slugify(title: str, max_len: int = 48) -> str:
    slug = re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-")
    return slug[:max_len].rstrip("-") or "video"


def fnv16(text: str) -> str:
    h = 0x811C9DC5
    for b in text.encode("utf-8"):
        h ^= b
        h = (h * 0x01000193) & 0xFFFFFFFF
    return f"{h & 0xFFFF:04x}"


def print_table(rows):
    if not rows:
        return
    header = (
        f"{'entries':>8} {'cards':>6} {'jsHeap top':>11} {'jsHeap full':>12} "
        f"{'nodes top':>9} {'nodes full':>10} {'renderer top':>12} {'renderer full':>13} "
        f"{'avif':>5} {'avif MB':>7} {'time s':>6}"
    )
    print(header)
    print("-" * len(header))
    for m in rows:
        print(
            f"{m.get('entries', 0):>8} {m.get('cards', 0):>6} "
            f"{m.get('usedJsHeapTopMB', 0):>10.2f}M {m.get('usedJsHeapFullMB', 0):>11.2f}M "
            f"{m.get('domNodesTop', 0):>9} {m.get('domNodesFull', 0):>10} "
            f"{mb(m.get('rendererTopMB')):>12} {mb(m.get('rendererFullMB')):>13} "
            f"{m.get('avifFull', 0):>5} {m.get('avifBytesFullMB', 0):>7.1f} "
            f"{m.get('durationMs', 0) / 1000:>6.1f}"
        )


def mb(v):
    return f"{v:.1f}M" if isinstance(v, (int, float)) else "-"


def parse_args(argv):
    p = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    p.add_argument("--multiplier", type=int, default=1000,
                   help="fold factor: total entries = N × original count (default 1000)")
    p.add_argument("--sweep", metavar="M1,M2,...",
                   help="run several multipliers in sequence (upload + optional measure each); "
                        "restores the original catalog at the end")
    p.add_argument("--measure", action="store_true",
                   help="after uploading, measure the app in headless Chrome (see measure-browse-memory.mjs)")
    p.add_argument("--restore", action="store_true",
                   help="restore the backed-up original manifest and exit")
    p.add_argument("--clean", action="store_true",
                   help="with --restore: also delete the stress objects under the stress prefix")
    p.add_argument("--endpoint", default="http://localhost:9000", help="S3 endpoint (default local RustFS)")
    p.add_argument("--bucket", default="lowres-media-dev",
                   help="media bucket (default matches backend/deploy/dev/up.sh)")
    p.add_argument("--prefix", default=DEFAULT_PREFIX,
                   help="object-key prefix for the catalog (default lowres-stream/)")
    p.add_argument("--access-key", default="rustfsadmin")
    p.add_argument("--secret-key", default="rustfsadmin")
    p.add_argument("--region", default="us-east-1")
    p.add_argument("--work-dir", default="/tmp/zmbc-stress",
                   help="where the original manifest is backed up (default /tmp/zmbc-stress)")
    p.add_argument("--parallel", type=int, default=8, help="thumbgrid upload workers (default 8)")
    p.add_argument("--run-id", default=time.strftime("%Y%m%d-%H%M%S"),
                   help="namespace for this run's stress objects (default timestamp)")
    p.add_argument("--url", default="http://localhost:5173/#/",
                   help="app URL to measure (default http://localhost:5173/#/)")
    p.add_argument("--measure-timeout", type=int, default=180,
                   help="per-phase browser settle timeout in seconds (default 180)")
    return p.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)
    work_dir = Path(args.work_dir)
    work_dir.mkdir(parents=True, exist_ok=True)
    client = make_client(args)

    if args.restore:
        restore_catalog(client, args, work_dir, args.clean)
        return

    # Verify the store is reachable and grab the current catalog.
    try:
        manifest, raw = fetch_manifest(client, args)
    except Exception as exc:  # noqa: BLE001 — friendly failure for a missing stack
        sys.exit(f"cannot read {manifest_key(args)} from {args.endpoint}: {exc}\n"
                 "is the local stack up? (bash backend/deploy/dev/up.sh, or at least RustFS)")

    backup = work_dir / "manifest.original.json"
    if backup.exists():
        sys.exit(
            f"a backup already exists at {backup}\n"
            "  refusing to overwrite it (the current catalog may already be a stress\n"
            "  catalog). Restore first, then run again:\n"
            "  python3 scripts/dev/stress-catalog.py --restore [--clean]"
        )
    backup.write_text(raw)
    (work_dir / "manifest.info.json").write_text(json.dumps({
        "endpoint": args.endpoint, "bucket": args.bucket, "prefix": args.prefix,
        "access_key": args.access_key, "secret_key": args.secret_key, "region": args.region,
    }))

    folds = [args.multiplier]
    if args.sweep:
        folds = [int(x.strip()) for x in args.sweep.split(",") if x.strip()]
    if not folds:
        sys.exit("no multipliers to run")

    rows = []
    try:
        for fold in folds:
            t0 = time.time()
            new_manifest, uploads = build_catalog(manifest, fold, args.run_id, args)
            count = len(new_manifest["entries"])
            upload_catalog(client, args, new_manifest, uploads, args.parallel)
            dur = time.time() - t0
            print(f"[{fold}x] {count} entries, {len(uploads)} thumbgrid objects uploaded ({dur:.1f}s)")
            if args.measure:
                m = measure(args.url, count, args.measure_timeout)
                if m:
                    rows.append(m)
                    print_table(rows[-1:])
    except Exception:
        # A sweep must never leave the app pointing at a half-uploaded
        # stress catalog — put the original back even on failure.
        if args.sweep:
            try:
                delete_prefix(client, args, f"{args.prefix}{STRESS_PREFIX}")
                restore_catalog(client, args, work_dir, clean=False)
            except Exception:  # noqa: BLE001 — the original error matters more
                pass
        raise

    if args.measure and rows:
        print("\n── Catalog scale memory sweep ──")
        print_table(rows)

    if args.sweep:
        deleted = delete_prefix(client, args, f"{args.prefix}{STRESS_PREFIX}")
        print(f"\nsweep complete — deleted {deleted} stress objects")
        restore_catalog(client, args, work_dir, clean=False)
    else:
        print(f"\nstress catalog left in place ({count} entries at {manifest_key(args)})\n"
              "  browse the app, then restore with:\n"
              f"  python3 scripts/dev/stress-catalog.py --restore --clean")


if __name__ == "__main__":
    main()
