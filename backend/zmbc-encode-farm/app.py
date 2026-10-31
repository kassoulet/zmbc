import asyncio
import base64
import html
import json as json_lib
import logging
import math
import os
import re
import shlex
import shutil
import signal
import subprocess
import tempfile
import time
import typing as t
import urllib.parse
import urllib.request
from collections import deque
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Optional
from urllib.parse import urlparse

import jinja2
import yaml
from fastapi import FastAPI, HTTPException, Request
from fastapi.middleware.cors import CORSMiddleware
from fastapi.responses import HTMLResponse, JSONResponse, RedirectResponse
from fastapi.staticfiles import StaticFiles

# Structured logging: same shape as the presign relay and catalog services,
# so a shared log pipeline (journald/vector/loki) can ingest every backend
# component with one parser. All farm messages go through `log` — the
# historical bare `print()` calls were converted to keep timestamps and
# levels attached (farm health must be observable).
logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(message)s")
log = logging.getLogger("zmbc-encode-farm")

#: Last config-loading warning, or None. Exposed for tests.
_last_config_warning: Optional[str] = None


# ── Stable video ids (title slug + short hash) ─────────────────────────────
# Every catalog entry gets a stable `id` — `"<title-slug>-<4-hex>"` — used
# as the web player's `#/watch?id=...` route key so links survive file
# renames. The algorithm is shared with the web player (`entryId()` in
# manifest.ts), zmbc-s3-presign, and the operator catalog tooling: FNV-1a 32-bit over the
# url (low 16 bits) for uniqueness, plus a slug of the title for
# readability. Deterministic per (title, url), so the stateless
# /manifest.json rebuild keeps ids stable across regenerations.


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


DEFAULT_CONFIG = {
    "scan_interval": 10,
    "mkv_enabled": True,
    "mkv_workers": 4,
    "zmbc_enabled": True,
    "zmbc_workers": 2,
    "av1_enabled": True,
    "av1_workers": 1,
    "metadata_workers": 1,
    "concat_workers": 1,
    "mkv_concat_enabled": True,
    "mkv_concat_workers": 1,
    "av1_concat_enabled": True,
    "av1_concat_workers": 1,
    "farm_running": False,  # Farm starts stopped; user starts it via web UI
    "multi_res": True,
    "force_integer_zoom": "auto",
    "zstd_level": 19,
    "extract_thumbnails": True,
    "thumb_interval": 1,
    "concat_audio_codec": "opus",
    "concat_opus_bitrate": 128,
    "mkv_command": os.path.join(os.path.dirname(os.path.abspath(__file__)), "avi-to-mkv.sh {input}"),
    "zmbc_command": os.path.join(os.path.dirname(os.path.abspath(__file__)), "avi-to-zmbc.sh {input}"),
    "av1_command": os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "scripts", "zmbv-to-av1.sh {input}"),
    # libsvtav1 is the default: ~4x faster than libaom-av1 for a given CRF,
    # at the cost of 4:2:0-only colour (see av1_pix_fmt). libaom-av1 remains
    # selectable from the settings page for 4:4:4 pixel art.
    "av1_encoder": "libsvtav1",
    "av1_crf": 20,
    "av1_cpu_used": 6,
    # 10-bit 4:2:0 — libsvtav1's highest-quality 4:2:0 mode; the extra two bits
    # cut banding on the gradients a lossy AV1 pass introduces on pixel art.
    "av1_pix_fmt": "yuv420p10le",
    "av1_keyint_seconds": 10,
    "av1_opus_bitrate": "128k",
    "av1_half_res": False,
    "data_dir": "./data",
    "incoming_dir": None,
    "skip_existing": True,
}


def load_config(path: Optional[str] = None) -> dict:
    # "Explicit" means the caller passed a path or set ZMBC_FARM_CONFIG. A bare
    # fallback to ./config.yaml is the normal default and stays quiet.
    explicit = path is not None or "ZMBC_FARM_CONFIG" in os.environ
    if path is None:
        path = os.environ.get("ZMBC_FARM_CONFIG", "config.yaml")
    result = dict(DEFAULT_CONFIG)
    result["_config_path"] = str(Path(path).resolve())
    if explicit and not os.path.exists(path):
        # Falling back to DEFAULT_CONFIG without a word is what let a broken
        # ZMBC_FARM_CONFIG path in up.sh go unnoticed: the farm ran on defaults
        # while the operator edited a config.yaml that was never read.
        global _last_config_warning
        _last_config_warning = (
            f"config file {path!r} does not exist (resolved to "
            f"{result['_config_path']!r}) — falling back to built-in defaults"
        )
        log.warning(_last_config_warning)
    if os.path.exists(path):
        with open(path) as f:
            cfg = yaml.safe_load(f) or {}
        result.update((k, v) for k, v in cfg.items() if v is not None)
    result["data_dir"] = str(Path(result["data_dir"]).resolve())
    if result.get("incoming_dir"):
        result["incoming_dir"] = str(Path(result["incoming_dir"]).resolve())
    return result


def save_config(config: dict) -> None:
    """Write the current config dict back to the YAML file.
    Preserves all non-internal keys (those not starting with '_').
    """
    path = config.get("_config_path")
    if not path:
        return
    out = {k: v for k, v in config.items() if not k.startswith("_")}
    with open(path, "w") as f:
        yaml.dump(out, f, default_flow_style=False, sort_keys=False)


# ── Rich metadata schema (empty sentinel for missing data) ────────────────
EMPTY_META: dict = {
    "input_size": None,
    "output_size": None,
    "compression_ratio": None,
    "encode_time_seconds": None,
    "width": None,
    "height": None,
    "frame_count": None,
    "fps": None,
    "duration_seconds": None,
    "video_codec": None,
    "audio_codec": None,
    "completed_at": None,
}


@dataclass
class Job:
    filename: str
    meta_state: str = "pending"  # pending, needs_review, confirmed, failed
    meta_candidates: list[dict] = field(default_factory=list)
    meta_production_name: str = ""
    meta_confirmed: Optional[dict] = None
    meta_cached: bool = False
    mkv_state: str = "queued"
    zmbc_state: str = "queued"
    av1_state: str = "queued"
    mkv_start_time: Optional[float] = None
    mkv_finish_time: Optional[float] = None
    zmbc_start_time: Optional[float] = None
    zmbc_finish_time: Optional[float] = None
    av1_start_time: Optional[float] = None
    av1_finish_time: Optional[float] = None
    mkv_meta: dict = field(default_factory=lambda: dict(EMPTY_META))
    zmbc_meta: dict = field(default_factory=lambda: dict(EMPTY_META))
    av1_meta: dict = field(default_factory=lambda: dict(EMPTY_META))

    def mixdown_meta(self) -> dict:
        """Merge MKV, ZMBC & AV1 metadata into a single flat row for the report."""
        return {
            "filename": self.filename,
            "input_size": self.mkv_meta.get("input_size") or self.zmbc_meta.get("input_size") or self.av1_meta.get("input_size"),
            # MKV details
            "mkv_state": self.mkv_state,
            "mkv_output_size": self.mkv_meta.get("output_size"),
            "mkv_ratio": self.mkv_meta.get("compression_ratio"),
            "mkv_time_s": self.mkv_meta.get("encode_time_seconds"),
            "mkv_completed_at": self.mkv_meta.get("completed_at"),
            # ZMBC details
            "zmbc_state": self.zmbc_state,
            "zmbc_output_size": self.zmbc_meta.get("output_size"),
            "zmbc_ratio": self.zmbc_meta.get("compression_ratio"),
            "zmbc_time_s": self.zmbc_meta.get("encode_time_seconds"),
            "zmbc_completed_at": self.zmbc_meta.get("completed_at"),
            # AV1 details
            "av1_state": self.av1_state,
            "av1_output_size": self.av1_meta.get("output_size"),
            "av1_ratio": self.av1_meta.get("compression_ratio"),
            "av1_time_s": self.av1_meta.get("encode_time_seconds"),
            "av1_completed_at": self.av1_meta.get("completed_at"),
            # Shared video info
            "width": self.mkv_meta.get("width") or self.zmbc_meta.get("width") or self.av1_meta.get("width"),
            "height": self.mkv_meta.get("height") or self.zmbc_meta.get("height") or self.av1_meta.get("height"),
            "frame_count": self.mkv_meta.get("frame_count") or self.zmbc_meta.get("frame_count") or self.av1_meta.get("frame_count"),
            "fps": self.mkv_meta.get("fps") or self.zmbc_meta.get("fps") or self.av1_meta.get("fps"),
            "duration_seconds": self.mkv_meta.get("duration_seconds") or self.zmbc_meta.get("duration_seconds") or self.av1_meta.get("duration_seconds"),
            "video_codec": self.mkv_meta.get("video_codec") or self.zmbc_meta.get("video_codec") or self.av1_meta.get("video_codec"),
            "audio_codec": self.mkv_meta.get("audio_codec") or self.zmbc_meta.get("audio_codec") or self.av1_meta.get("audio_codec"),
            # Per-GOP sizes + thumbgrid AVIF for the report plot
            "gop_sizes": self.zmbc_meta.get("gop_sizes"),
            "gop_frame_counts": self.zmbc_meta.get("gop_frame_counts"),
            "gop_pixel_formats": self.zmbc_meta.get("gop_pixel_formats"),
            "thumbgrid": self.zmbc_meta.get("thumbgrid"),
        }


@dataclass
class WorkerInfo:
    worker_id: str
    task_type: str
    current_job: Optional[str] = None
    started_at: Optional[float] = None


@dataclass
class ConcatGroup:
    """Tracks a group of files sharing a production name, encoded as one
    concatenated output directly from source AVI files (no MKV dependency)."""
    production_name: str
    member_files: list[str] = field(default_factory=list)
    # ZMBC concat
    zmbc_state: str = "waiting"  # waiting, queued, running, completed, failed
    zmbc_output: Optional[str] = None
    zmbc_start_time: Optional[float] = None
    zmbc_finish_time: Optional[float] = None
    zmbc_meta: dict = field(default_factory=dict)  # merged concat output meta (incl. gop/thumbgrid)
    # MKV concat
    mkv_concat_state: str = "waiting"  # waiting, queued, running, completed, failed
    mkv_concat_output: Optional[str] = None
    mkv_concat_start_time: Optional[float] = None
    mkv_concat_finish_time: Optional[float] = None
    mkv_concat_meta: dict = field(default_factory=dict)
    # AV1 concat
    av1_concat_state: str = "waiting"  # waiting, queued, running, completed, failed
    av1_concat_output: Optional[str] = None
    av1_concat_start_time: Optional[float] = None
    av1_concat_finish_time: Optional[float] = None
    av1_concat_meta: dict = field(default_factory=dict)


@dataclass
class Event:
    timestamp: float
    filename: str
    stage: str
    status: str
    log_path: Optional[str] = None
    error: Optional[str] = None


class AppState:
    def __init__(self):
        self.jobs: dict[str, Job] = {}
        self.workers: dict[str, WorkerInfo] = {}
        self.events: deque[Event] = deque(maxlen=200)
        self.mkv_queue: asyncio.Queue[str] = asyncio.Queue()
        self.zmbc_queue: asyncio.Queue[str] = asyncio.Queue()
        self.av1_queue: asyncio.Queue[str] = asyncio.Queue()
        self.metadata_queue: asyncio.Queue[str] = asyncio.Queue()
        self.concat_groups: dict[str, ConcatGroup] = {}
        self.concat_queue: asyncio.Queue[str] = asyncio.Queue()
        self.mkv_concat_queue: asyncio.Queue[str] = asyncio.Queue()
        self.av1_concat_queue: asyncio.Queue[str] = asyncio.Queue()
        self.concat_queued: set[str] = set()
        self.mkv_concat_queued: set[str] = set()
        self.av1_concat_queued: set[str] = set()
        # Outputs already run through the per-GOP report-data backfill
        # (success or failure) — avoids hammering zmbc-inspect every pass.
        self.gop_backfill_attempted: set[str] = set()
        # Outputs currently being processed by either the encode-completion
        # hook or the backfill loop — prevents duplicate zmbc-inspect runs.
        self.gop_backfill_inflight: set[str] = set()
        self.mkv_queued: set[str] = set()
        self.zmbc_queued: set[str] = set()
        self.av1_queued: set[str] = set()
        self.metadata_queued: set[str] = set()
        self.worker_tasks: dict[str, asyncio.Task] = {}  # for restart endpoint

    def get_concat_summary(self) -> dict:
        """Return counts of concat group states."""
        zmbc_waiting = zmbc_running = zmbc_completed = zmbc_failed = 0
        mkv_waiting = mkv_running = mkv_completed = mkv_failed = 0
        av1_waiting = av1_running = av1_completed = av1_failed = 0
        for g in self.concat_groups.values():
            if g.zmbc_state == "completed":
                zmbc_completed += 1
            elif g.zmbc_state == "running":
                zmbc_running += 1
            elif g.zmbc_state == "failed":
                zmbc_failed += 1
            else:
                zmbc_waiting += 1

            if g.mkv_concat_state == "completed":
                mkv_completed += 1
            elif g.mkv_concat_state == "running":
                mkv_running += 1
            elif g.mkv_concat_state == "failed":
                mkv_failed += 1
            else:
                mkv_waiting += 1

            if g.av1_concat_state == "completed":
                av1_completed += 1
            elif g.av1_concat_state == "running":
                av1_running += 1
            elif g.av1_concat_state == "failed":
                av1_failed += 1
            else:
                av1_waiting += 1
        return {
            "total": len(self.concat_groups),
            "zmbc": {"waiting": zmbc_waiting, "running": zmbc_running, "completed": zmbc_completed, "failed": zmbc_failed},
            "mkv": {"waiting": mkv_waiting, "running": mkv_running, "completed": mkv_completed, "failed": mkv_failed},
            "av1": {"waiting": av1_waiting, "running": av1_running, "completed": av1_completed, "failed": av1_failed},
        }

    def propagate_metadata_to_group(self, group_name: str,
                                      meta_confirmed: dict,
                                      meta_production_name: str) -> int:
        """Propagate confirmed metadata to all members of a concat group
        that don't already have confirmed metadata. Returns the number of
        members that were updated.
        """
        group = self.concat_groups.get(group_name)
        if not group:
            return 0
        count = 0
        for m in group.member_files:
            j = self.jobs.get(m)
            if j and j.meta_state != "confirmed":
                j.meta_state = "confirmed"
                j.meta_confirmed = meta_confirmed
                if meta_production_name:
                    j.meta_production_name = meta_production_name
                self.log_event(m, "metadata", "propagated")
                count += 1
        return count

    def log_event(self, filename: str, stage: str, status: str,
                  log_path: Optional[str] = None, error: Optional[str] = None) -> None:
        self.events.appendleft(Event(
            timestamp=time.time(),
            filename=filename,
            stage=stage,
            status=status,
            log_path=log_path,
            error=error,
        ))

    def get_summary(self) -> dict:
        """Count summary across all jobs.

        A job is "completed" when at least one pipeline finished successfully
        and no pipeline is failing or running. This handles the common case
        where MKV is disabled but ZMBC is done (or vice versa).
        """
        total = len(self.jobs)
        q = r = c = f = 0
        for job in self.jobs.values():
            any_fail = job.mkv_state == "failed" or job.zmbc_state == "failed"
            any_run = job.mkv_state == "running" or job.zmbc_state == "running"
            both_queued = job.mkv_state == "queued" and job.zmbc_state == "queued"
            if any_fail and not any_run:
                f += 1
            elif any_run:
                r += 1
            elif both_queued:
                q += 1
            elif job.mkv_state == "completed" or job.zmbc_state == "completed":
                c += 1
            else:
                q += 1
        return {"total": total, "queued": q, "running": r, "completed": c, "failed": f}

    def get_pipeline_progress(self) -> dict:
        total = len(self.jobs)
        if total == 0:
            return {"mkv_pct": 0, "zmbc_pct": 0, "av1_pct": 0, "mkv_done": 0, "zmbc_done": 0, "av1_done": 0, "total": 0}
        mkv_done = sum(1 for j in self.jobs.values() if j.mkv_state == "completed")
        zmbc_done = sum(1 for j in self.jobs.values() if j.zmbc_state == "completed")
        av1_done = sum(1 for j in self.jobs.values() if j.av1_state == "completed")
        return {
            "mkv_pct": mkv_done * 100 // total,
            "zmbc_pct": zmbc_done * 100 // total,
            "av1_pct": av1_done * 100 // total,
            "mkv_done": mkv_done,
            "zmbc_done": zmbc_done,
            "av1_done": av1_done,
            "total": total,
        }

    def get_eta_seconds(self) -> Optional[float]:
        now = time.time()
        cutoff = now - 3600
        completed_last_hour = 0
        for j in self.jobs.values():
            if j.mkv_state == "completed" and j.zmbc_state == "completed":
                t_val = max(j.mkv_finish_time or 0, j.zmbc_finish_time or 0)
                if t_val >= cutoff:
                    completed_last_hour += 1
        remaining = sum(
            1 for j in self.jobs.values()
            if j.mkv_state not in ("completed", "failed")
            or j.zmbc_state not in ("completed", "failed")
        )
        if not completed_last_hour or not remaining:
            return None
        return (remaining / completed_last_hour) * 3600

    def load_meta_file(self, meta_path: Path, stage: str) -> Optional[dict]:
        """Load a .meta.{stage}.json file and return the parsed dict, or None."""
        try:
            if meta_path.is_file():
                data = json_lib.loads(meta_path.read_text())
                merged = dict(EMPTY_META)
                merged.update(data)
                return merged
        except (json_lib.JSONDecodeError, OSError):
            pass
        return None

    def _extract_zoom_info(self, filename: str, stage: str, data_dir: str) -> Optional[str]:
        """Parse zoom/scaling info from a job's encoder log.

        Matches lines like:
          [zmbc-encoder] auto-rescale: 640x480 → 320x240 (2× zoom, nearest-neighbour)
          [zoom-debug] ambiguous DOS res 640x400
        """
        try:
            p = log_path(data_dir, filename, stage)
        except ValueError:
            return None
        if p.exists():
            try:
                text = p.read_text()
                for line in text.split("\n"):
                    lower = line.lower()
                    # Check for zoom-related lines:
                    #   "[zoom" matches [zoom-debug] lines
                    #   "× zoom" matches auto-rescale lines like "(2× zoom, ...)"
                    #   "zoom:" matches ffmpeg zoom/scale info
                    if "[zoom" in lower or "× zoom" in lower:
                        return line.strip()
            except OSError:
                pass
        return None

    @staticmethod
    def _parse_zoom_factor(zoom_info: Optional[str]) -> Optional[str]:
        """Extract the integer zoom factor from a zoom info log line.

        Handles formats like:
          auto-rescale: 640x480 -> 320x240 (2x zoom, nearest-neighbour)
          [zoom-debug] ambiguous DOS res 640x400

        Returns "Nx" (e.g. "2x", "4x") or "native" for 1x or None.
        """
        if not zoom_info:
            return None
        # Look for (Nx zoom) or (N× zoom) pattern
        m = re.search(r"\((\d+)\s*[x×]\s*zoom", zoom_info, re.IGNORECASE)
        if m:
            factor = int(m.group(1))
            if factor >= 2:
                return f"{factor}×"
            return "native"
        # Check for "native" keyword
        if "native" in zoom_info.lower():
            return "native"
        return None

    def build_report(self, data_dir: str = "", for_api: bool = False) -> dict:
        """Build the full processing report from all jobs.

        Args:
            data_dir: Optional data directory path for extracting zoom info
                       from encoder log files.
            for_api:  When True, drop the base64 `thumbgrid.dataUrl` payloads
                       (they can be hundreds of KB each) so the raw JSON
                       endpoint stays lean; the HTML page keeps them.
        """
        rows = []
        totals: dict = {
            "input_bytes": 0,
            "mkv_bytes": 0,
            "zmbc_bytes": 0,
            "av1_bytes": 0,
            "mkv_time_s": 0.0,
            "zmbc_time_s": 0.0,
            "av1_time_s": 0.0,
            "frame_count": 0,
            "file_count": 0,
            "mkv_done": 0,
            "zmbc_done": 0,
            "av1_done": 0,
        }

        # Track which files belong to concat groups
        in_concat_group: set[str] = set()
        for g in self.concat_groups.values():
            in_concat_group.update(g.member_files)

        for job in sorted(self.jobs.values(), key=lambda x: x.filename):
            row = job.mixdown_meta()
            # Try to extract zoom info for the per-file table
            if data_dir:
                zoom = self._extract_zoom_info(job.filename, "zmbc", data_dir)
                if zoom:
                    row["zoom_info"] = zoom
                    row["integer_zoom"] = self._parse_zoom_factor(zoom)
            # Concat group membership
            row["concat_group"] = None
            for g in self.concat_groups.values():
                if job.filename in g.member_files:
                    row["concat_group"] = {
                        "production_name": g.production_name,
                        "zmbc_state": g.zmbc_state,
                        "member_count": len(g.member_files),
                    }
                    # Member rows share the concat output's GOP/thumbgrid
                    # data; the plot lives on the group card instead.
                    row.pop("gop_sizes", None)
                    row.pop("gop_frame_counts", None)
                    row.pop("gop_pixel_formats", None)
                    row.pop("thumbgrid", None)
                    break
            rows.append(row)
            if row["input_size"]:
                totals["input_bytes"] += row["input_size"]
            # Count by state even when metadata is missing (pre-existing encodes)
            if row["mkv_state"] == "completed":
                totals["mkv_done"] += 1
                if row["mkv_output_size"]:
                    totals["mkv_bytes"] += row["mkv_output_size"]
            if row["zmbc_state"] == "completed":
                totals["zmbc_done"] += 1
                if row["zmbc_output_size"]:
                    totals["zmbc_bytes"] += row["zmbc_output_size"]
            if row["av1_state"] == "completed":
                totals["av1_done"] += 1
                if row["av1_output_size"]:
                    totals["av1_bytes"] += row["av1_output_size"]
            if row["mkv_time_s"]:
                totals["mkv_time_s"] += row["mkv_time_s"]
            if row["zmbc_time_s"]:
                totals["zmbc_time_s"] += row["zmbc_time_s"]
            if row["av1_time_s"]:
                totals["av1_time_s"] += row["av1_time_s"]
            if row["frame_count"]:
                totals["frame_count"] += row["frame_count"]
            totals["file_count"] += 1

        mkv_savings_pct = None
        zmbc_savings_pct = None
        av1_savings_pct = None
        if totals["input_bytes"] > 0:
            if totals["mkv_bytes"] > 0:
                mkv_savings_pct = round((1 - totals["mkv_bytes"] / totals["input_bytes"]) * 100, 1)
            if totals["zmbc_bytes"] > 0:
                zmbc_savings_pct = round((1 - totals["zmbc_bytes"] / totals["input_bytes"]) * 100, 1)
            if totals["av1_bytes"] > 0:
                av1_savings_pct = round((1 - totals["av1_bytes"] / totals["input_bytes"]) * 100, 1)

        # Build concat group sections with member file details
        concat_sections = []
        for group_name, group in sorted(self.concat_groups.items()):
            members = []
            total_input = 0
            for m in sorted(group.member_files):
                job = self.jobs.get(m)
                if job:
                    row = job.mixdown_meta()
                    # Member files share the concat output's GOP/thumbgrid data;
                    # that plot belongs on the group card, not per member.
                    row.pop("gop_sizes", None)
                    row.pop("gop_frame_counts", None)
                    row.pop("gop_pixel_formats", None)
                    row.pop("thumbgrid", None)
                    # Try to extract zoom info from ZMBC log
                    if data_dir:
                        zoom = self._extract_zoom_info(m, "zmbc", data_dir)
                        if zoom:
                            row["zoom_info"] = zoom
                            row["integer_zoom"] = self._parse_zoom_factor(zoom)
                    members.append(row)
                    if row.get("input_size"):
                        total_input += row["input_size"]

            output_size = None
            output_header = None
            # Concat groups are rebuilt from the scan on restart, which does
            # not restore zmbc_meta — fall back to a member job's shared
            # concat meta so the per-GOP plot survives restarts.
            group_meta = group.zmbc_meta
            if not group_meta:
                for _m in sorted(group.member_files):
                    _mj = self.jobs.get(_m)
                    if _mj and _mj.zmbc_meta:
                        group_meta = _mj.zmbc_meta
                        break
            if group.zmbc_output:
                try:
                    output_size = Path(group.zmbc_output).stat().st_size
                except OSError:
                    pass
                # Get ZMBC header metadata so report shows output video characteristics
                try:
                    output_header = _get_zmbc_header_info(group.zmbc_output)
                except Exception:
                    pass

            section = {
                "production_name": group.production_name,
                "zmbc_state": group.zmbc_state,
                "mkv_concat_state": group.mkv_concat_state,
                "av1_concat_state": group.av1_concat_state,
                "member_count": len(members),
                "total_input_size": total_input,
                "output_size": output_size,
                "compression_ratio": round(output_size / total_input, 4) if output_size and total_input else None,
                "members": members,
                "output_header": output_header or {},
                # Per-GOP sizes + thumbgrid AVIF for the report plot
                "gop_sizes": group_meta.get("gop_sizes"),
                "gop_frame_counts": group_meta.get("gop_frame_counts"),
                "gop_pixel_formats": group_meta.get("gop_pixel_formats"),
                "thumbgrid": group_meta.get("thumbgrid"),
            }
            concat_sections.append(section)

        report = {
            "generated_at": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
            "summary": self.get_summary(),
            "totals": {
                **totals,
                "mkv_savings_pct": mkv_savings_pct,
                "zmbc_savings_pct": zmbc_savings_pct,
                "av1_savings_pct": av1_savings_pct,
            },
            "files": rows,
            "concat_groups": concat_sections,
        }
        if for_api:
            # Replace (don't mutate) — the thumbgrid dicts are shared with
            # the jobs' zmbc_meta, so an in-place pop would strip the base64
            # from the HTML report rendered afterwards.
            for _row in report.get("files") or []:
                _tg = _row.get("thumbgrid")
                if isinstance(_tg, dict):
                    _row["thumbgrid"] = {k: v for k, v in _tg.items() if k != "dataUrl"}
            for _g in report.get("concat_groups") or []:
                _tg = _g.get("thumbgrid")
                if isinstance(_tg, dict):
                    _g["thumbgrid"] = {k: v for k, v in _tg.items() if k != "dataUrl"}
        return report

    def _build_manifest_entry(self, url: str, title: str,
                                 header_info: dict, pouet_meta: dict,
                                 file_size: int,
                                 thumbnail: Optional[str] = None,
                                 folder_name: Optional[str] = None) -> dict:
        """Build a dict matching the web player's ManifestEntry schema."""
        # Determine group name: use Pouët groups if available, otherwise fall back to folder name
        pouet_groups = pouet_meta.get("groups") or []
        group_name = pouet_groups[0] if pouet_groups else folder_name
        groups = pouet_groups if pouet_groups else ([folder_name] if folder_name else [])
        group = group_name if group_name else (folder_name if folder_name else None)

        entry: dict = {
            "url": url,
            "title": title,
            # Stable id for the `#/watch?id=` route key. Deterministic from
            # the (final) title + url so a rebuild keeps ids stable.
            "id": make_media_id(title, url),
            "tags": [],
            "width": header_info.get("width"),
            "height": header_info.get("height"),
            "frameCount": header_info.get("frame_count"),
            "framerateNum": header_info.get("framerate_num"),
            "framerateDen": header_info.get("framerate_den"),
            "pixelFormat": header_info.get("pixel_format"),
            "compression": header_info.get("compression"),
            "audioCodec": header_info.get("audio_codec"),
            # Keep both the legacy primary `group` field and the complete
            # Pouët credit list so the web card can show every group.
            "group": group,
            "groups": groups,
            "pouet_id": pouet_meta.get("pouet_id"),
            # Keep the legacy primary `platform` field and the complete
            # Pouët platform list so the web card can show every platform.
            "platform": (pouet_meta.get("platforms") or [None])[0],
            "platforms": pouet_meta.get("platforms") or [],
            "type": pouet_meta.get("type"),
            "releaseDate": pouet_meta.get("release_date"),
            "releaseParty": pouet_meta.get("release_party"),
            "compo": pouet_meta.get("compo"),
            "ranked": pouet_meta.get("ranked"),
            "popularity": pouet_meta.get("popularity"),
            "fileSize": file_size,
        }
        if thumbnail:
            entry["thumbnail"] = thumbnail
        # Mark as featured for top-rated productions (popularity on 0-1 scale
        # from Pouët vote averages, normalized to 1.0 max).
        pop = pouet_meta.get("popularity")
        if pop is not None and pop >= 0.8:
            entry["featured"] = True
        return {k: v for k, v in entry.items() if v is not None}

    def _find_thumbnail(self, output_path: Path) -> Optional[str]:
        """Look for a thumbnail AVIF file associated with a .zmbc output.

        Returns a URL path relative to /lowres-stream/ for the web player,
        or None if no thumbnail exists.
        """
        output_stem = output_path.stem
        parent_dir = output_path.parent
        for thumb_candidate in [
            parent_dir / f"{output_stem}.thumb.avif",
            parent_dir / output_stem / f"{output_stem}.thumb.avif",
        ]:
            try:
                if thumb_candidate.is_file():
                    # Compute relative path from outputs/lowres-stream/
                    base = parent_dir if parent_dir.name == "lowres-stream" else parent_dir.parent
                    return str(thumb_candidate.relative_to(base))
            except (OSError, ValueError):
                pass
        return None

    def _lookup_pouet_meta(self, prod_name: str) -> dict:
        """Look up Pouët metadata for a production name.

        Checks concat group members first, then individual jobs.
        """
        group = self.concat_groups.get(prod_name)
        if group:
            for m in group.member_files:
                job = self.jobs.get(m)
                if job and job.meta_confirmed:
                    return job.meta_confirmed
        # No concat group — search individual jobs
        for job in self.jobs.values():
            if job.meta_production_name == prod_name and job.meta_confirmed:
                return job.meta_confirmed
        return {}

    def _write_video_metadata(self, output_path: str, prod_name: str, folder_name: Optional[str] = None) -> None:
        """Write a .meta.json file alongside a .zmbc output for the web player.

        Combines ZMBC header info (resolution, frames, fps, codec) with Pouët
        enrichment metadata into a single JSON file compatible with the web
        player's ManifestEntry schema.
        """
        try:
            out = Path(output_path)
            if not out.exists():
                return
            header_info = _get_zmbc_header_info(str(out))
            pouet_meta = self._lookup_pouet_meta(prod_name)
            thumb = self._find_thumbnail(out)
            entry = self._build_manifest_entry(
                url=out.name,
                title=pouet_meta.get("title", prod_name),
                header_info=header_info,
                pouet_meta=pouet_meta,
                file_size=out.stat().st_size,
                thumbnail=thumb,
                folder_name=folder_name if folder_name else out.parent.name,
            )
            out.with_suffix(".meta.json").write_text(json_lib.dumps(entry, indent=2))
        except OSError:
            pass

    def _write_catalog_json(self, data_dir: str) -> None:
        """Write a global catalog.json in outputs/lowres-stream/ listing all
        encoded .zmbc files with their metadata.

        Compatible with the web player's Manifest schema (version 1).
        The catalog is stamped to disk so it can be served as a static
        file via /lowres-stream/catalog.json.
        """
        try:
            outputs_dir = Path(data_dir) / "outputs" / "lowres-stream"
            if not outputs_dir.exists():
                return

            entries: list[dict] = []

            # Collect from concat groups first.
            # Use the concat group name as the display title (not the Pouët title)
            # to avoid duplicate titles when a concat output and an individual
            # encode resolve to the same Pouët production (e.g. "Astral" vs
            # "Astral Blur"). The Pouët metadata is still available via the
            # manifest entry's other fields (platform, type, group, etc.).
            in_concat_zmbc: set[str] = set()
            for group_name, group in self.concat_groups.items():
                if group.zmbc_state == "completed" and group.zmbc_output:
                    output_path = Path(group.zmbc_output)
                    if output_path.exists():
                        in_concat_zmbc.add(output_path.name)
                        header_info = _get_zmbc_header_info(str(output_path))
                        pouet_meta = self._lookup_pouet_meta(group_name)
                        thumb = self._find_thumbnail(output_path)
                        entries.append(self._build_manifest_entry(
                            url=output_path.name,
                            title=group_name,  # prefer group name over Pouët title
                            header_info=header_info,
                            pouet_meta=pouet_meta,
                            file_size=output_path.stat().st_size,
                            thumbnail=thumb,
                            folder_name=group_name,
                        ))

            # Collect individual .zmbc outputs (not part of concat groups)
            for zmbc_file in sorted(outputs_dir.glob("*.zmbc")):
                if zmbc_file.name in in_concat_zmbc:
                    continue
                try:
                    header_info = _get_zmbc_header_info(str(zmbc_file))
                    stem = zmbc_file.stem
                    pouet_meta = {}
                    for job in self.jobs.values():
                        if job.filename.startswith(stem) and job.meta_confirmed:
                            pouet_meta = job.meta_confirmed
                            break
                    thumb = self._find_thumbnail(zmbc_file)
                    entries.append(self._build_manifest_entry(
                        url=zmbc_file.name,
                        title=pouet_meta.get("title", stem),
                        header_info=header_info,
                        pouet_meta=pouet_meta,
                        file_size=zmbc_file.stat().st_size,
                        thumbnail=thumb,
                        folder_name=zmbc_file.parent.name,
                    ))
                except OSError:
                    pass

            catalog = {
                "version": 1,
                "description": "Encoded demoscene captures from the encoding farm",
                "baseUrl": "/lowres-stream/",
                "entries": entries,
            }
            catalog_path = outputs_dir / "catalog.json"
            catalog_path.write_text(json_lib.dumps(catalog, indent=2))
        except OSError:
            pass

    def write_report_json(self, data_dir: str) -> None:
        """Write the current processing report and catalog to disk."""
        try:
            report = self.build_report(data_dir=data_dir)
            (Path(data_dir) / "report.json").write_text(json_lib.dumps(report, indent=2))
        except OSError:
            pass
        # Keep catalog in sync with report
        self._write_catalog_json(data_dir)


def _auto_scale_workers(state: AppState, config: dict) -> int:
    """Spawn additional workers of each type based on current config.
    Only scales up (does NOT kill existing workers).
    Returns total number of new workers spawned.
    """
    spawned = 0
    spec: list[tuple[str, bool, int, t.Any, tuple]] = [
        ("MKV", config.get("mkv_enabled", True), config["mkv_workers"], worker_loop, ("mkv",)),
        ("ZMBC", config.get("zmbc_enabled", True), config["zmbc_workers"], worker_loop, ("zmbc",)),
        ("AV1", config.get("av1_enabled", True), config["av1_workers"], worker_loop, ("av1",)),
        ("META", True, config["metadata_workers"], metadata_worker_loop, ()),
        ("CONCAT", True, config.get("concat_workers", 1), concat_worker_loop, ()),
        ("MKVCONCAT", config.get("mkv_concat_enabled", True), config.get("mkv_concat_workers", 1), mkv_concat_worker_loop, ()),
        ("AV1CONCAT", config.get("av1_concat_enabled", True), config.get("av1_concat_workers", 1), av1_concat_worker_loop, ()),
    ]
    for prefix, enabled, desired, loop_fn, extra_args in spec:
        if not enabled:
            continue
        current = sum(1 for k in state.worker_tasks if k.startswith(f"{prefix}-"))
        if desired > current:
            for i in range(current, desired):
                wid = f"{prefix}-{i + 1}"
                t = asyncio.create_task(loop_fn(state, config, wid, *extra_args))
                state.worker_tasks[wid] = t
                spawned += 1
    return spawned


def ensure_dirs(config: dict) -> None:
    base = Path(config["data_dir"])
    for sub in [
        "working/mkv", "working/zmbc", "working/av1",
        "done/mkv", "done/zmbc", "done/av1",
        "failed/mkv", "failed/zmbc", "failed/av1",
        "logs",
        "outputs/youtube-upload", "outputs/lowres-stream", "outputs/av1-stream",
    ]:
        (base / sub).mkdir(parents=True, exist_ok=True)
    incoming = Path(config["incoming_dir"]) if config.get("incoming_dir") else base / "incoming"
    incoming.mkdir(parents=True, exist_ok=True)


def log_path(data_dir: str, filename: str, stage: str) -> Path:
    """Resolve a log file path, refusing to escape the logs directory.

    `filename` arrives from the URL (`/logs/{filename:path}`) and is
    attacker-influenced; a `../` traversal must not reach outside
    `{data_dir}/logs`. The appended `.{stage}.log` suffix constrains reads
    anyway, but resolve + assert containment so the guard is explicit.
    """
    logs_dir = (Path(data_dir) / "logs").resolve()
    clean_filename = filename.lstrip("/")
    candidate = (logs_dir / f"{clean_filename}.{stage}.log").resolve()
    if not candidate.is_relative_to(logs_dir):
        raise ValueError(f"log path escapes logs dir: {filename}")
    return candidate


def _outputs_exist(config: dict, filename: str, in_concat_group: bool = False) -> bool:
    """Check if output files already exist for a given input filename.

    Returns True if any enabled pipeline has completed output.
    """
    data_dir = Path(config["data_dir"])
    stem = Path(filename).stem

    # Individual outputs (not concat)
    if not in_concat_group:
        if config.get("mkv_enabled", True):
            mkv_out = data_dir / "outputs" / "youtube-upload" / f"{stem}.mkv"
            if mkv_out.is_file():
                return True
        if config.get("zmbc_enabled", True):
            zmbc_out = data_dir / "outputs" / "lowres-stream" / f"{stem}.zmbc"
            if zmbc_out.is_file():
                return True
        if config.get("av1_enabled", True):
            av1_out = data_dir / "outputs" / "av1-stream" / f"{stem}.av1.mkv"
            if av1_out.is_file():
                return True
    return False


def extract_avi_metadata(filepath: str) -> dict:
    """Use ffprobe to extract video metadata from an AVI file.
    Returns an EMPTY_META dict populated with whatever ffprobe reports.
    """
    meta = dict(EMPTY_META)
    try:
        import subprocess
        proc = subprocess.run(
            [
                "ffprobe", "-v", "quiet",
                "-print_format", "json",
                "-show_streams", "-show_format",
                filepath,
            ],
            capture_output=True, text=True, timeout=30,
        )
        if proc.returncode != 0:
            return meta
        data = json_lib.loads(proc.stdout)
        # File-level metadata (input size via stat, not format.size which is unreliable)
        try:
            meta["input_size"] = os.path.getsize(filepath)
        except OSError:
            pass
        format_info = data.get("format", {})
        duration_str = format_info.get("duration")
        if duration_str:
            try:
                dur = float(duration_str)
                # ffprobe prints "N/A" or inf for a damaged header; a non-finite
                # float is not JSON-serialisable, and the encode report it lands
                # in would 500 on serialisation instead of encoding.
                if math.isfinite(dur):
                    meta["duration_seconds"] = dur
            except (ValueError, TypeError):
                pass
        # Stream-level metadata — prefer the first video stream
        for stream in data.get("streams", []):
            codec_type = stream.get("codec_type")
            if codec_type == "video":
                meta["width"] = stream.get("width")
                meta["height"] = stream.get("height")
                meta["video_codec"] = stream.get("codec_name")
                # nb_frames from ffprobe (reliable for AVI)
                nf = stream.get("nb_frames")
                if nf is not None:
                    try:
                        meta["frame_count"] = int(nf)
                    except (ValueError, TypeError):
                        pass
                # r_frame_rate / avg_frame_rate are fractions like "30000/1001"
                for key in ("avg_frame_rate", "r_frame_rate"):
                    fps_str = stream.get(key, "0/1")
                    if "/" in fps_str:
                        try:
                            num, den = fps_str.split("/")
                            if int(den) != 0:
                                meta["fps"] = round(int(num) / int(den), 3)
                                break
                        except (ValueError, ZeroDivisionError, TypeError):
                            pass
            elif codec_type == "audio":
                if meta["audio_codec"] is None:
                    meta["audio_codec"] = stream.get("codec_name")
    except (subprocess.TimeoutExpired, FileNotFoundError, OSError, json_lib.JSONDecodeError):
        pass
    return meta


def _parse_zmbc_info_output(output: str) -> dict:
    """Parse the output of `zmbc-encoder info -i <file>` into a metadata dict.

    Returns keys: width, height, frame_count, fps, framerate_num, framerate_den,
    pixel_format, compression, audio_codec, duration_seconds, file_size.
    """
    meta: dict = {}
    for line in output.splitlines():
        line = line.strip()
        if ":" not in line:
            continue
        key, _, value = line.partition(":")
        key = key.strip().lower().replace(" ", "_")
        value = value.strip()

        res_m = re.match(r"(\d+)x(\d+)", value)
        if key == "resolution" and res_m:
            meta["width"] = int(res_m.group(1))
            meta["height"] = int(res_m.group(2))
        elif key == "frame_count":
            parts = value.split()
            if parts:
                try:
                    meta["frame_count"] = int(parts[0])
                except (ValueError, IndexError):
                    pass
        elif key == "pixel_format":
            meta["pixel_format"] = value.split("(")[0].strip()
        elif key == "compression":
            meta["compression"] = value
        elif key == "audio":
            meta["audio_codec"] = "none" if "None" in value else value.split()[0].rstrip("-– ")
        elif key == "framerate":
            fr_m = re.match(r"(\d+)/(\d+)", value)
            if fr_m:
                meta["framerate_num"] = int(fr_m.group(1))
                meta["framerate_den"] = int(fr_m.group(2))
                meta["fps"] = meta["framerate_num"] / meta["framerate_den"] if meta["framerate_den"] else 0
    return meta


def _get_zmbc_header_info(filepath: str) -> dict:
    """Run `zmbc-encoder info -i <filepath>` and parse the output.
    Returns a dict with metadata keys or empty dict on failure.
    """
    import subprocess
    try:
        env = os.environ.copy()
        proc = subprocess.run(
            [_resolve_encoder_binary(), "info", "-i", filepath],
            capture_output=True, text=True, timeout=30, env=env,
        )
        if proc.returncode != 0:
            return {}
        return _parse_zmbc_info_output(proc.stdout)
    except (subprocess.TimeoutExpired, FileNotFoundError, OSError):
        return {}


async def _stamp_zmbc_meta_chunk(zmbc_path: str, pouet_meta: dict) -> None:
    """Stamp Pouët const fields into the .zmbc file's META chunk.

    Calls `zmbc-encoder tags set --input <path> --meta key=value ...` to embed
    constant metadata (title, author, type, platform, pouet_id, etc.) inside the
    .zmbc file itself so every copy of the file carries its provenance.

    Never stamps runtime state (views, greets, watchers, storage keys).
    Fails silently — the .meta.json sidecar is the authoritative fallback.
    """
    import subprocess

    # Constant fields only — never runtime state.
    const_fields: dict[str, t.Any] = {}
    title = pouet_meta.get("title", "").strip()
    if title:
        const_fields["title"] = title
    author = pouet_meta.get("author", "").strip() or (
        (pouet_meta.get("groups") or [None])[0] or ""
    ).strip()
    if author:
        const_fields["author"] = author
    pt = pouet_meta.get("type", "").strip()
    if pt:
        const_fields["type"] = pt
    platform = (pouet_meta.get("platforms") or [None])[0]
    if platform:
        const_fields["platform"] = str(platform).strip()
    pid = pouet_meta.get("pouet_id", 0)
    if pid:
        const_fields["pouet_id"] = str(pid)
    rel = pouet_meta.get("release_date", "").strip()
    if rel:
        const_fields["release_date"] = rel
    party = pouet_meta.get("release_party", "").strip()
    if party:
        const_fields["release_party"] = party
    compo = pouet_meta.get("compo", "").strip()
    if compo:
        const_fields["compo"] = compo
    ranked = pouet_meta.get("ranked")
    if ranked is not None:
        const_fields["ranked"] = str(ranked)
    pop = pouet_meta.get("popularity")
    if pop is not None and pop:
        const_fields["popularity"] = str(pop)
    # capture_date: ISO-8601 UTC timestamp so the file records when it was encoded.
    const_fields["capture_date"] = datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")

    if not const_fields:
        return

    # Build tags set command: zmbc-encoder tags set --input <path> --meta k=v ...
    cmd = [_resolve_encoder_binary(), "tags", "set", "--input", zmbc_path]
    for k, v in const_fields.items():
        cmd.extend(["--meta", f"{k}={v}"])

    try:
        env = os.environ.copy()
        # Offload the subprocess to a thread so we never block the async event loop.
        proc = await asyncio.to_thread(
            subprocess.run,
            cmd,
            capture_output=True,
            text=True,
            timeout=30,
            env=env,
        )
        if proc.returncode == 0:
            log.info("stamped META chunk on %s: %d field(s)",
                     os.path.basename(zmbc_path), len(const_fields))
        else:
            log.warning("tags set failed for %s (exit %d): %s",
                        os.path.basename(zmbc_path), proc.returncode,
                        proc.stderr.strip()[:200])
    except (subprocess.TimeoutExpired, FileNotFoundError, OSError) as exc:
        log.warning("tags set skipped for %s: %s", os.path.basename(zmbc_path), exc)


def _aggregate_gop_sizes(records: list) -> tuple[list[int], list[int], list[int]]:
    """Aggregate per-frame compressed sizes into per-GOP totals.

    Each `is_keyframe` record starts a new GOP (index 0 is always a
    keyframe). Returns parallel lists: per-GOP compressed bytes, per-GOP
    frame counts, and per-GOP pixel-format byte (all records in a GOP
    share the same `gop_pixel_format`; the last seen wins).
    """
    gop_sizes: list[int] = []
    gop_frames: list[int] = []
    gop_pfs: list[int] = []
    cur_size = 0
    cur_frames = 0
    cur_pf = 0
    for rec in records:
        size = rec.get("compressed_size", 0)
        if rec.get("is_keyframe") and cur_frames > 0:
            # Boundary: flush the completed GOP (whose pixel format is the
            # accumulated one, NOT the new keyframe's) before starting fresh.
            gop_sizes.append(cur_size)
            gop_frames.append(cur_frames)
            gop_pfs.append(cur_pf)
            cur_size = 0
            cur_frames = 0
        pf = rec.get("gop_pixel_format")
        if pf is not None:
            cur_pf = pf
        cur_size += size
        cur_frames += 1
    if cur_frames > 0:
        gop_sizes.append(cur_size)
        gop_frames.append(cur_frames)
        gop_pfs.append(cur_pf)
    return gop_sizes, gop_frames, gop_pfs


def _resolve_inspect_binary() -> str:
    """Resolve the `zmbc-inspect` binary for the per-GOP report data.

    Priority: `ZMBC_INSPECT_BIN` env override, then PATH lookup, then the
    local release build dir (dev convenience). Falls back to the bare
    command name so a failure surfaces gracefully in the caller.
    """
    exe = (os.environ.get("ZMBC_INSPECT_BIN")
           or os.environ.get("ZMBC_INSPECT")
           or shutil.which("zmbc-inspect"))
    if exe:
        return exe
    dev_bin = Path.home() / "target" / "release" / "zmbc-inspect"
    if dev_bin.is_file():
        return str(dev_bin)
    return "zmbc-inspect"


def _resolve_encoder_binary() -> str:
    """Resolve the `zmbc-encoder` binary for encode / tags / info runs.

    Priority: `ZMBC_ENCODER_BIN` env override, then PATH lookup, then the
    bare command name so a failure surfaces gracefully in the caller.
    Mirrors `_resolve_inspect_binary` and the presign relay's
    `ZMBC_ENCODER_BIN` / `ZMBC_INSPECT_BIN` handling.
    """
    return (os.environ.get("ZMBC_ENCODER_BIN")
            or shutil.which("zmbc-encoder")
            or "zmbc-encoder")


def _collect_gop_report_data(zmbc_path: str) -> dict:
    """Best-effort per-GOP stats + thumbgrid for a completed .zmbc output.

    Runs `zmbc-inspect thumbgrid` to write `<stem>-thumbgrid.avif` next
    to the output (the report hover thumbnails; fixed 8-col geometry —
    no layout.json sidecar), and `zmbc-inspect zmbc --json` to aggregate
    per-GOP compressed sizes for the report plot.

    Returns a dict with `gop_sizes`, `gop_frame_counts` and `thumbgrid`
    (url + fixed-geometry placement) — or `{}` on any failure so the
    report simply omits the plot.
    """
    out = Path(zmbc_path)
    result: dict = {}
    try:
        inspect_bin = _resolve_inspect_binary()
        grid_avif = out.with_name(f"{out.stem}-thumbgrid.avif")

        # ── Render the thumbgrid AVIF (fixed 8-col geometry) ──
        proc = subprocess.run(
            [inspect_bin, "thumbgrid", zmbc_path, "--output", str(grid_avif)],
            capture_output=True, text=True, timeout=120,
        )
        if proc.returncode == 0 and grid_avif.is_file():
            # Embed the grid as base64 so the report page is
            # self-contained (no /lowres-stream/ fetch needed for hovers).
            # Sniff the magic bytes so the data-URL MIME stays correct even
            # if the generator ever falls back to PNG output.
            data_url = None
            try:
                raw = grid_avif.read_bytes()
                if raw[:8] == b"\x89PNG\r\n\x1a\n":
                    mime = "image/png"
                else:
                    mime = "image/avif"  # AVIF is a BMFF box (ftyp) — default
                b64 = base64.b64encode(raw).decode("ascii")
                data_url = f"data:{mime};base64,{b64}"
            except OSError:
                pass
            # Grid shape is fixed (8 cols × N rows of 160×120 cells);
            # rows/cells are filled from the GOP count once the JSON
            # report is parsed below — no layout.json sidecar.
            result["thumbgrid"] = {
                "url": f"{out.stem}-thumbgrid.avif",
                "dataUrl": data_url,
                "cols": 8,
                "rows": 0,
                "cellW": 160,
                "cellH": 120,
                "cells": [],
            }
        else:
            log.warning("thumbgrid skipped for %s (exit %d)", out.name, proc.returncode)

        # ── Per-GOP sizes from the frame-size JSON report ──────────
        tmp_report = None
        try:
            with tempfile.NamedTemporaryFile(
                prefix="zmbc-gop-", suffix=".json", delete=False
            ) as tf:
                tmp_report = tf.name
            proc2 = subprocess.run(
                [inspect_bin, "zmbc", zmbc_path, "--json", "-n", "0",
                 "--output", tmp_report],
                capture_output=True, text=True, timeout=120,
            )
            if proc2.returncode == 0 and os.path.getsize(tmp_report) > 0:
                data = json_lib.loads(open(tmp_report).read())
                sizes, frames, pfs = _aggregate_gop_sizes(data.get("records") or [])
                result["gop_sizes"] = sizes
                result["gop_frame_counts"] = frames
                result["gop_pixel_formats"] = pfs
                # Fixed 8-col geometry: rows + per-GOP cell placement from
                # the GOP count (no layout.json).
                tg = result.get("thumbgrid")
                if tg:
                    n = len(frames)
                    tg["rows"] = (n + 7) // 8
                    tg["cells"] = [
                        {"gop_index": i, "col": i % 8, "row": i // 8}
                        for i in range(n)
                    ]
        finally:
            if tmp_report:
                try:
                    os.unlink(tmp_report)
                except OSError:
                    pass
    except Exception as exc:
        log.warning("per-GOP report data skipped for %s: %s", Path(zmbc_path).name, exc)
    return result


def _parse_meta_basename(filename: str) -> tuple[Optional[str], Optional[str]]:
    """Given a meta filename like 'astral_001.meta.mkv.json', return ("astral_001.avi", "mkv")."""
    for stage in ("mkv", "zmbc"):
        suffix = f".meta.{stage}.json"
        if filename.endswith(suffix):
            stem = filename[: -len(suffix)]
            return (f"{stem}.avi", stage)
    return (None, None)


async def gop_backfill_loop(state: AppState, config: dict) -> None:
    """Best-effort backfill of per-GOP report data for completed ZMBC
    outputs that predate the feature (or were imported later).

    Runs `zmbc-inspect` (thumbgrid AVIF + per-GOP sizes) for at most one
    file per pass so a cold-start backfill stays cheap, and marks outputs
    as attempted so failures don't retry every pass.

    This task is intentionally independent of the worker tasks managed by
    the /api/restart handler (like scanner_loop): it is created once in
    main() and must NOT be recreated by restart_workers.
    """
    while True:
        outputs_dir = Path(config["data_dir"]) / "outputs" / "lowres-stream"
        picked = None  # (kind, target, output_path)
        for job in state.jobs.values():
            if job.zmbc_state != "completed" or job.zmbc_meta.get("gop_sizes"):
                continue
            out = outputs_dir / job.filename.replace(".avi", ".zmbc")
            if (out.is_file() and str(out) not in state.gop_backfill_attempted
                    and str(out) not in state.gop_backfill_inflight):
                picked = (job, out)
                break
        if picked is None:
            for group in state.concat_groups.values():
                if (group.zmbc_state == "completed"
                        and not group.zmbc_meta.get("gop_sizes")
                        and group.zmbc_output
                        and str(group.zmbc_output) not in state.gop_backfill_attempted
                        and str(group.zmbc_output) not in state.gop_backfill_inflight):
                    picked = (group, Path(group.zmbc_output))
                    break
        if picked is None:
            await asyncio.sleep(3)
            continue
        target, out = picked
        state.gop_backfill_attempted.add(str(out))
        state.gop_backfill_inflight.add(str(out))
        try:
            gop_data = await asyncio.to_thread(_collect_gop_report_data, str(out))
        finally:
            state.gop_backfill_inflight.discard(str(out))
        if gop_data:
            target.zmbc_meta.update(gop_data)
            log.info("backfilled per-GOP report data for %s", out.name)
        await asyncio.sleep(1)


async def scanner_loop(state: AppState, config: dict) -> None:
    data_dir = Path(config["data_dir"])
    incoming_dir = Path(config["incoming_dir"]) if config.get("incoming_dir") else data_dir / "incoming"
    done_dirs = {
        "mkv": (data_dir / "done" / "mkv", data_dir / "failed" / "mkv"),
        "zmbc": (data_dir / "done" / "zmbc", data_dir / "failed" / "zmbc"),
        "av1": (data_dir / "done" / "av1", data_dir / "failed" / "av1"),
    }
    meta_patterns = {
        "mkv": data_dir / "done" / "mkv" / "*.meta.mkv.json",
        "zmbc": data_dir / "done" / "zmbc" / "*.meta.zmbc.json",
        "av1": data_dir / "done" / "av1" / "*.meta.av1.json",
    }

    while True:
        found_new = 0

        # 1) Scan done/failed dirs for completed files
        for stage, (done_dir, failed_dir) in done_dirs.items():
            for lookup_dir, state_val in [(done_dir, "completed"), (failed_dir, "failed")]:
                if not lookup_dir.exists():
                    continue
                for f in lookup_dir.iterdir():
                    if not f.is_file() or ".meta." in f.name:
                        continue
                    name = f.stem + ".avi"
                    job = state.jobs.get(name)
                    if job is None:
                        job = Job(filename=name)
                        state.jobs[name] = job
                    attr = f"{stage}_state"
                    old_state = getattr(job, attr)
                    if old_state == "queued":
                        setattr(job, attr, state_val)
                        if state_val == "completed":
                            setattr(job, f"{stage}_finish_time", f.stat().st_mtime)
                            found_new += 1

        # 2) Load metadata JSON files
        for stage, pattern in meta_patterns.items():
            for meta_file in sorted(Path(pattern.parent).glob(pattern.name)):
                avi_name, meta_stage = _parse_meta_basename(meta_file.name)
                if avi_name and meta_stage == stage:
                    job = state.jobs.get(avi_name)
                    if job is not None:
                        meta = state.load_meta_file(meta_file, stage)
                        if meta:
                            setattr(job, f"{stage}_meta", meta)

        # 3) Scan incoming dir for new files
        incoming_dir.mkdir(parents=True, exist_ok=True)
        skip_existing = config.get("skip_existing", True)
        for f in sorted(incoming_dir.glob("*.avi")):
            name = f.name
            if name not in state.jobs:
                # Check if outputs already exist (skip_existing feature)
                if skip_existing and _outputs_exist(config, name, in_concat_group=False):
                    state.log_event(name, "scanner", "skipped", error="outputs already exist")
                    continue
                job = Job(filename=name)
                # Extract AVI metadata via ffprobe so the report has
                # width/height/frame_count/fps immediately (doesn't depend
                # on MKV or ZMBC pipeline completing).
                avi_meta = extract_avi_metadata(str(f))
                if any(v is not None for v in avi_meta.values()):
                    job.mkv_meta = avi_meta
                state.jobs[name] = job
                state.log_event(name, "scanner", "discovered", None)
                found_new += 1

        # 4) Queue metadata lookup for pending files
        for name, job in list(state.jobs.items()):
            if job.meta_state == "pending" and name not in state.metadata_queued:
                state.metadata_queue.put_nowait(name)
                state.metadata_queued.add(name)
                state.log_event(name, "metadata", "queued")

        # 5) Build concat groups from confirmed metadata + filename-based groups
        # Files sharing a confirmed production name with >=2 members
        # get encoded as one concatenated ZMBC instead of individually.
        # Additionally, files sharing an extracted production name (from filename)
        # are auto-grouped so multi-part captures are grouped even before review.
        groups: dict[str, set[str]] = {}
        for name, job in list(state.jobs.items()):
            # Group by confirmed metadata title (preferred).
            # This is tracked separately from the production-name group so
            # files with different confirmed titles (multi-part captures)
            # still get concat-grouped by their shared production name.
            if job.meta_state == "confirmed" and job.meta_confirmed:
                title = job.meta_confirmed.get("title", "")
                if title and not job.meta_confirmed.get("_no_match"):
                    groups.setdefault(title, set()).add(name)
                    # NOTE: no 'continue' here — fall through to also add
                    # to the production-name group so multi-part captures
                    # with different Pouët titles still concat-group.
            # Group by extracted production name (auto-group)
            pname = job.meta_production_name or extract_production_name(name)
            if pname:
                groups.setdefault(pname, set()).add(name)

        in_concat_group: set[str] = set()
        for prod_name, members in groups.items():
            if len(members) < 2:
                continue
            in_concat_group.update(members)

            if prod_name not in state.concat_groups:
                state.concat_groups[prod_name] = ConcatGroup(
                    production_name=prod_name,
                    member_files=sorted(members),
                )
            group = state.concat_groups[prod_name]

            # Propagate confirmed metadata across all group members
            confirmed_meta = None
            for m in members:
                j = state.jobs.get(m)
                if j and j.meta_state == "confirmed" and j.meta_confirmed:
                    confirmed_meta = (j.meta_confirmed, j.meta_production_name)
                    break
            if confirmed_meta:
                meta_confirmed, meta_prod_name = confirmed_meta
                state.propagate_metadata_to_group(prod_name, meta_confirmed, meta_prod_name or "")

            # Queue concat as soon as all members have confirmed metadata
            # (directly from source AVI files, no MKV dependency).
            all_confirmed = all(
                state.jobs.get(m) and state.jobs[m].meta_state == "confirmed"
                for m in members
            )
            if all_confirmed:
                # Check if concat outputs already exist (skip_existing feature)
                skip_existing = config.get("skip_existing", True)
                if skip_existing:
                    safe_name = prod_name.replace(" ", "_").replace("/", "_").lower()
                    outputs_dir = Path(config["data_dir"]) / "outputs"
                    if config.get("zmbc_enabled", True):
                        zmbc_concat_out = outputs_dir / "lowres-stream" / f"{safe_name}.zmbc"
                        if zmbc_concat_out.is_file():
                            log.info("skipping ZMBC concat for %s: output exists", prod_name)
                            group.zmbc_state = "completed"
                            group.zmbc_output = str(zmbc_concat_out)
                    if config.get("mkv_concat_enabled", True):
                        mkv_concat_out = outputs_dir / "youtube-upload" / f"{safe_name}.mkv"
                        if mkv_concat_out.is_file():
                            log.info("skipping MKV concat for %s: output exists", prod_name)
                            group.mkv_concat_state = "completed"
                            group.mkv_concat_output = str(mkv_concat_out)
                    if config.get("av1_concat_enabled", True):
                        av1_concat_out = outputs_dir / "av1-stream" / f"{safe_name}.av1.mkv"
                        if av1_concat_out.is_file():
                            log.info("skipping AV1 concat for %s: output exists", prod_name)
                            group.av1_concat_state = "completed"
                            group.av1_concat_output = str(av1_concat_out)

                # Queue ZMBC concat
                if config.get("zmbc_enabled", True) and group.zmbc_state == "waiting":
                    if prod_name not in state.concat_queued:
                        state.concat_queue.put_nowait(prod_name)
                        state.concat_queued.add(prod_name)
                    group.zmbc_state = "queued"
                    state.log_event(prod_name, "concat", "queued")

                # Queue MKV concat
                if config.get("mkv_concat_enabled", True) and group.mkv_concat_state == "waiting":
                    if prod_name not in state.mkv_concat_queued:
                        state.mkv_concat_queue.put_nowait(prod_name)
                        state.mkv_concat_queued.add(prod_name)
                    group.mkv_concat_state = "queued"
                    state.log_event(prod_name, "mkv_concat", "queued")

                # Queue AV1 concat
                if config.get("av1_concat_enabled", True) and group.av1_concat_state == "waiting":
                    if prod_name not in state.av1_concat_queued:
                        state.av1_concat_queue.put_nowait(prod_name)
                        state.av1_concat_queued.add(prod_name)
                    group.av1_concat_state = "queued"
                    state.log_event(prod_name, "av1_concat", "queued")

        # 6) Queue MKV + ZMBC + AV1 work (no longer requires confirmed metadata).
        # Encoding starts immediately after discovery; Pouët metadata
        # enrichment runs in parallel and is attached to the output later.
        # Respect pipeline toggles so settings take effect without restart.
        for name, job in list(state.jobs.items()):
            if config.get("mkv_enabled", True) and job.mkv_state == "queued" and name not in state.mkv_queued:
                state.mkv_queue.put_nowait(name)
                state.mkv_queued.add(name)
                state.log_event(name, "mkv", "queued")
            # Only queue INDIVIDUAL ZMBC for files not in a concat group
            if config.get("zmbc_enabled", True) and job.zmbc_state == "queued" and name not in state.zmbc_queued \
                    and name not in in_concat_group:
                state.zmbc_queue.put_nowait(name)
                state.zmbc_queued.add(name)
                state.log_event(name, "zmbc", "queued")
            # Queue AV1 for all files (concat members get their own AV1 encode)
            # Also retry failed AV1 jobs automatically
            if config.get("av1_enabled", True):
                if job.av1_state == "queued" and name not in state.av1_queued:
                    state.av1_queue.put_nowait(name)
                    state.av1_queued.add(name)
                    state.log_event(name, "av1", "queued")
                elif job.av1_state == "failed" and name not in state.av1_queued:
                    job.av1_state = "queued"
                    state.av1_queued.add(name)
                    state.log_event(name, "av1", "retry_queued")

        # 7) Write out the latest report JSON
        state.write_report_json(config["data_dir"])

        if found_new:
            log.info("scanner discovered %d new item(s), %d total jobs",
                     found_new, len(state.jobs))

        await asyncio.sleep(config["scan_interval"])


async def worker_loop(state: AppState, config: dict, worker_id: str, task_type: str) -> None:
    data_dir = config["data_dir"]
    data_dir_path = Path(data_dir)
    cmd_tpl = config[f"{task_type}_command"]
    if task_type == "mkv":
        queue = state.mkv_queue
    elif task_type == "zmbc":
        queue = state.zmbc_queue
    elif task_type == "av1":
        queue = state.av1_queue
    else:
        raise ValueError(f"unknown task_type: {task_type}")
    attr_state = f"{task_type}_state"
    attr_start = f"{task_type}_start_time"
    attr_finish = f"{task_type}_finish_time"
    meta_attr = f"{task_type}_meta"

    info = WorkerInfo(worker_id=worker_id, task_type=task_type)
    state.workers[worker_id] = info
    state.log_event(f"worker {worker_id}", "system", "started")

    while True:
        filename = await queue.get()

        # If the pipeline is disabled, skip this job and clear the queued
        # flag so the scanner can re-queue it when re-enabled.
        if not config.get(f"{task_type}_enabled", True):
            if task_type == "mkv":
                state.mkv_queued.discard(filename)
            elif task_type == "zmbc":
                state.zmbc_queued.discard(filename)
            elif task_type == "av1":
                state.av1_queued.discard(filename)
            info.current_job = None
            info.started_at = None
            continue

        # If the farm is not running, re-queue and wait
        if not config.get("farm_running", False):
            await queue.put(filename)
            await asyncio.sleep(1)
            continue

        info.current_job = filename
        info.started_at = time.time()

        job = state.jobs.get(filename)
        if job is None:
            job = Job(filename=filename)
            state.jobs[filename] = job

        if getattr(job, attr_state) in ("completed", "failed"):
            info.current_job = None
            info.started_at = None
            continue

        setattr(job, attr_state, "running")
        setattr(job, attr_start, time.time())
        state.log_event(filename, task_type, "started")

        input_dir = Path(config["incoming_dir"]) if config.get("incoming_dir") else data_dir_path / "incoming"
        input_path = str(input_dir / filename)
        # The command templates are shell scripts (`avi-to-mkv.sh {input}`),
        # so the filename lands inside a shell string — quote it or a file
        # named `x; rm -rf ~ .avi` would execute.
        cmd = cmd_tpl.replace("{input}", shlex.quote(input_path))
        # AV1 also needs an output path
        if task_type == "av1":
            output_dir = data_dir_path / "outputs" / "av1-stream"
            output_dir.mkdir(parents=True, exist_ok=True)
            output_stem = Path(filename).stem
            output_path = output_dir / f"{output_stem}.av1.mkv"
            cmd = cmd.replace("{output}", shlex.quote(str(output_path)))
        log_file = log_path(data_dir, filename, task_type)
        log_file.parent.mkdir(parents=True, exist_ok=True)

        t0 = time.time()
        try:
            subprocess_env = os.environ.copy()
            subprocess_env["ZMBC_FARM_DATA_DIR"] = data_dir
            subprocess_env["ZMBC_FARM_MULTI_RES"] = str(config.get("multi_res", True)).lower()
            subprocess_env["ZMBC_FARM_FORCE_INTEGER_ZOOM"] = config.get("force_integer_zoom", "auto")
            subprocess_env["ZMBC_FARM_ZSTD_LEVEL"] = str(config.get("zstd_level", 19))
            subprocess_env["ZMBC_FARM_EXTRACT_THUMBNAILS"] = str(config.get("extract_thumbnails", True)).lower()
            subprocess_env["ZMBC_FARM_THUMB_INTERVAL"] = str(config.get("thumb_interval", 1))
            # AV1-specific environment variables
            subprocess_env["AV1_ENCODER"] = config.get("av1_encoder", "libsvtav1")
            subprocess_env["AV1_CRF"] = str(config.get("av1_crf", 20))
            subprocess_env["AV1_CPU_USED"] = str(config.get("av1_cpu_used", 6))
            subprocess_env["AV1_PIX_FMT"] = config.get("av1_pix_fmt", "yuv420p10le")
            subprocess_env["AV1_KEYINT_SECONDS"] = str(config.get("av1_keyint_seconds", 10))
            subprocess_env["OPUS_BITRATE"] = config.get("av1_opus_bitrate", "128k")
            subprocess_env["AV1_HALF_RES"] = "1" if config.get("av1_half_res", False) else "0"
            subprocess_env["AV1_FORCE_INTEGER_ZOOM"] = config.get("av1_force_integer_zoom", "auto")
            # The shell templates invoke `zmbc-encoder` by bare name; when
            # ZMBC_ENCODER_BIN points at a specific build, expose its
            # directory on PATH so the scripted pipeline resolves it.
            encoder_bin = os.environ.get("ZMBC_ENCODER_BIN")
            if encoder_bin:
                subprocess_env["PATH"] = (
                    f"{os.path.dirname(encoder_bin)}:{subprocess_env.get('PATH', '')}")
            proc = await asyncio.create_subprocess_shell(
                cmd,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
                env=subprocess_env,
            )
            stdout, stderr = await proc.communicate()
            t1 = time.time()
            rc = proc.returncode

            stdout_str = stdout.decode(errors="replace")
            stderr_str = stderr.decode(errors="replace")
            log_content = (
                f"Command: {cmd}\n"
                f"Start: {datetime.fromtimestamp(t0)}\n"
                f"End: {datetime.fromtimestamp(t1)}\n"
                f"Exit code: {rc}\n"
                f"Duration: {t1 - t0:.1f}s\n"
                f"--- stdout ---\n"
                f"{stdout_str}\n"
                f"--- stderr ---\n"
                f"{stderr_str}\n"
            )
            log_file.write_text(log_content)

            if rc == 0:
                setattr(job, attr_state, "completed")
                setattr(job, attr_finish, t1)
                state.log_event(filename, task_type, "completed", str(log_file))

                # Build structured metadata from the output file + existing AVI info.
                # We don't rely on shell scripts writing .meta.json files —
                # compute it here so the report always has rich data.
                if task_type == "zmbc":
                    output_dir_name = "lowres-stream"
                    output_ext = "zmbc"
                elif task_type == "av1":
                    output_dir_name = "av1-stream"
                    output_ext = "av1.mkv"
                else:
                    output_dir_name = "youtube-upload"
                    output_ext = "mkv"
                output_dir = data_dir_path / "outputs" / output_dir_name
                output_stem = Path(filename).stem
                # Check per-video folder first, then flat directory
                output_candidates = [
                    output_dir / output_stem / f"{output_stem}.{output_ext}",
                    output_dir / f"{output_stem}.{output_ext}",
                ]
                output_size = None
                for out_path in output_candidates:
                    try:
                        if out_path.is_file():
                            output_size = out_path.stat().st_size
                            break
                    except OSError:
                        pass

                # Start from whatever AVI metadata we already have (width,height,fps,etc.)
                meta = dict(job.mkv_meta if task_type == "zmbc" else EMPTY_META)
                meta["output_size"] = output_size
                if output_size and meta.get("input_size"):
                    meta["compression_ratio"] = round(output_size / meta["input_size"], 4)
                meta["encode_time_seconds"] = t1 - t0
                meta["completed_at"] = datetime.fromtimestamp(t1).isoformat()
                setattr(job, meta_attr, meta)

                # Write per-video .meta.json for individual ZMBC encodes
                if task_type == "zmbc" and output_size is not None:
                    prod_name = job.meta_production_name or extract_production_name(filename)
                    for out_path in output_candidates:
                        try:
                            if out_path.is_file():
                                state._write_video_metadata(str(out_path), prod_name, folder_name=out_path.parent.name)
                                # Stamp Pouët const fields into the .zmbc META chunk.
                                if job.meta_confirmed:
                                    await _stamp_zmbc_meta_chunk(str(out_path), job.meta_confirmed)
                                # Per-GOP sizes + thumbgrid AVIF for the report plot.
                                # Guard with the shared in-flight set so the background
                                # backfill loop doesn't duplicate this work.
                                state.gop_backfill_inflight.add(str(out_path))
                                try:
                                    gop_data = await asyncio.to_thread(
                                        _collect_gop_report_data, str(out_path)
                                    )
                                finally:
                                    state.gop_backfill_inflight.discard(str(out_path))
                                if gop_data:
                                    meta.update(gop_data)
                                    setattr(job, meta_attr, meta)
                                break
                        except OSError:
                            pass
            else:
                error_msg = (stderr_str.strip() or stdout_str.strip() or f"exit code {rc}")[:200]
                setattr(job, attr_state, "failed")
                setattr(job, attr_finish, t1)
                state.log_event(filename, task_type, "failed", str(log_file), error_msg)
        except Exception as exc:
            t1 = time.time()
            error_msg = str(exc)[:200]
            setattr(job, attr_state, "failed")
            setattr(job, attr_finish, t1)
            log_content = (
                f"Command: {cmd}\n"
                f"Start: {datetime.fromtimestamp(t0)}\n"
                f"End: {datetime.fromtimestamp(t1)}\n"
                f"Exception: {exc}\n"
            )
            log_file.write_text(log_content)
            state.log_event(filename, task_type, "failed", str(log_file), error_msg)

        # Trigger report update after each job finishes
        state.write_report_json(config["data_dir"])

        info.current_job = None
        info.started_at = None


# ── Metadata worker ───────────────────────────────────────────────────────

# ── Pouët API client ────────────────────────────────────────────────────
# Calls api.pouet.net directly. No local database caching.

POUET_SEARCH_URL = "https://api.pouet.net/v1/search/prod/"
POUET_PROD_URL = "https://api.pouet.net/v1/prod/"
POUET_API_TIMEOUT = 15


# Capture-session suffix pattern: _NN or _NNN or _NNNN at end of stem
CAPTURE_SUFFIX_RE = re.compile(r"_(0?\d{1,4})$")


def _levenshtein(s1: str, s2: str) -> int:
    """Compute the Levenshtein edit distance between two strings."""
    if len(s1) < len(s2):
        return _levenshtein(s2, s1)
    if len(s2) == 0:
        return len(s1)
    prev_row = list(range(len(s2) + 1))
    for i, c1 in enumerate(s1):
        curr_row = [i + 1]
        for j, c2 in enumerate(s2):
            cost = 0 if c1 == c2 else 1
            curr_row.append(
                min(
                    prev_row[j + 1] + 1,  # deletion
                    curr_row[j] + 1,       # insertion
                    prev_row[j] + cost,    # substitution
                )
            )
        prev_row = curr_row
    return prev_row[-1]


def _name_similarity(a: str, b: str) -> float:
    """Compute a similarity score between two strings (0.0 = no match)."""
    a_lower = a.lower().strip()
    b_lower = b.lower().strip()
    if a_lower == b_lower:
        return 1.0
    if a_lower in b_lower or b_lower in a_lower:
        longer = max(len(a_lower), len(b_lower))
        shorter = min(len(a_lower), len(b_lower))
        if longer > 0:
            return 0.8 * (shorter / longer)
        return 0.8
    distance = _levenshtein(a_lower, b_lower)
    max_len = max(len(a_lower), len(b_lower))
    if max_len == 0:
        return 1.0
    return 1.0 - (distance / max_len)


def extract_production_name(filename: str) -> str:
    """Extract the demoscene production name from an AVI filename."""
    stem = os.path.splitext(os.path.basename(filename))[0]
    match = CAPTURE_SUFFIX_RE.search(stem)
    if match:
        stem = stem[: match.start()]
    name = stem.replace("-", " ").replace("_", " ").strip()
    if name.isdigit():
        return name
    return name.title()


def _search_pouet_api(name: str, max_results: int = 10) -> list[tuple[dict, float]]:
    """Search Pouët HTTP API and return candidates scoring above threshold.

    Calls the public api.pouet.net search endpoint. Runs synchronously
    (call via asyncio.to_thread for async contexts). Rate-limit friendly:
    at most one request per scan cycle.
    """
    url = f"{POUET_SEARCH_URL}?q={urllib.parse.quote(name)}"
    try:
        req = urllib.request.Request(
            url,
            headers={"User-Agent": "zmbv-encode-farm/1.0"},
        )
        with urllib.request.urlopen(req, timeout=POUET_API_TIMEOUT) as resp:
            data = json_lib.loads(resp.read())
    except Exception:
        return []

    results = data.get("results") or []
    # The live endpoint returns `results` as an OBJECT KEYED BY PROD ID
    # ({"49954": {...}}), not an array — iterating it directly yields the string
    # keys. Other/older endpoints return an array. Accept both shapes, and skip
    # anything that is not a prod object rather than raising: this API's
    # response contract is evidently not pinned.
    items = list(results.values()) if isinstance(results, dict) else results
    scored: list[tuple[float, dict]] = []

    for item in items:
        if not isinstance(item, dict):
            continue
        prod = item.get("prod", item)
        if not isinstance(prod, dict):
            continue
        prod_name = prod.get("name", "")
        score = _name_similarity(name, prod_name)
        if score >= 0.3:
            simplified = _simplify_production(prod)
            scored.append((score, simplified))

    if not scored:
        return []
    scored.sort(key=lambda x: (-x[0], _type_priority(x[1].get("type", ""))))
    return scored[:max_results]


def _raw_to_display(raw: str) -> str:
    """Convert a raw stem segment to a display name."""
    s = raw.replace("-", " ").replace("_", " ").strip()
    if not s:
        return ""
    if s.isdigit():
        return s
    return s.title()


def _clean_name(raw: str) -> str:
    """Convert a raw underscore/hyphen-separated string to a display name."""
    s = raw
    m = CAPTURE_SUFFIX_RE.search(s)
    if m:
        s = s[: m.start()]
    s = s.replace("-", " ").replace("_", " ").strip()
    if not s:
        return ""
    if s.isdigit():
        return s
    return s.title()


def _generate_fallback_names(stem: str) -> list[str]:
    """Generate candidate production names from a raw filename stem.

    The capture suffix (_001, _02, etc.) is stripped first so fallback
    names don't include session numbers (e.g., "Blur 001" from
    "astral_blur_001").
    """
    # Strip capture suffix before generating fallbacks
    clean = stem
    m = CAPTURE_SUFFIX_RE.search(stem)
    if m:
        clean = stem[: m.start()]

    candidates: list[str] = []
    seen: set[str] = set()

    def _add(name: str) -> None:
        if name and name not in seen:
            seen.add(name)
            candidates.append(name)

    _add(_raw_to_display(clean))
    _add(_clean_name(clean))
    parts = clean.split("_")
    if len(parts) >= 3:
        inner = "_".join(parts[1:])
        _add(_raw_to_display(inner))
        _add(_clean_name(inner))
    elif len(parts) == 2:
        _, second = parts
        _add(_raw_to_display(second))
        _add(_clean_name(second))
    return candidates


def _type_priority(prod_type: str) -> int:
    """Prefer certain production types when scoring ambiguous results."""
    preferences = {
        "demo": 0, "64k": 1, "128k": 2, "4k": 3, "256b": 4,
        "intro": 5, "invitation": 6, "music": 7, "bbstro": 8, "c64demo": 9,
    }
    return preferences.get(prod_type, 99)


def _simplify_production(prod: dict) -> dict:
    """Extract a simplified metadata dict from a full Pouët production object."""
    groups = [g["name"] for g in prod.get("groups", []) if g.get("name")]
    platforms = [
        p["name"]
        for p in (prod.get("platforms") or {}).values()
        if isinstance(p, dict) and p.get("name")
    ]
    # voteavg from the Pouët API is a string (e.g. "7.8"); convert to float.
    raw_vote = prod.get("voteavg", 0)
    try:
        vote_avg = float(raw_vote)
        if not math.isfinite(vote_avg):
            vote_avg = 0.0
    except (ValueError, TypeError):
        vote_avg = 0.0

    # Competition placement lives in `placings[]` (one entry per party where
    # the production competed: party + compo_name + ranking). Top-level
    # `rank` is the site-wide popularity rank, NOT the compo rank — reading
    # it here is why compo/ranked were never filled.
    placings = prod.get("placings") or []
    placing = placings[0] if placings else {}
    placing_party = placing.get("party") if isinstance(placing.get("party"), dict) else None
    party_obj = placing_party if isinstance(placing_party, dict) else (
        prod.get("party") if isinstance(prod.get("party"), dict) else None
    )
    placing_rank = placing.get("ranking")
    if placing_rank is None:
        placing_rank = prod.get("party_place")
    try:
        ranked = int(str(placing_rank)) if placing_rank is not None else None
    except (ValueError, TypeError):
        ranked = None

    return {
        "title": prod.get("name", ""),
        "pouet_id": int(prod["id"]) if str(prod.get("id", "0")).isdigit() else 0,
        "type": prod.get("type", ""),
        "release_date": prod.get("releaseDate", ""),
        "added_date": prod.get("addedDate", ""),
        "groups": groups,
        "author": groups[0] if groups else None,
        "platforms": platforms,
        "download": prod.get("download", ""),
        "vote_avg": vote_avg,
        "popularity": vote_avg,
        "release_party": party_obj.get("name") if party_obj else None,
        "compo": placing.get("compo_name") or (prod.get("compo", {}).get("name") if isinstance(prod.get("compo"), dict) else None),
        "ranked": ranked,
    }


def _fetch_pouet_candidates(stem: str, prod_name: str) -> list[dict]:
    """Fetch candidates from Pouët HTTP API (runs synchronously, call in thread pool).

    Calls the public api.pouet.net search endpoint directly. Uses the
    primary production name and fallback names derived from the filename
    stem to find candidates.
    """
    all_candidates: list[tuple[dict, float]] = []
    seen_ids: set[int] = set()

    def _add(meta: dict, score: float) -> None:
        pid = meta.get("pouet_id", 0)
        if pid and pid not in seen_ids:
            seen_ids.add(pid)
            all_candidates.append((meta, score))

    # Search primary name via HTTP API
    # NB: _search_pouet_api yields (score, meta) — unpacking it as (meta, score)
    # hands _add a float and raises on the next .get().
    for score, meta in _search_pouet_api(prod_name):
        _add(meta, score)

    # Search fallback names for more candidates.
    # Small inter-request delay to avoid rate-limiting on the Pouët API.
    fallbacks = _generate_fallback_names(stem)
    for fb in fallbacks:
        if fb == prod_name:
            continue
        time.sleep(0.1)
        for score, meta in _search_pouet_api(fb):
            _add(meta, score + 0.05)

    # Sort by score descending, then type priority
    all_candidates.sort(key=lambda x: (-x[1], _type_priority(x[0].get("type", ""))))
    return [{"meta": meta, "score": round(score, 3)} for meta, score in all_candidates]


def _fetch_pouet_by_id(pouet_id: int) -> dict | None:
    """Fetch a specific Pouët production by ID from the HTTP API."""
    url = f"{POUET_PROD_URL}{pouet_id}/"
    try:
        req = urllib.request.Request(
            url,
            headers={"User-Agent": "zmbv-encode-farm/1.0"},
        )
        with urllib.request.urlopen(req, timeout=POUET_API_TIMEOUT) as resp:
            prod = json_lib.loads(resp.read())
    except Exception:
        return None
    return _simplify_production(prod)


async def metadata_worker_loop(
    state: AppState, config: dict, worker_id: str
) -> None:
    """Worker that runs Pouët metadata lookups for pending files."""
    info = WorkerInfo(worker_id=worker_id, task_type="metadata")
    state.workers[worker_id] = info
    state.log_event(f"worker {worker_id}", "system", "started")

    while True:
        filename = await state.metadata_queue.get()
        info.current_job = filename
        info.started_at = time.time()

        job = state.jobs.get(filename)
        if job is None:
            job = Job(filename=filename)
            state.jobs[filename] = job

        if job.meta_state in ("confirmed", "failed"):
            info.current_job = None
            info.started_at = None
            continue

        job.meta_state = "searching"
        state.log_event(filename, "metadata", "searching")

        try:
            stem = Path(filename).stem
            prod_name = extract_production_name(filename)
            job.meta_production_name = prod_name

            candidates = await asyncio.to_thread(
                _fetch_pouet_candidates, stem, prod_name
            )
            job.meta_candidates = candidates

            if candidates:
                state.log_event(
                    filename, "metadata", "found_candidates",
                    error=f"{len(candidates)} candidates"
                )
            else:
                state.log_event(filename, "metadata", "no_candidates")

            job.meta_state = "needs_review"

        except Exception as exc:
            job.meta_state = "failed"
            state.log_event(
                filename, "metadata", "failed", error=str(exc)[:200]
            )
            log.error("metadata %s: ERROR: %s", filename, exc)

        info.current_job = None
        info.started_at = None


# ── Concat worker ────────────────────────────────────────────────────────

async def concat_worker_loop(
    state: AppState, config: dict, worker_id: str
) -> None:
    """Worker that encodes grouped files as one concatenated ZMBC.

    Gets a production name from the concat queue, reads source AVI files
    directly from the incoming directory (no MKV dependency), and runs:
      zmbc-encoder encode --from-video <avi1> <avi2> --loose-concat -o <output>
    """
    data_dir = config["data_dir"]
    data_dir_path = Path(data_dir)
    outputs_dir = data_dir_path / "outputs" / "lowres-stream"
    incoming_dir = Path(config.get("incoming_dir") or data_dir_path / "incoming")

    info = WorkerInfo(worker_id=worker_id, task_type="concat")
    state.workers[worker_id] = info
    state.log_event(f"worker {worker_id}", "system", "started")

    while True:
        prod_name = await state.concat_queue.get()

        # If the farm is not running, re-queue and wait
        if not config.get("farm_running", False):
            await state.concat_queue.put(prod_name)
            await asyncio.sleep(1)
            continue

        info.current_job = prod_name
        info.started_at = time.time()

        group = state.concat_groups.get(prod_name)
        if group is None or group.zmbc_state not in ("waiting", "queued"):
            info.current_job = None
            info.started_at = None
            continue

        group.zmbc_state = "running"
        group.zmbc_start_time = time.time()
        state.log_event(prod_name, "concat", "started")

        # Build list of source AVI input paths from incoming dir
        input_paths = []
        for m in group.member_files:
            avi_path = incoming_dir / m
            if avi_path.exists():
                input_paths.append(str(avi_path))

        if not input_paths:
            group.zmbc_state = "failed"
            group.zmbc_finish_time = time.time()
            state.log_event(prod_name, "concat", "failed",
                error=f"no AVI inputs found in {incoming_dir}")
            # Mark member jobs as failed so they don't stay stuck as "queued"
            for m in group.member_files:
                member_job = state.jobs.get(m)
                if member_job and member_job.zmbc_state != "completed":
                    member_job.zmbc_state = "failed"
                    member_job.zmbc_finish_time = group.zmbc_finish_time
            state.write_report_json(config["data_dir"])
            info.current_job = None
            info.started_at = None
            continue

        # Build safe output filename from production name
        safe_name = prod_name.replace(" ", "_").replace("/", "_").lower()
        output_path = outputs_dir / f"{safe_name}.zmbc"
        outputs_dir.mkdir(parents=True, exist_ok=True)

        # Build encoder command with audio codec from config
        audio_codec = config.get("concat_audio_codec", "opus")
        opus_bitrate = config.get("concat_opus_bitrate", 128)
        cmd = [_resolve_encoder_binary(), "encode"]
        for inp in input_paths:
            cmd.extend(["--from-video", inp])
        cmd.extend(["-o", str(output_path)])
        cmd.extend(["--audio-codec", audio_codec])
        if audio_codec == "opus":
            cmd.extend(["--opus-bitrate", str(opus_bitrate)])
        cmd.extend(["--loose-concat"])
        if config.get("multi_res", True):
            cmd.append("--multi-res")
        if config.get("force_integer_zoom", False):
            cmd.append("--force-integer-zoom")
        zstd_level = config.get("zstd_level", 19)
        if zstd_level != 19:
            cmd.extend(["--zstd-level", str(zstd_level)])

        log_file = data_dir_path / "logs" / f"{safe_name}.concat.log"
        log_file.parent.mkdir(parents=True, exist_ok=True)

        t0 = time.time()
        try:
            subprocess_env = os.environ.copy()
            subprocess_env["ZMBC_FARM_DATA_DIR"] = data_dir
            subprocess_env["ZMBC_FARM_MULTI_RES"] = str(config.get("multi_res", True)).lower()
            subprocess_env["ZMBC_FARM_FORCE_INTEGER_ZOOM"] = config.get("force_integer_zoom", "auto")
            subprocess_env["ZMBC_FARM_ZSTD_LEVEL"] = str(config.get("zstd_level", 19))
            subprocess_env["ZMBC_FARM_EXTRACT_THUMBNAILS"] = str(config.get("extract_thumbnails", True)).lower()
            subprocess_env["ZMBC_FARM_THUMB_INTERVAL"] = str(config.get("thumb_interval", 1))

            proc = await asyncio.create_subprocess_exec(
                *cmd,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
                env=subprocess_env,
            )
            stdout, stderr = await proc.communicate()
            t1 = time.time()
            rc = proc.returncode

            stdout_str = stdout.decode(errors="replace")
            stderr_str = stderr.decode(errors="replace")
            log_content = (
                f"Command: {' '.join(cmd)}\n"
                f"Start: {datetime.fromtimestamp(t0)}\n"
                f"End: {datetime.fromtimestamp(t1)}\n"
                f"Exit code: {rc}\n"
                f"Duration: {t1 - t0:.1f}s\n"
                f"--- stdout ---\n"
                f"{stdout_str}\n"
                f"--- stderr ---\n"
                f"{stderr_str}\n"
            )
            log_file.write_text(log_content)

            if rc == 0:
                group.zmbc_state = "completed"
                group.zmbc_output = str(output_path)
                group.zmbc_finish_time = t1
                state.log_event(prod_name, "concat", "completed", str(log_file))
                # Build structured metadata for the concat output
                concat_meta = dict(EMPTY_META)
                try:
                    if output_path.is_file():
                        concat_meta["output_size"] = output_path.stat().st_size
                except OSError:
                    pass
                concat_meta["encode_time_seconds"] = t1 - t0
                concat_meta["completed_at"] = datetime.fromtimestamp(t1).isoformat()
                # Use the first member's AVI metadata for width/height/fps.
                # Sum all member input sizes for the concat compression ratio.
                total_input = 0
                first_avi_meta = None
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job:
                        sz = member_job.mkv_meta.get("input_size")
                        if sz:
                            total_input += sz
                        if first_avi_meta is None and member_job.mkv_meta.get("width"):
                            first_avi_meta = member_job.mkv_meta
                if first_avi_meta:
                    for key in ("input_size", "width", "height", "frame_count", "fps", "video_codec", "audio_codec"):
                        val = first_avi_meta.get(key)
                        if val is not None and concat_meta.get(key) is None:
                            concat_meta[key] = val
                if total_input:
                    concat_meta["input_size"] = total_input
                if concat_meta.get("output_size") and total_input:
                    concat_meta["compression_ratio"] = round(concat_meta["output_size"] / total_input, 4)

                # Per-GOP sizes + thumbgrid AVIF for the report plot.
                # Guard with the shared in-flight set so the background
                # backfill loop doesn't duplicate this work.
                state.gop_backfill_inflight.add(str(output_path))
                try:
                    gop_data = await asyncio.to_thread(
                        _collect_gop_report_data, str(output_path)
                    )
                finally:
                    state.gop_backfill_inflight.discard(str(output_path))
                if gop_data:
                    concat_meta.update(gop_data)
                group.zmbc_meta = dict(concat_meta)

                # Mark all member jobs as completed with metadata so dashboard/report show
                # correct progress (individual ZMBC was skipped for them)
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job:
                        member_job.zmbc_state = "completed"
                        member_job.zmbc_finish_time = t1
                        member_job.zmbc_meta = dict(concat_meta)
            else:
                error_msg = (stderr_str.strip() or stdout_str.strip() or f"exit code {rc}")[:200]
                group.zmbc_state = "failed"
                group.zmbc_finish_time = t1
                state.log_event(prod_name, "concat", "failed", str(log_file), error_msg)
                # Mark all member jobs as failed (but don't overwrite an
                # already-completed individual encode)
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job and member_job.zmbc_state != "completed":
                        member_job.zmbc_state = "failed"
                        member_job.zmbc_finish_time = t1
        except Exception as exc:
            t1 = time.time()
            group.zmbc_state = "failed"
            group.zmbc_finish_time = t1
            log_file.write_text(
                f"Command: {' '.join(cmd)}\n"
                f"Exception: {exc}\n"
            )
            state.log_event(prod_name, "concat", "failed", str(log_file), str(exc)[:200])

        # Extract thumbnail for concat output (when enabled)
        if group.zmbc_state == "completed" and config.get("extract_thumbnails", True):
            # Use the first input AVI to extract a keyframe thumbnail
            first_input = input_paths[0] if input_paths else None
            if first_input:
                thumb_path = output_path.with_suffix(".thumb.avif")
                try:
                    proc = await asyncio.create_subprocess_exec(
                        "ffmpeg", "-y", "-i", first_input,
                        "-vf", "select=eq(pict_type\\,I)",
                        "-vframes", "1",
                        str(thumb_path),
                        stdout=asyncio.subprocess.DEVNULL,
                        stderr=asyncio.subprocess.DEVNULL,
                    )
                    await proc.wait()
                    if thumb_path.is_file():
                        log.info("thumbnail extracted → %s (%d bytes)",
                                 thumb_path, thumb_path.stat().st_size)
                except (OSError, FileNotFoundError):
                    pass

        # Write per-video .meta.json after concat completes
        # (catalog is updated inside write_report_json)
        if group.zmbc_state == "completed":
            state._write_video_metadata(str(output_path), prod_name, folder_name=prod_name)
            # Stamp Pouët const fields into the concat .zmbc META chunk.
            pouet_meta = state._lookup_pouet_meta(prod_name)
            if pouet_meta:
                await _stamp_zmbc_meta_chunk(str(output_path), pouet_meta)
            # Queue AV1 encode for the concat output (if enabled)
            if config.get("av1_enabled", True):
                safe_name = prod_name.replace(" ", "_").replace("/", "_").lower()
                if safe_name not in state.av1_queued:
                    state.av1_queue.put_nowait(safe_name + ".avi")
                    state.av1_queued.add(safe_name)
                    state.log_event(prod_name, "av1", "queued", error="concat output")

        state.write_report_json(config["data_dir"])
        info.current_job = None
        info.started_at = None


# ── MKV Concat Worker ────────────────────────────────────────────────────

def _escape_concat_path(path: str) -> str:
    """Escape file path for ffmpeg concat demuxer text file (-f concat).

    Escapes backslashes as '\\', single quotes as '\'', and strips newlines
    to prevent syntax errors and script/directive injection.
    """
    clean = path.replace("\r", "").replace("\n", "")
    escaped = clean.replace("\\", "\\\\").replace("'", "\\'")
    return f"file '{escaped}'"


async def mkv_concat_worker_loop(
    state: AppState, config: dict, worker_id: str
) -> None:
    """Worker that encodes grouped files as one concatenated MKV.

    Uses ffmpeg concat demuxer to join multiple AVI files into a single MKV.
    """
    data_dir = config["data_dir"]
    data_dir_path = Path(data_dir)
    outputs_dir = data_dir_path / "outputs" / "youtube-upload"
    incoming_dir = Path(config.get("incoming_dir") or data_dir_path / "incoming")
    info = WorkerInfo(worker_id=worker_id, task_type="mkv_concat")
    state.workers[worker_id] = info
    state.log_event(f"worker {worker_id}", "system", "started")

    while True:
        prod_name = await state.mkv_concat_queue.get()

        # If the farm is not running, re-queue and wait
        if not config.get("farm_running", False):
            await state.mkv_concat_queue.put(prod_name)
            await asyncio.sleep(1)
            continue

        info.current_job = prod_name
        info.started_at = time.time()

        group = state.concat_groups.get(prod_name)
        if group is None:
            info.current_job = None
            info.started_at = None
            continue

        # Only process if MKV concat is pending (not already completed)
        mkv_concat_done = getattr(group, "mkv_concat_state", "waiting") == "completed"
        if mkv_concat_done:
            info.current_job = None
            info.started_at = None
            continue

        # Track MKV concat state on the group
        if not hasattr(group, "mkv_concat_state"):
            group.mkv_concat_state = "waiting"
        if group.mkv_concat_state not in ("waiting", "queued"):
            info.current_job = None
            info.started_at = None
            continue

        group.mkv_concat_state = "running"
        group.mkv_concat_start_time = time.time()
        state.log_event(prod_name, "mkv_concat", "started")

        # Build list of source AVI input paths from incoming dir
        input_paths = []
        for m in group.member_files:
            avi_path = incoming_dir / m
            if avi_path.exists():
                input_paths.append(str(avi_path))

        if not input_paths:
            group.mkv_concat_state = "failed"
            group.mkv_concat_finish_time = time.time()
            state.log_event(prod_name, "mkv_concat", "failed",
                error=f"no AVI inputs found in {incoming_dir}")
            for m in group.member_files:
                member_job = state.jobs.get(m)
                if member_job:
                    member_job.mkv_concat_state = "failed"
                    member_job.mkv_concat_finish_time = group.mkv_concat_finish_time
            state.write_report_json(config["data_dir"])
            info.current_job = None
            info.started_at = None
            continue

        # Build safe output filename from production name
        safe_name = prod_name.replace(" ", "_").replace("/", "_").lower()
        output_path = outputs_dir / f"{safe_name}.mkv"
        outputs_dir.mkdir(parents=True, exist_ok=True)

        # Build concat file for ffmpeg
        concat_file = outputs_dir / f"{safe_name}.concat.txt"
        with open(concat_file, "w") as f:
            for inp in input_paths:
                f.write(f"{_escape_concat_path(inp)}\n")

        # Build ffmpeg concat command
        cmd = [
            "ffmpeg", "-y", "-v", "error",
            "-f", "concat", "-safe", "0", "-i", str(concat_file),
            "-c:v", "libx264", "-preset", "medium", "-crf", "18",
            "-c:a", "libopus", "-b:a", "128k",
            str(output_path),
        ]

        log_file = data_dir_path / "logs" / f"{safe_name}.mkv_concat.log"
        log_file.parent.mkdir(parents=True, exist_ok=True)

        t0 = time.time()
        try:
            subprocess_env = os.environ.copy()
            subprocess_env["ZMBC_FARM_DATA_DIR"] = data_dir
            subprocess_env["ZMBC_FARM_MULTI_RES"] = str(config.get("multi_res", True)).lower()
            subprocess_env["ZMBC_FARM_FORCE_INTEGER_ZOOM"] = config.get("force_integer_zoom", "auto")
            subprocess_env["ZMBC_FARM_ZSTD_LEVEL"] = str(config.get("zstd_level", 19))
            subprocess_env["ZMBC_FARM_EXTRACT_THUMBNAILS"] = str(config.get("extract_thumbnails", True)).lower()
            subprocess_env["ZMBC_FARM_THUMB_INTERVAL"] = str(config.get("thumb_interval", 1))

            proc = await asyncio.create_subprocess_exec(
                *cmd,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
                env=subprocess_env,
            )
            stdout, stderr = await proc.communicate()
            t1 = time.time()
            rc = proc.returncode

            stdout_str = stdout.decode(errors="replace")
            stderr_str = stderr.decode(errors="replace")
            log_content = (
                f"Command: {' '.join(cmd)}\n"
                f"Start: {datetime.fromtimestamp(t0)}\n"
                f"End: {datetime.fromtimestamp(t1)}\n"
                f"Exit code: {rc}\n"
                f"Duration: {t1 - t0:.1f}s\n"
                f"--- stdout ---\n"
                f"{stdout_str}\n"
                f"--- stderr ---\n"
                f"{stderr_str}\n"
            )
            log_file.write_text(log_content)

            if rc == 0:
                group.mkv_concat_state = "completed"
                group.mkv_concat_output = str(output_path)
                group.mkv_concat_finish_time = t1
                state.log_event(prod_name, "mkv_concat", "completed", str(log_file))

                # Build metadata for concat output
                concat_meta = dict(EMPTY_META)
                try:
                    if output_path.is_file():
                        concat_meta["output_size"] = output_path.stat().st_size
                except OSError:
                    pass
                concat_meta["encode_time_seconds"] = t1 - t0
                concat_meta["completed_at"] = datetime.fromtimestamp(t1).isoformat()

                # Use first member's AVI metadata
                total_input = 0
                first_avi_meta = None
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job:
                        sz = member_job.mkv_meta.get("input_size")
                        if sz:
                            total_input += sz
                        if first_avi_meta is None and member_job.mkv_meta.get("width"):
                            first_avi_meta = member_job.mkv_meta
                if first_avi_meta:
                    for key in ("input_size", "width", "height", "frame_count", "fps", "video_codec", "audio_codec"):
                        val = first_avi_meta.get(key)
                        if val is not None and concat_meta.get(key) is None:
                            concat_meta[key] = val
                if total_input:
                    concat_meta["input_size"] = total_input
                if concat_meta.get("output_size") and total_input:
                    concat_meta["compression_ratio"] = round(concat_meta["output_size"] / total_input, 4)

                group.mkv_concat_meta = dict(concat_meta)

                # Mark all member jobs as completed
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job:
                        member_job.mkv_concat_state = "completed"
                        member_job.mkv_concat_finish_time = t1
                        member_job.mkv_concat_meta = dict(concat_meta)
            else:
                error_msg = (stderr_str.strip() or stdout_str.strip() or f"exit code {rc}")[:200]
                group.mkv_concat_state = "failed"
                group.mkv_concat_finish_time = t1
                state.log_event(prod_name, "mkv_concat", "failed", str(log_file), error_msg)
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job:
                        member_job.mkv_concat_state = "failed"
                        member_job.mkv_concat_finish_time = t1
        except Exception as exc:
            t1 = time.time()
            group.mkv_concat_state = "failed"
            group.mkv_concat_finish_time = t1
            log_file.write_text(f"Command: {' '.join(cmd)}\nException: {exc}\n")
            state.log_event(prod_name, "mkv_concat", "failed", str(log_file), str(exc)[:200])

        # Clean up concat file
        try:
            concat_file.unlink()
        except OSError:
            pass

        # Extract thumbnail for concat output
        if group.mkv_concat_state == "completed" and config.get("extract_thumbnails", True):
            first_input = input_paths[0] if input_paths else None
            if first_input:
                thumb_path = output_path.with_suffix(".thumb.avif")
                try:
                    proc = await asyncio.create_subprocess_exec(
                        "ffmpeg", "-y", "-i", first_input,
                        "-vf", "select=eq(pict_type\\,I)",
                        "-vframes", "1",
                        str(thumb_path),
                        stdout=asyncio.subprocess.DEVNULL,
                        stderr=asyncio.subprocess.DEVNULL,
                    )
                    await proc.wait()
                    if thumb_path.is_file():
                        log.info("thumbnail extracted → %s (%d bytes)", thumb_path, thumb_path.stat().st_size)
                except (OSError, FileNotFoundError):
                    pass

        state.write_report_json(config["data_dir"])
        info.current_job = None
        info.started_at = None


# ── AV1 Concat Worker ──────────────────────────────────────────────────

async def av1_concat_worker_loop(
    state: AppState, config: dict, worker_id: str
) -> None:
    """Worker that encodes grouped files as one concatenated AV1 MKV.

    Uses ffmpeg to concatenate AVI inputs, then transcode to AV1+Opus.
    """
    data_dir = config["data_dir"]
    data_dir_path = Path(data_dir)
    outputs_dir = data_dir_path / "outputs" / "av1-stream"
    incoming_dir = Path(config.get("incoming_dir") or data_dir_path / "incoming")

    info = WorkerInfo(worker_id=worker_id, task_type="av1_concat")
    state.workers[worker_id] = info
    state.log_event(f"worker {worker_id}", "system", "started")

    while True:
        prod_name = await state.concat_queue.get()

        # If the farm is not running, re-queue and wait
        if not config.get("farm_running", False):
            await state.concat_queue.put(prod_name)
            await asyncio.sleep(1)
            continue

        info.current_job = prod_name
        info.started_at = time.time()

        group = state.concat_groups.get(prod_name)
        if group is None:
            info.current_job = None
            info.started_at = None
            continue

        # Only process if AV1 concat is pending
        av1_concat_done = getattr(group, "av1_concat_state", "waiting") == "completed"
        if av1_concat_done:
            info.current_job = None
            info.started_at = None
            continue

        if not hasattr(group, "av1_concat_state"):
            group.av1_concat_state = "waiting"
        if group.av1_concat_state not in ("waiting", "queued"):
            info.current_job = None
            info.started_at = None
            continue

        group.av1_concat_state = "running"
        group.av1_concat_start_time = time.time()
        state.log_event(prod_name, "av1_concat", "started")

        # Build list of source AVI input paths from incoming dir
        input_paths = []
        for m in group.member_files:
            avi_path = incoming_dir / m
            if avi_path.exists():
                input_paths.append(str(avi_path))

        if not input_paths:
            group.av1_concat_state = "failed"
            group.av1_concat_finish_time = time.time()
            state.log_event(prod_name, "av1_concat", "failed",
                error=f"no AVI inputs found in {incoming_dir}")
            for m in group.member_files:
                member_job = state.jobs.get(m)
                if member_job:
                    member_job.av1_concat_state = "failed"
                    member_job.av1_concat_finish_time = group.av1_concat_finish_time
            state.write_report_json(config["data_dir"])
            info.current_job = None
            info.started_at = None
            continue

        # Build safe output filename from production name
        safe_name = prod_name.replace(" ", "_").replace("/", "_").lower()
        output_path = outputs_dir / f"{safe_name}.av1.mkv"
        outputs_dir.mkdir(parents=True, exist_ok=True)

        # Build concat file for ffmpeg
        concat_file = outputs_dir / f"{safe_name}.concat.txt"
        with open(concat_file, "w") as f:
            for inp in input_paths:
                f.write(f"{_escape_concat_path(inp)}\n")

        # Build AV1 concat + transcode command
        # Use ffmpeg to concat + transcode to AV1+Opus in one pass
        encoder = config.get("av1_encoder", "libsvtav1")
        crf = config.get("av1_crf", 20)
        cpu_used = config.get("av1_cpu_used", 6)
        pix_fmt = config.get("av1_pix_fmt", "yuv420p10le")
        keyint = config.get("av1_keyint_seconds", 10)
        opus_bitrate = config.get("av1_opus_bitrate", "128k")

        cmd = [
            "ffmpeg", "-y", "-v", "error", "-stats",
            "-f", "concat", "-safe", "0", "-i", str(concat_file),
        ]

        # Video encoding
        if encoder == "libaom-av1":
            cmd.extend([
                "-c:v", "libaom-av1",
                "-crf", str(crf), "-b:v", "0",
                "-cpu-used", str(cpu_used),
                "-row-mt", "0", "-threads", "0", "-tiles", "2x1", "-lag-in-frames", "0",
                "-aom-params", "tune-content=screen",
            ])
        else:
            # libsvtav1 encodes 4:2:0 only; a configured 4:4:4/RGB format
            # would make ffmpeg reject the job, so downgrade it here (the
            # zmbv-to-av1.sh path does the same for single-file encodes).
            if pix_fmt not in ("yuv420p", "yuv420p10le"):
                pix_fmt = "yuv420p"
            cmd.extend([
                "-c:v", "libsvtav1",
                "-crf", str(crf),
                "-preset", str(config.get("av1_preset", 4)),
                "-svtav1-params", "scm=1:tune=0",
            ])

        cmd.extend([
            "-pix_fmt", pix_fmt,
            "-g", str(keyint * 30),  # rough keyframe interval
        ])

        # Audio encoding
        cmd.extend([
            "-c:a", "libopus", "-b:a", opus_bitrate,
            "-vbr", "on", "-compression_level", "10", "-application", "audio", "-ar", "48000",
        ])

        cmd.extend(["-f", "matroska", str(output_path)])

        log_file = data_dir_path / "logs" / f"{safe_name}.av1_concat.log"
        log_file.parent.mkdir(parents=True, exist_ok=True)

        t0 = time.time()
        try:
            subprocess_env = os.environ.copy()
            subprocess_env["ZMBC_FARM_DATA_DIR"] = data_dir
            subprocess_env["ZMBC_FARM_MULTI_RES"] = str(config.get("multi_res", True)).lower()
            subprocess_env["ZMBC_FARM_FORCE_INTEGER_ZOOM"] = config.get("force_integer_zoom", "auto")
            subprocess_env["ZMBC_FARM_ZSTD_LEVEL"] = str(config.get("zstd_level", 19))
            subprocess_env["ZMBC_FARM_EXTRACT_THUMBNAILS"] = str(config.get("extract_thumbnails", True)).lower()
            subprocess_env["ZMBC_FARM_THUMB_INTERVAL"] = str(config.get("thumb_interval", 1))
            # Pass AV1 env vars
            subprocess_env["AV1_ENCODER"] = encoder
            subprocess_env["AV1_CRF"] = str(crf)
            subprocess_env["AV1_CPU_USED"] = str(cpu_used)
            subprocess_env["AV1_PIX_FMT"] = pix_fmt
            subprocess_env["AV1_KEYINT_SECONDS"] = str(keyint)
            subprocess_env["OPUS_BITRATE"] = opus_bitrate
            subprocess_env["AV1_HALF_RES"] = "1" if config.get("av1_half_res", False) else "0"
            subprocess_env["AV1_FORCE_INTEGER_ZOOM"] = config.get("av1_force_integer_zoom", "auto")

            proc = await asyncio.create_subprocess_exec(
                *cmd,
                stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE,
                env=subprocess_env,
            )
            stdout, stderr = await proc.communicate()
            t1 = time.time()
            rc = proc.returncode

            stdout_str = stdout.decode(errors="replace")
            stderr_str = stderr.decode(errors="replace")
            log_content = (
                f"Command: {' '.join(cmd)}\n"
                f"Start: {datetime.fromtimestamp(t0)}\n"
                f"End: {datetime.fromtimestamp(t1)}\n"
                f"Exit code: {rc}\n"
                f"Duration: {t1 - t0:.1f}s\n"
                f"--- stdout ---\n"
                f"{stdout_str}\n"
                f"--- stderr ---\n"
                f"{stderr_str}\n"
            )
            log_file.write_text(log_content)

            if rc == 0:
                group.av1_concat_state = "completed"
                group.av1_concat_output = str(output_path)
                group.av1_concat_finish_time = t1
                state.log_event(prod_name, "av1_concat", "completed", str(log_file))

                # Build metadata for concat output
                concat_meta = dict(EMPTY_META)
                try:
                    if output_path.is_file():
                        concat_meta["output_size"] = output_path.stat().st_size
                except OSError:
                    pass
                concat_meta["encode_time_seconds"] = t1 - t0
                concat_meta["completed_at"] = datetime.fromtimestamp(t1).isoformat()

                # Use first member's AVI metadata
                total_input = 0
                first_avi_meta = None
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job:
                        sz = member_job.mkv_meta.get("input_size")
                        if sz:
                            total_input += sz
                        if first_avi_meta is None and member_job.mkv_meta.get("width"):
                            first_avi_meta = member_job.mkv_meta
                if first_avi_meta:
                    for key in ("input_size", "width", "height", "frame_count", "fps", "video_codec", "audio_codec"):
                        val = first_avi_meta.get(key)
                        if val is not None and concat_meta.get(key) is None:
                            concat_meta[key] = val
                if total_input:
                    concat_meta["input_size"] = total_input
                if concat_meta.get("output_size") and total_input:
                    concat_meta["compression_ratio"] = round(concat_meta["output_size"] / total_input, 4)

                group.av1_concat_meta = dict(concat_meta)

                # Mark all member jobs as completed
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job:
                        member_job.av1_concat_state = "completed"
                        member_job.av1_concat_finish_time = t1
                        member_job.av1_concat_meta = dict(concat_meta)
            else:
                error_msg = (stderr_str.strip() or stdout_str.strip() or f"exit code {rc}")[:200]
                group.av1_concat_state = "failed"
                group.av1_concat_finish_time = t1
                state.log_event(prod_name, "av1_concat", "failed", str(log_file), error_msg)
                for m in group.member_files:
                    member_job = state.jobs.get(m)
                    if member_job:
                        member_job.av1_concat_state = "failed"
                        member_job.av1_concat_finish_time = t1
        except Exception as exc:
            t1 = time.time()
            group.av1_concat_state = "failed"
            group.av1_concat_finish_time = t1
            log_file.write_text(f"Command: {' '.join(cmd)}\nException: {exc}\n")
            state.log_event(prod_name, "av1_concat", "failed", str(log_file), str(exc)[:200])

        # Clean up concat file
        try:
            concat_file.unlink()
        except OSError:
            pass

        # Extract thumbnail for concat output
        if group.av1_concat_state == "completed" and config.get("extract_thumbnails", True):
            first_input = input_paths[0] if input_paths else None
            if first_input:
                thumb_path = output_path.with_suffix(".thumb.avif")
                try:
                    proc = await asyncio.create_subprocess_exec(
                        "ffmpeg", "-y", "-i", first_input,
                        "-vf", "select=eq(pict_type\\,I)",
                        "-vframes", "1",
                        str(thumb_path),
                        stdout=asyncio.subprocess.DEVNULL,
                        stderr=asyncio.subprocess.DEVNULL,
                    )
                    await proc.wait()
                    if thumb_path.is_file():
                        log.info("thumbnail extracted → %s (%d bytes)", thumb_path, thumb_path.stat().st_size)
                except (OSError, FileNotFoundError):
                    pass

        state.write_report_json(config["data_dir"])
        info.current_job = None
        info.started_at = None


# ── Template rendering ───────────────────────────────────────────────────

TEMPLATES_DIR = Path(__file__).parent / "templates"
jinja_env = jinja2.Environment(
    loader=jinja2.FileSystemLoader(str(TEMPLATES_DIR)),
    autoescape=jinja2.select_autoescape(),
)


def render_template(name: str, **context: t.Any) -> HTMLResponse:
    template = jinja_env.get_template(name)
    html = template.render(**context)
    return HTMLResponse(content=html)


def _safe_redirect_url(referer: str, allowed_paths: tuple[str, ...], default: str = "/") -> str:
    """Validate referer header to prevent open redirects.

    Rejects URLs with a scheme or network location (e.g. `https://evil.com` or `//evil.com`)
    and enforces that the path matches one of the expected allowed paths.
    """
    if not referer:
        return default
    parsed = urlparse(referer)
    # Reject absolute URLs (scheme present) or protocol-relative URLs (netloc present)
    if parsed.scheme or parsed.netloc:
        return default
    if parsed.path in allowed_paths:
        return parsed.path
    return default


# ── Routes ───────────────────────────────────────────────────────────────

def create_app(state: AppState, config: dict) -> FastAPI:
    app = FastAPI(title="ZMBC Farm Dashboard")

    # CORS: allow the web player (any origin) to fetch manifest + .zmbc files.
    # No credentials: `allow_origins=["*"]` + `allow_credentials=True` is a
    # combination browsers reject outright (and the dashboard is bound to
    # 127.0.0.1 anyway — see the README trust boundary).
    app.add_middleware(
        CORSMiddleware,
        allow_origins=["*"],
        allow_methods=["*"],
        allow_headers=["*"],
    )

    # ── Health / liveness ─────────────────────────────────────────────
    # The farm must be observable like the presign relay
    # (GET /health). Liveness is `status: ok`; the payload also carries
    # a cheap job/worker summary so a monitor can distinguish "up but
    # idle" from "stalled" (queued jobs with no active workers).
    @app.get("/health")
    async def health():
        summary = state.get_summary()
        active_workers = sum(
            1 for w in state.workers.values() if w.current_job is not None
        )
        return {
            "status": "ok",
            "service": "zmbc-encode-farm",
            "jobs": summary,
            "active_workers": active_workers,
            "total_workers": len(state.workers),
        }

    # ── Static file serving for encoded outputs ───────────────────────
    data_dir_path = Path(config["data_dir"])
    zmbc_outputs_dir = data_dir_path / "outputs" / "lowres-stream"
    youtube_outputs_dir = data_dir_path / "outputs" / "youtube-upload"
    av1_outputs_dir = data_dir_path / "outputs" / "av1-stream"
    if zmbc_outputs_dir.exists():
        app.mount("/lowres-stream", StaticFiles(directory=str(zmbc_outputs_dir)), name="lowres-stream")
    if youtube_outputs_dir.exists():
        app.mount("/youtube-upload", StaticFiles(directory=str(youtube_outputs_dir)), name="youtube-upload")
    if av1_outputs_dir.exists():
        app.mount("/av1-stream", StaticFiles(directory=str(av1_outputs_dir)), name="av1-stream")

    # ── Web player static files ───────────────────────────────────────
    web_player_dist = Path(__file__).parent.parent / "zmbc-web-platform" / "dist"
    if web_player_dist.exists():
        app.mount("/player", StaticFiles(directory=str(web_player_dist), html=True), name="web-player")

    @app.get("/", response_class=HTMLResponse)
    async def dashboard(request: Request):
        summary = state.get_summary()
        progress = state.get_pipeline_progress()
        eta_s = state.get_eta_seconds()

        # Metadata review stats
        pending_meta = sum(
            1 for j in state.jobs.values()
            if j.meta_state in ("needs_review", "searching", "pending")
        )
        failed_meta = sum(
            1 for j in state.jobs.values() if j.meta_state == "failed"
        )

        eta_str: Optional[str] = None
        if eta_s is not None:
            h = int(eta_s // 3600)
            m = int((eta_s % 3600) // 60)
            eta_str = f"{h}h {m}m"
        elif progress["total"] > 0:
            any_pending = progress["mkv_done"] + progress["zmbc_done"] + progress["av1_done"] < progress["total"] * 3
            eta_str = "Calculating..." if any_pending else "Done"
        else:
            eta_str = "---"

        active_workers = [w for w in state.workers.values() if w.current_job is not None]
        recent = list(state.events)[:20]
        concat_summary = state.get_concat_summary()

        # Per-task progress: each job's MKV, ZMBC and AV1 state with timing
        per_task = []
        for job in sorted(state.jobs.values(), key=lambda x: x.filename):
            now = time.time()
            mkv_elapsed = None
            zmbc_elapsed = None
            av1_elapsed = None
            if job.mkv_state == "running" and job.mkv_start_time:
                mkv_elapsed = now - job.mkv_start_time
            elif job.mkv_state == "completed" and job.mkv_start_time and job.mkv_finish_time:
                mkv_elapsed = job.mkv_finish_time - job.mkv_start_time
            if job.zmbc_state == "running" and job.zmbc_start_time:
                zmbc_elapsed = now - job.zmbc_start_time
            elif job.zmbc_state == "completed" and job.zmbc_start_time and job.zmbc_finish_time:
                zmbc_elapsed = job.zmbc_finish_time - job.zmbc_start_time
            if job.av1_state == "running" and job.av1_start_time:
                av1_elapsed = now - job.av1_start_time
            elif job.av1_state == "completed" and job.av1_start_time and job.av1_finish_time:
                av1_elapsed = job.av1_finish_time - job.av1_start_time

            per_task.append({
                "filename": job.filename,
                "meta_state": job.meta_state,
                "meta_production_name": job.meta_production_name or "",
                "mkv_state": job.mkv_state,
                "mkv_elapsed": mkv_elapsed,
                "zmbc_state": job.zmbc_state,
                "zmbc_elapsed": zmbc_elapsed,
                "av1_state": job.av1_state,
                "av1_elapsed": av1_elapsed,
            })

        return render_template("index.html",
            request=request,
            summary=summary,
            progress=progress,
            eta=eta_str,
            workers=active_workers,
            recent=recent,
            pending_meta=pending_meta,
            failed_meta=failed_meta,
            concat=concat_summary,
            per_task=per_task,
            mkv_enabled=config.get("mkv_enabled", True),
            zmbc_enabled=config.get("zmbc_enabled", True),
            av1_enabled=config.get("av1_enabled", True),
            farm_running=config.get("farm_running", False),
        )

    @app.get("/report", response_class=HTMLResponse)
    async def report_page(request: Request):
        report = state.build_report(data_dir=config["data_dir"])
        return render_template("report.html", request=request, report=report)

    @app.get("/api/report")
    async def api_report():
        # for_api=True drops the embedded base64 thumbgrids (hundreds of KB
        # each) — the HTML report page is where the hovers live.
        return JSONResponse(state.build_report(data_dir=config["data_dir"], for_api=True))

    @app.get("/failed", response_class=HTMLResponse)
    async def failed_page(request: Request):
        event_errors: dict[tuple[str, str], str] = {}
        for ev in state.events:
            if ev.status == "failed" and ev.error:
                key = (ev.filename, ev.stage)
                if key not in event_errors:
                    event_errors[key] = ev.error

        items = []
        for job in state.jobs.values():
            if job.mkv_state == "failed":
                items.append({
                    "filename": job.filename,
                    "stage": "mkv",
                    "timestamp": datetime.fromtimestamp(job.mkv_finish_time or 0).strftime("%Y-%m-%d %H:%M:%S"),
                    "error": event_errors.get((job.filename, "mkv"), "Unknown error"),
                    "log_path": f"/logs/{job.filename}",
                })
            if job.zmbc_state == "failed":
                items.append({
                    "filename": job.filename,
                    "stage": "zmbc",
                    "timestamp": datetime.fromtimestamp(job.zmbc_finish_time or 0).strftime("%Y-%m-%d %H:%M:%S"),
                    "error": event_errors.get((job.filename, "zmbc"), "Unknown error"),
                    "log_path": f"/logs/{job.filename}",
                })
        items.sort(key=lambda x: x["timestamp"], reverse=True)
        return render_template("failed.html", request=request, failed=items)

    @app.get("/logs/{filename:path}", response_class=HTMLResponse)
    async def log_viewer(request: Request, filename: str):
        parts = []
        try:
            candidates = [(stage, log_path(config["data_dir"], filename, stage))
                          for stage in ("mkv", "zmbc")]
        except ValueError:
            # Traversal attempt — refuse loudly rather than read outside
            # the logs directory.
            raise HTTPException(status_code=400, detail="invalid log filename")
        for stage, p in candidates:
            if p.exists():
                parts.append(f"===== {stage.upper()} LOG =====\n\n{p.read_text()}")
        content = "\n\n".join(parts) if parts else "No log files found."
        return render_template("logs.html", request=request, filename=filename, log_content=content)

    @app.post("/api/metadata/retry")
    async def retry_metadata(request: Request):
        """Reset a failed metadata lookup back to pending for retry."""
        form = await request.form()
        filename = form.get("filename", "")
        referer = request.headers.get("referer", "/")

        if not filename:
            return HTMLResponse("Missing filename", status_code=400)

        job = state.jobs.get(filename)
        if job is None:
            return HTMLResponse(f"Unknown file: {html.escape(filename)}", status_code=404)

        if job.meta_state != "failed":
            return HTMLResponse(
                f"File {html.escape(filename)} is not in failed state", status_code=400
            )

        # Reset to pending and clear the queued flag so scanner re-queues it
        job.meta_state = "pending"
        job.meta_production_name = ""
        job.meta_candidates = []
        state.metadata_queued.discard(filename)
        state.log_event(filename, "metadata", "retry")

        redirect_to = _safe_redirect_url(referer, ("/",), default="/")
        return RedirectResponse(url=redirect_to, status_code=303)

    @app.post("/api/av1/retry")
    async def retry_av1(request: Request):
        """Reset a failed AV1 encode back to queued for retry."""
        form = await request.form()
        filename = form.get("filename", "")
        referer = request.headers.get("referer", "/")

        if not filename:
            return HTMLResponse("Missing filename", status_code=400)

        job = state.jobs.get(filename)
        if job is None:
            return HTMLResponse(f"Unknown file: {html.escape(filename)}", status_code=404)

        if job.av1_state != "failed":
            return HTMLResponse(
                f"File {html.escape(filename)} is not in failed state", status_code=400
            )

        job.av1_state = "queued"
        state.av1_queued.discard(filename)
        state.log_event(filename, "av1", "retry")

        redirect_to = _safe_redirect_url(referer, ("/", "/failed"), default="/")
        return RedirectResponse(url=redirect_to, status_code=303)

    @app.post("/api/av1/retry-all")
    async def retry_all_av1(request: Request):
        """Reset all failed AV1 encodes back to queued for retry."""
        count = 0
        for job in state.jobs.values():
            if job.av1_state == "failed":
                job.av1_state = "queued"
                state.av1_queued.discard(job.filename)
                state.log_event(job.filename, "av1", "retry")
                count += 1
        state.log_event("av1", "system", "retry_all", error=f"reset {count} failed jobs")
        return JSONResponse({"status": "ok", "reset_count": count})

    @app.post("/api/metadata/confirm")
    async def confirm_metadata(request: Request):
        """Handle metadata confirmation: select candidate, skip, or enter pouet_id.

        Form fields:
          filename (required)
          action: "select" | "skip" | "pouet_id"
          candidate_index: int (for action="select")
          pouet_id: int (for action="pouet_id")
        """
        form = await request.form()
        filename = form.get("filename", "")
        action = form.get("action", "")
        referer = request.headers.get("referer", "/")

        if not filename:
            return HTMLResponse("Missing filename", status_code=400)

        job = state.jobs.get(filename)
        if job is None:
            return HTMLResponse(f"Unknown file: {html.escape(filename)}", status_code=404)

        if action == "select":
            idx_str = form.get("candidate_index", "")
            try:
                idx = int(idx_str)
                if 0 <= idx < len(job.meta_candidates):
                    selected = job.meta_candidates[idx]
                    job.meta_confirmed = selected["meta"]
                    job.meta_state = "confirmed"
                    state.log_event(
                        filename, "metadata", "confirmed",
                        error=f"selected: {selected['meta'].get('title', '?')}"
                    )
                else:
                    return HTMLResponse("Invalid candidate index", status_code=400)
            except (ValueError, TypeError):
                return HTMLResponse("Invalid candidate_index", status_code=400)

        elif action == "pouet_id":
            pid_str = form.get("pouet_id", "")
            try:
                pid = int(pid_str)
                meta = await asyncio.to_thread(_fetch_pouet_by_id, pid)
                if meta:
                    job.meta_confirmed = meta
                    job.meta_state = "confirmed"
                    job.meta_production_name = meta.get("title", "")
                    state.log_event(
                        filename, "metadata", "confirmed",
                        error=f"custom pouet_id {pid}: {meta.get('title', '?')}"
                    )
                else:
                    return HTMLResponse(
                        f"Pouët ID {pid} not found", status_code=404
                    )
            except (ValueError, TypeError):
                return HTMLResponse("Invalid pouet_id", status_code=400)

        elif action == "skip":
            job.meta_confirmed = {"_no_match": True}
            job.meta_state = "confirmed"
            state.log_event(filename, "metadata", "confirmed", error="skipped")

        else:
            return HTMLResponse(f"Unknown action: {html.escape(action)}", status_code=400)

        # If the confirmed file belongs to a concat group, propagate
        # the confirmed metadata to all other group members immediately.
        for g in state.concat_groups.values():
            if filename in g.member_files:
                cnt = state.propagate_metadata_to_group(
                    g.production_name,
                    job.meta_confirmed or {},
                    job.meta_production_name or "",
                )
                if cnt:
                    state.log_event(f"group {g.production_name}", "metadata", "propagated",
                        error=f"confirmed {filename}, synced {cnt} members")
                break

        # Redirect back to referring page (or home)
        redirect_to = _safe_redirect_url(referer, ("/",), default="/")
        return RedirectResponse(url=redirect_to, status_code=303)

    @app.post("/api/jobs/remove")
    async def remove_job(request: Request):
        """Remove a job from the queue and optionally delete its source file."""
        form = await request.form()
        filename = form.get("filename", "")
        referer = request.headers.get("referer", "/")

        if not filename:
            return HTMLResponse("Missing filename", status_code=400)

        # Log before removal
        state.log_event(filename, "system", "removed")

        # Also delete the source file so scanner doesn't re-discover it.
        # Enforce path containment to prevent arbitrary file deletion via path traversal.
        incoming_dir = Path(
            config.get("incoming_dir") or Path(config["data_dir"]) / "incoming"
        ).resolve()
        try:
            src = (incoming_dir / filename).resolve()
            if src.is_relative_to(incoming_dir) and src.is_file():
                src.unlink()
        except (OSError, ValueError):
            pass  # non-fatal

        # Clean up queued flags
        state.metadata_queued.discard(filename)
        state.mkv_queued.discard(filename)
        state.zmbc_queued.discard(filename)

        # Remove from job list
        state.jobs.pop(filename, None)

        redirect_to = _safe_redirect_url(referer, ("/", "/failed"), default="/")
        return RedirectResponse(url=redirect_to, status_code=303)

    @app.get("/api/status")
    async def api_status():
        return state.get_summary()

    @app.get("/api/jobs")
    async def api_jobs():
        return {
            "jobs": [
                {
                    "file": j.filename,
                    "mkv": j.mkv_state,
                    "zmbc": j.zmbc_state,
                    "meta": j.meta_state,
                    "meta_prod": j.meta_production_name,
                }
                for j in sorted(state.jobs.values(), key=lambda x: x.filename)
            ],
        }

    @app.get("/video/{filename:path}", response_class=HTMLResponse)
    async def video_info(request: Request, filename: str):
        """Page showing detailed info, metadata and settings for a single file."""
        job = state.jobs.get(filename)
        if job is None:
            return HTMLResponse(f"Unknown file: {html.escape(filename)}", status_code=404)

        meta = job.mixdown_meta()

        # Build encoding settings summary
        settings = {
            "multi_res": config.get("multi_res", True),
            "force_integer_zoom": config.get("force_integer_zoom", "auto"),
            "zstd_level": config.get("zstd_level", 19),
            "audio_codec": config.get("concat_audio_codec", "opus"),
            "opus_bitrate": config.get("concat_opus_bitrate", 128),
            "mkv_enabled": config.get("mkv_enabled", True),
            "zmbc_enabled": config.get("zmbc_enabled", True),
        }

        # Check if this file was consumed by a concat group
        concat_group = None
        for g in state.concat_groups.values():
            if filename in g.member_files:
                concat_group = {
                    "production_name": g.production_name,
                    "zmbc_state": g.zmbc_state,
                    "zmbc_output": g.zmbc_output,
                    "member_count": len(g.member_files),
                }
                break

        return render_template("video.html",
            request=request,
            filename=filename,
            job=job,
            meta=meta,
            settings=settings,
            concat_group=concat_group,
            datetime=datetime,
        )

    @app.get("/api/jobs/{filename:path}")
    async def api_job_detail(filename: str):
        """JSON detail for a single job."""
        job = state.jobs.get(filename)
        if job is None:
            return JSONResponse({"error": "not found"}, status_code=404)

        meta = job.mixdown_meta()

        # Try to parse zoom info from log files
        zoom_info = {}
        for stage in ("mkv", "zmbc"):
            try:
                p = log_path(config["data_dir"], filename, stage)
            except ValueError:
                continue
            if p.exists():
                text = p.read_text()
                for line in text.split("\n"):
                    if "[zoom" in line.lower():
                        zoom_info[stage] = line.strip()
                    if "native" in line.lower() and "res" in line.lower():
                        zoom_info[stage] = line.strip()

        return JSONResponse({
            "filename": filename,
            "meta": meta,
            "mkv_state": job.mkv_state,
            "zmbc_state": job.zmbc_state,
            "meta_state": job.meta_state,
            "meta_production_name": job.meta_production_name or None,
            "meta_confirmed": job.meta_confirmed,
            "meta_candidates": job.meta_candidates,
            "mkv_meta": job.mkv_meta,
            "zmbc_meta": job.zmbc_meta,
            "zoom_info": zoom_info,
        })

    @app.get("/settings", response_class=HTMLResponse)
    async def settings_page(request: Request):
        """Page to view and update farm configuration."""
        return render_template("settings.html",
            request=request,
            config=config,
            workers_running=bool(state.workers),
        )

    @app.post("/settings", response_class=HTMLResponse)
    async def settings_update(request: Request):
        """Update farm configuration from form submission."""
        form = await request.form()
        msg = "Settings saved."

        # Audio codec
        audio_codec = form.get("concat_audio_codec", "")
        if audio_codec in ("opus", "flac", "pcm", "none"):
            config["concat_audio_codec"] = audio_codec
        opus_bitrate_str = form.get("concat_opus_bitrate", "")
        if opus_bitrate_str:
            try:
                config["concat_opus_bitrate"] = max(32, min(512, int(opus_bitrate_str)))
            except (ValueError, TypeError):
                pass

        # Zstd level
        zstd_str = form.get("zstd_level", "")
        if zstd_str:
            try:
                val = int(zstd_str)
                config["zstd_level"] = max(1, min(19, val))
            except (ValueError, TypeError):
                pass

        # Pipeline toggles
        config["mkv_enabled"] = form.get("mkv_enabled") == "on"
        config["zmbc_enabled"] = form.get("zmbc_enabled") == "on"
        config["av1_enabled"] = form.get("av1_enabled") == "on"
        config["multi_res"] = form.get("multi_res") == "on"
        fiz = form.get("force_integer_zoom", "")
        if fiz in ("auto", "1", "0"):
            config["force_integer_zoom"] = fiz
        config["extract_thumbnails"] = form.get("extract_thumbnails") == "on"
        thumb_interval_str = form.get("thumb_interval", "")
        if thumb_interval_str:
            try:
                val = float(thumb_interval_str)
                config["thumb_interval"] = max(0.5, min(10.0, val))
            except (ValueError, TypeError):
                pass

        # Worker counts
        for key in ("mkv_workers", "zmbc_workers", "av1_workers", "mkv_concat_workers", "av1_concat_workers"):
            val = form.get(key, "")
            if val:
                try:
                    config[key] = max(0, min(16, int(val)))
                except (ValueError, TypeError):
                    pass

        # AV1 encoding options
        av1_encoder = form.get("av1_encoder", "")
        if av1_encoder in ("libaom-av1", "libsvtav1"):
            config["av1_encoder"] = av1_encoder
        av1_crf_str = form.get("av1_crf", "")
        if av1_crf_str:
            try:
                val = int(av1_crf_str)
                config["av1_crf"] = max(0, min(63, val))
            except (ValueError, TypeError):
                pass
        av1_cpu_used_str = form.get("av1_cpu_used", "")
        if av1_cpu_used_str:
            try:
                val = int(av1_cpu_used_str)
                config["av1_cpu_used"] = max(0, min(8, val))
            except (ValueError, TypeError):
                pass
        av1_pix_fmt = form.get("av1_pix_fmt", "")
        if av1_pix_fmt in ("yuv444p", "yuv420p", "gbrp", "gbrp10le", "yuv420p10le"):
            config["av1_pix_fmt"] = av1_pix_fmt
        av1_keyint_str = form.get("av1_keyint_seconds", "")
        if av1_keyint_str:
            try:
                val = int(av1_keyint_str)
                config["av1_keyint_seconds"] = max(1, min(300, val))
            except (ValueError, TypeError):
                pass
        av1_opus_bitrate = form.get("av1_opus_bitrate", "")
        if av1_opus_bitrate:
            config["av1_opus_bitrate"] = av1_opus_bitrate
        config["av1_half_res"] = form.get("av1_half_res") == "on"
        av1_fiz = form.get("av1_force_integer_zoom", "")
        if av1_fiz in ("auto", "1", "0"):
            config["av1_force_integer_zoom"] = av1_fiz

        # Skip existing files
        config["skip_existing"] = form.get("skip_existing") == "on"

        # Save to YAML file
        try:
            save_config(config)
        except OSError as exc:
            return render_template("settings.html",
                request=request,
                config=config,
                workers_running=bool(state.workers),
                error=f"Failed to write config: {exc}",
            )

        # Auto-scale workers based on new config
        # Spawns additional workers if counts increased — doesn't kill existing ones.
        spawned = _auto_scale_workers(state, config)
        if spawned:
            msg += f" Started {spawned} new worker(s)."

        state.log_event("settings", "system", "updated",
            error=f"zstd_level={config['zstd_level']}, audio={config.get('concat_audio_codec','opus')}, mkv={config['mkv_enabled']}, zmbc={config['zmbc_enabled']}, av1={config['av1_enabled']}, skip_existing={config.get('skip_existing', True)}")

        return render_template("settings.html",
            request=request,
            config=config,
            workers_running=bool(state.workers),
            message=msg,
        )

    @app.post("/api/restart")
    async def restart_workers(request: Request):
        """Cancel and recreate all worker loops with current config.
        Pipeline toggles (mkv_enabled, zmbc_enabled) take effect immediately.
        """
        referer = request.headers.get("referer", "/settings")

        # Cancel all existing worker tasks (exclude scanner + concat if they
        # should keep running — we restart all task-type workers)
        cancelled = 0
        for name, task in list(state.worker_tasks.items()):
            if not task.done():
                task.cancel()
                cancelled += 1
        state.worker_tasks.clear()

        # Clear queues to prevent stale jobs from being picked up
        for q in (state.mkv_queue, state.zmbc_queue, state.av1_queue,
                  state.metadata_queue, state.concat_queue, state.mkv_concat_queue, state.av1_concat_queue):
            while not q.empty():
                try:
                    q.get_nowait()
                except asyncio.QueueEmpty:
                    break

        # Reset queued flags so scanner re-queues them
        state.mkv_queued.clear()
        state.zmbc_queued.clear()
        state.av1_queued.clear()
        state.metadata_queued.clear()
        state.concat_queued.clear()
        state.mkv_concat_queued.clear()
        state.av1_concat_queued.clear()

        # Recreate worker tasks with current config
        new_workers = 0
        if config.get("mkv_enabled", True):
            for i in range(config["mkv_workers"]):
                wid = f"MKV-{i + 1}"
                t = asyncio.create_task(worker_loop(state, config, wid, "mkv"))
                state.worker_tasks[wid] = t
                new_workers += 1
        if config.get("zmbc_enabled", True):
            for i in range(config["zmbc_workers"]):
                wid = f"ZMBC-{i + 1}"
                t = asyncio.create_task(worker_loop(state, config, wid, "zmbc"))
                state.worker_tasks[wid] = t
                new_workers += 1
        if config.get("av1_enabled", True):
            for i in range(config["av1_workers"]):
                wid = f"AV1-{i + 1}"
                t = asyncio.create_task(worker_loop(state, config, wid, "av1"))
                state.worker_tasks[wid] = t
                new_workers += 1
        for i in range(config["metadata_workers"]):
            wid = f"META-{i + 1}"
            t = asyncio.create_task(metadata_worker_loop(state, config, wid))
            state.worker_tasks[wid] = t
            new_workers += 1
        for i in range(config.get("concat_workers", 1)):
            wid = f"CONCAT-{i + 1}"
            t = asyncio.create_task(concat_worker_loop(state, config, wid))
            state.worker_tasks[wid] = t
            new_workers += 1
        for i in range(config.get("mkv_concat_workers", 1)):
            wid = f"MKVCONCAT-{i + 1}"
            t = asyncio.create_task(mkv_concat_worker_loop(state, config, wid))
            state.worker_tasks[wid] = t
            new_workers += 1
        for i in range(config.get("av1_concat_workers", 1)):
            wid = f"AV1CONCAT-{i + 1}"
            t = asyncio.create_task(av1_concat_worker_loop(state, config, wid))
            state.worker_tasks[wid] = t
            new_workers += 1

        state.log_event("api", "system", "restarted",
            error=f"cancelled {cancelled}, started {new_workers} workers")

        redirect_to = _safe_redirect_url(referer, ("/", "/settings"), default="/settings")
        return RedirectResponse(url=redirect_to, status_code=303)

    @app.post("/api/farm/start")
    async def start_farm(request: Request):
        """Start the farm (enable job processing)."""
        config["farm_running"] = True
        state.log_event("api", "system", "farm_started")
        return JSONResponse({"status": "ok", "farm_running": True})

    @app.post("/api/farm/stop")
    async def stop_farm(request: Request):
        """Stop the farm (disable job processing; running jobs finish)."""
        config["farm_running"] = False
        state.log_event("api", "system", "farm_stopped")
        return JSONResponse({"status": "ok", "farm_running": False})

    @app.get("/api/farm/status")
    async def farm_status():
        """Get current farm running status."""
        return JSONResponse({"farm_running": config.get("farm_running", False)})

    @app.get("/api/workers")
    async def api_workers():
        return {
            "workers": [
                {"id": w.worker_id, "type": w.task_type, "current_job": w.current_job, "started_at": w.started_at}
                for w in sorted(state.workers.values(), key=lambda x: x.worker_id)
            ],
        }

    # ── Web player manifest ───────────────────────────────────────────

    @app.get("/manifest.json")
    async def web_player_manifest():
        """Generate a web-player-compatible manifest.json listing all
        available .zmbc outputs from the farm's lowres-stream directory.

        Compatible with zmbc-web-platform's Manifest schema (version 1).
        Each entry includes video metadata extracted via zmbc-encoder info.
        """
        data_dir_path = Path(config["data_dir"])
        outputs_dir = data_dir_path / "outputs" / "lowres-stream"
        youtube_dir = data_dir_path / "outputs" / "youtube-upload"

        if not outputs_dir.exists():
            return JSONResponse({
                "version": 1,
                "description": "No encoded videos available yet.",
                "entries": [],
            })

        entries = []

        # Scan for .zmbc files: both top-level (concat outputs) and
        # per-video folders (individual encodes).
        for f in sorted(outputs_dir.rglob("*.zmbc")):
            # Skip files in per-video subdirectories — use the top-level
            # concat output when both exist.
            if f.parent != outputs_dir and (outputs_dir / f.name).exists():
                continue

            # Derive display title from filename
            stem = f.stem
            title = stem.replace("_", " ").replace("-", " ").title().strip()

            # Build relative URL path for the static file mount
            rel_path = str(f.relative_to(outputs_dir))
            url = f"/lowres-stream/{rel_path}"

            # Extract video metadata via zmbc-encoder info
            info = _get_zmbc_header_info(str(f))

            entry = {
                "url": url,
                "title": title,
                "description": f"Encoded by ZMBC Farm on {datetime.fromtimestamp(f.stat().st_mtime).strftime('%Y-%m-%d')}",
            }

            if info.get("width"):
                entry["width"] = info["width"]
            if info.get("height"):
                entry["height"] = info["height"]
            if info.get("frame_count"):
                entry["frameCount"] = info["frame_count"]
            if info.get("framerate_num"):
                entry["framerateNum"] = info["framerate_num"]
            if info.get("framerate_den"):
                entry["framerateDen"] = info["framerate_den"]
            if info.get("pixel_format"):
                entry["pixelFormat"] = info["pixel_format"]
            if info.get("compression"):
                entry["compression"] = info["compression"]
            if info.get("audio_codec"):
                entry["audioCodec"] = info["audio_codec"]

            # ── Pouët metadata from farm job state ───────────────────
            pouet_meta = None
            # For individual encodes: job name is "stem.avi"
            job = state.jobs.get(f"{stem}.avi")
            if job and job.meta_state == "confirmed" and job.meta_confirmed:
                pouet_meta = job.meta_confirmed
            else:
                # For concat outputs: find the group by matching production name
                for g in state.concat_groups.values():
                    safe_prod = g.production_name.replace(" ", "_").replace("/", "_").lower()
                    if safe_prod == stem:
                        # Use the first member's confirmed metadata
                        for m in g.member_files:
                            mjob = state.jobs.get(m)
                            if mjob and mjob.meta_state == "confirmed" and mjob.meta_confirmed:
                                pouet_meta = mjob.meta_confirmed
                                break
                        break

            if pouet_meta:
                # Override the filename-derived title with the real Pouët title
                if pouet_meta.get("title"):
                    entry["title"] = pouet_meta["title"]
                # Demoscene metadata fields
                if pouet_meta.get("groups"):
                    entry["group"] = pouet_meta["groups"][0]
                    entry["tags"] = pouet_meta["groups"]
                if pouet_meta.get("platforms"):
                    entry["platform"] = pouet_meta["platforms"][0]
                    entry["platforms"] = pouet_meta["platforms"]
                if pouet_meta.get("type"):
                    entry["type"] = pouet_meta["type"]
                if pouet_meta.get("release_date"):
                    entry["releaseDate"] = pouet_meta["release_date"]
                if pouet_meta.get("popularity"):
                    entry["popularity"] = pouet_meta["popularity"]
                    if pouet_meta["popularity"] >= 0.8:
                        entry["featured"] = True
                if pouet_meta.get("release_party"):
                    entry["releaseParty"] = pouet_meta["release_party"]
                if pouet_meta.get("compo"):
                    entry["compo"] = pouet_meta["compo"]
                if pouet_meta.get("ranked") is not None:
                    entry["ranked"] = pouet_meta["ranked"]

            # Stable id for the `#/watch?id=` route key, derived from the
            # FINAL title (pouet overrides applied above) so a later metadata
            # confirmation doesn't churn the id.
            entry["id"] = make_media_id(entry.get("title") or title, url)

            # Look for a thumbnail: try lowres-stream directory first, then youtube-upload
            thumb_rel = state._find_thumbnail(f)
            if thumb_rel:
                entry["thumbnail"] = f"/lowres-stream/{thumb_rel}"
            else:
                # Fallback: check youtube-upload for prior thumbnails
                thumb_stem = stem
                for possible_thumb in [
                    youtube_dir / f"{thumb_stem}" / f"{thumb_stem}.thumb.avif",
                    youtube_dir / f"{thumb_stem}.png",
                ]:
                    if possible_thumb.exists():
                        try:
                            thumb_rel_yt = str(possible_thumb.relative_to(youtube_dir))
                            entry["thumbnail"] = f"/youtube-upload/{thumb_rel_yt}"
                        except ValueError:
                            pass
                        break

            entries.append(entry)

        return JSONResponse({
            "version": 1,
            "description": f"{len(entries)} encoded video(s) from the ZMBC encode farm.",
            "baseUrl": "/",
            "entries": entries,
        })

    return app


# ── Main ─────────────────────────────────────────────────────────────────

async def main():
    # Ignore SIGHUP so the server doesn't quit when run in background
    # (e.g. via nohup or systemd). Uvicorn's Server.serve() installs
    # its own SIGINT/SIGTERM handlers, but does not manage SIGHUP,
    # which can cause an immediate clean shutdown when stdin is not
    # a TTY (e.g. pipe closed, /dev/null).
    try:
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
    except AttributeError:
        pass  # SIGHUP not available on all platforms (e.g. Windows)

    config = load_config(os.environ.get("ZMBC_FARM_CONFIG"))
    ensure_dirs(config)
    state = AppState()

    asyncio.create_task(scanner_loop(state, config))
    asyncio.create_task(gop_backfill_loop(state, config))
    if config.get("mkv_enabled", True):
        for i in range(config["mkv_workers"]):
            wid = f"MKV-{i + 1}"
            t = asyncio.create_task(worker_loop(state, config, wid, "mkv"))
            state.worker_tasks[wid] = t
    if config.get("zmbc_enabled", True):
        for i in range(config["zmbc_workers"]):
            wid = f"ZMBC-{i + 1}"
            t = asyncio.create_task(worker_loop(state, config, wid, "zmbc"))
            state.worker_tasks[wid] = t
    if config.get("av1_enabled", True):
        for i in range(config["av1_workers"]):
            wid = f"AV1-{i + 1}"
            t = asyncio.create_task(worker_loop(state, config, wid, "av1"))
            state.worker_tasks[wid] = t
    for i in range(config["metadata_workers"]):
        wid = f"META-{i + 1}"
        t = asyncio.create_task(metadata_worker_loop(state, config, wid))
        state.worker_tasks[wid] = t
    for i in range(config.get("concat_workers", 1)):
        wid = f"CONCAT-{i + 1}"
        t = asyncio.create_task(concat_worker_loop(state, config, wid))
        state.worker_tasks[wid] = t
    for i in range(config.get("mkv_concat_workers", 1)):
        wid = f"MKVCONCAT-{i + 1}"
        t = asyncio.create_task(mkv_concat_worker_loop(state, config, wid))
        state.worker_tasks[wid] = t
    for i in range(config.get("av1_concat_workers", 1)):
        wid = f"AV1CONCAT-{i + 1}"
        t = asyncio.create_task(av1_concat_worker_loop(state, config, wid))
        state.worker_tasks[wid] = t

    import uvicorn
    app = create_app(state, config)
    # Local operator tool: the admin API (restart / settings / job removal /
    # log viewer) has no auth, so bind to localhost by default. Set FARM_HOST
    # to reach it from another machine (e.g. a reverse proxy in front).
    farm_host = os.environ.get("FARM_HOST", "127.0.0.1")
    server_cfg = uvicorn.Config(app, host=farm_host, port=8000, log_level="info")
    server = uvicorn.Server(server_cfg)
    await server.serve()


if __name__ == "__main__":
    asyncio.run(main())
