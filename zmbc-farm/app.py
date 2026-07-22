import asyncio
import json as json_lib
import os
import time
import typing as t
from collections import deque
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Optional

import jinja2
import yaml
from fastapi import FastAPI, Request
from fastapi.responses import HTMLResponse, JSONResponse


DEFAULT_CONFIG = {
    "scan_interval": 10,
    "mkv_workers": 4,
    "zmbc_workers": 2,
    "mkv_command": "./avi-to-mkv.sh {input}",
    "zmbc_command": "./avi-to-zmbc.sh {input}",
    "data_dir": "./data",
    "incoming_dir": None,
}


def load_config(path: Optional[str] = None) -> dict:
    if path is None:
        path = os.environ.get("ZMBC_FARM_CONFIG", "config.yaml")
    if not os.path.exists(path):
        return dict(DEFAULT_CONFIG)
    with open(path) as f:
        cfg = yaml.safe_load(f) or {}
    result = dict(DEFAULT_CONFIG)
    result.update((k, v) for k, v in cfg.items() if v is not None)
    result["data_dir"] = str(Path(result["data_dir"]).resolve())
    if result.get("incoming_dir"):
        result["incoming_dir"] = str(Path(result["incoming_dir"]).resolve())
    return result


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
    mkv_state: str = "queued"
    zmbc_state: str = "queued"
    mkv_start_time: Optional[float] = None
    mkv_finish_time: Optional[float] = None
    zmbc_start_time: Optional[float] = None
    zmbc_finish_time: Optional[float] = None
    mkv_meta: dict = field(default_factory=lambda: dict(EMPTY_META))
    zmbc_meta: dict = field(default_factory=lambda: dict(EMPTY_META))

    def mixdown_meta(self) -> dict:
        """Merge MKV & ZMBC metadata into a single flat row for the report."""
        return {
            "filename": self.filename,
            "input_size": self.mkv_meta.get("input_size") or self.zmbc_meta.get("input_size"),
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
            # Shared video info
            "width": self.mkv_meta.get("width") or self.zmbc_meta.get("width"),
            "height": self.mkv_meta.get("height") or self.zmbc_meta.get("height"),
            "frame_count": self.mkv_meta.get("frame_count") or self.zmbc_meta.get("frame_count"),
            "fps": self.mkv_meta.get("fps") or self.zmbc_meta.get("fps"),
            "duration_seconds": self.mkv_meta.get("duration_seconds") or self.zmbc_meta.get("duration_seconds"),
            "video_codec": self.mkv_meta.get("video_codec") or self.zmbc_meta.get("video_codec"),
            "audio_codec": self.mkv_meta.get("audio_codec") or self.zmbc_meta.get("audio_codec"),
        }


@dataclass
class WorkerInfo:
    worker_id: str
    task_type: str
    current_job: Optional[str] = None
    started_at: Optional[float] = None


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
        self.mkv_queued: set[str] = set()
        self.zmbc_queued: set[str] = set()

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
        total = len(self.jobs)
        q = r = c = f = 0
        for job in self.jobs.values():
            both_done = job.mkv_state in ("completed", "failed") and job.zmbc_state in ("completed", "failed")
            any_fail = job.mkv_state == "failed" or job.zmbc_state == "failed"
            any_run = job.mkv_state == "running" or job.zmbc_state == "running"
            if both_done:
                if any_fail:
                    f += 1
                else:
                    c += 1
            elif any_run:
                r += 1
            else:
                q += 1
        return {"total": total, "queued": q, "running": r, "completed": c, "failed": f}

    def get_pipeline_progress(self) -> dict:
        total = len(self.jobs)
        if total == 0:
            return {"mkv_pct": 0, "zmbc_pct": 0, "mkv_done": 0, "zmbc_done": 0, "total": 0}
        mkv_done = sum(1 for j in self.jobs.values() if j.mkv_state == "completed")
        zmbc_done = sum(1 for j in self.jobs.values() if j.zmbc_state == "completed")
        return {
            "mkv_pct": mkv_done * 100 // total,
            "zmbc_pct": zmbc_done * 100 // total,
            "mkv_done": mkv_done,
            "zmbc_done": zmbc_done,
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

    def build_report(self) -> dict:
        """Build the full processing report from all jobs."""
        rows = []
        totals: dict = {
            "input_bytes": 0,
            "mkv_bytes": 0,
            "zmbc_bytes": 0,
            "mkv_time_s": 0.0,
            "zmbc_time_s": 0.0,
            "frame_count": 0,
            "file_count": 0,
            "mkv_done": 0,
            "zmbc_done": 0,
        }
        for job in sorted(self.jobs.values(), key=lambda x: x.filename):
            row = job.mixdown_meta()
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
            if row["mkv_time_s"]:
                totals["mkv_time_s"] += row["mkv_time_s"]
            if row["zmbc_time_s"]:
                totals["zmbc_time_s"] += row["zmbc_time_s"]
            if row["frame_count"]:
                totals["frame_count"] += row["frame_count"]
            totals["file_count"] += 1

        mkv_savings_pct = None
        zmbc_savings_pct = None
        if totals["input_bytes"] > 0:
            if totals["mkv_bytes"] > 0:
                mkv_savings_pct = round((1 - totals["mkv_bytes"] / totals["input_bytes"]) * 100, 1)
            if totals["zmbc_bytes"] > 0:
                zmbc_savings_pct = round((1 - totals["zmbc_bytes"] / totals["input_bytes"]) * 100, 1)

        return {
            "generated_at": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
            "summary": self.get_summary(),
            "totals": {
                **totals,
                "mkv_savings_pct": mkv_savings_pct,
                "zmbc_savings_pct": zmbc_savings_pct,
            },
            "files": rows,
        }

    def write_report_json(self, data_dir: str) -> None:
        """Write the current processing report to disk."""
        try:
            report = self.build_report()
            (Path(data_dir) / "report.json").write_text(json_lib.dumps(report, indent=2))
        except OSError:
            pass


def ensure_dirs(config: dict) -> None:
    base = Path(config["data_dir"])
    for sub in [
        "working/mkv", "working/zmbc",
        "done/mkv", "done/zmbc",
        "failed/mkv", "failed/zmbc",
        "logs",
        "outputs/youtube-upload", "outputs/zmbc-tv",
    ]:
        (base / sub).mkdir(parents=True, exist_ok=True)
    incoming = Path(config["incoming_dir"]) if config.get("incoming_dir") else base / "incoming"
    incoming.mkdir(parents=True, exist_ok=True)


def log_path(data_dir: str, filename: str, stage: str) -> Path:
    return Path(data_dir) / "logs" / f"{filename}.{stage}.log"


def _parse_meta_basename(filename: str) -> tuple[Optional[str], Optional[str]]:
    """Given a meta filename like 'astral_001.meta.mkv.json', return ("astral_001.avi", "mkv")."""
    for stage in ("mkv", "zmbc"):
        suffix = f".meta.{stage}.json"
        if filename.endswith(suffix):
            stem = filename[: -len(suffix)]
            return (f"{stem}.avi", stage)
    return (None, None)


async def scanner_loop(state: AppState, config: dict) -> None:
    data_dir = Path(config["data_dir"])
    incoming_dir = Path(config["incoming_dir"]) if config.get("incoming_dir") else data_dir / "incoming"
    done_dirs = {
        "mkv": (data_dir / "done" / "mkv", data_dir / "failed" / "mkv"),
        "zmbc": (data_dir / "done" / "zmbc", data_dir / "failed" / "zmbc"),
    }
    meta_patterns = {
        "mkv": data_dir / "done" / "mkv" / "*.meta.mkv.json",
        "zmbc": data_dir / "done" / "zmbc" / "*.meta.zmbc.json",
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
        for f in sorted(incoming_dir.glob("*.avi")):
            name = f.name
            if name not in state.jobs:
                state.jobs[name] = Job(filename=name)
                state.log_event(name, "scanner", "discovered", None)
                found_new += 1

        # 4) Queue any pending work
        for name, job in list(state.jobs.items()):
            if job.mkv_state == "queued" and name not in state.mkv_queued:
                state.mkv_queue.put_nowait(name)
                state.mkv_queued.add(name)
                state.log_event(name, "mkv", "queued")
            if job.zmbc_state == "queued" and name not in state.zmbc_queued:
                state.zmbc_queue.put_nowait(name)
                state.zmbc_queued.add(name)
                state.log_event(name, "zmbc", "queued")

        # 5) Write out the latest report JSON
        state.write_report_json(config["data_dir"])

        if found_new:
            print(f"[scanner] discovered {found_new} new item(s), {len(state.jobs)} total jobs")

        await asyncio.sleep(config["scan_interval"])


async def worker_loop(state: AppState, config: dict, worker_id: str, task_type: str) -> None:
    data_dir = config["data_dir"]
    data_dir_path = Path(data_dir)
    cmd_tpl = config[f"{task_type}_command"]
    queue = state.mkv_queue if task_type == "mkv" else state.zmbc_queue
    attr_state = f"{task_type}_state"
    attr_start = f"{task_type}_start_time"
    attr_finish = f"{task_type}_finish_time"
    meta_attr = f"{task_type}_meta"

    info = WorkerInfo(worker_id=worker_id, task_type=task_type)
    state.workers[worker_id] = info
    state.log_event(f"worker {worker_id}", "system", "started")

    while True:
        filename = await queue.get()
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
        cmd = cmd_tpl.replace("{input}", input_path)
        log_file = log_path(data_dir, filename, task_type)
        log_file.parent.mkdir(parents=True, exist_ok=True)

        t0 = time.time()
        try:
            subprocess_env = os.environ.copy()
            subprocess_env["ZMBC_FARM_DATA_DIR"] = data_dir
            encoder_dir = "/home/gautier/target/release"
            subprocess_env["PATH"] = f"{encoder_dir}:{subprocess_env.get('PATH', '')}"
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

                # Try to load structured metadata emitted by the script
                meta_file = data_dir_path / "done" / task_type / f"{Path(filename).stem}.meta.{task_type}.json"
                meta = state.load_meta_file(meta_file, task_type)
                if meta:
                    setattr(job, meta_attr, meta)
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


# ── Routes ───────────────────────────────────────────────────────────────

def create_app(state: AppState, config: dict) -> FastAPI:
    app = FastAPI(title="ZMBC Farm Dashboard")

    @app.get("/", response_class=HTMLResponse)
    async def dashboard(request: Request):
        summary = state.get_summary()
        progress = state.get_pipeline_progress()
        eta_s = state.get_eta_seconds()

        eta_str: Optional[str] = None
        if eta_s is not None:
            h = int(eta_s // 3600)
            m = int((eta_s % 3600) // 60)
            eta_str = f"{h}h {m}m"
        elif progress["total"] > 0:
            any_pending = progress["mkv_done"] + progress["zmbc_done"] < progress["total"] * 2
            eta_str = "Calculating..." if any_pending else "Done"
        else:
            eta_str = "---"

        active_workers = [w for w in state.workers.values() if w.current_job is not None]
        recent = list(state.events)[:20]

        return render_template("index.html",
            request=request,
            summary=summary,
            progress=progress,
            eta=eta_str,
            workers=active_workers,
            recent=recent,
        )

    @app.get("/report", response_class=HTMLResponse)
    async def report_page(request: Request):
        report = state.build_report()
        return render_template("report.html", request=request, report=report)

    @app.get("/api/report")
    async def api_report():
        return JSONResponse(state.build_report())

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
        for stage in ("mkv", "zmbc"):
            p = log_path(config["data_dir"], filename, stage)
            if p.exists():
                parts.append(f"===== {stage.upper()} LOG =====\n\n{p.read_text()}")
        content = "\n\n".join(parts) if parts else "No log files found."
        return render_template("logs.html", request=request, filename=filename, log_content=content)

    @app.get("/api/status")
    async def api_status():
        return state.get_summary()

    @app.get("/api/jobs")
    async def api_jobs():
        return {
            "jobs": [
                {"file": j.filename, "mkv": j.mkv_state, "zmbc": j.zmbc_state}
                for j in sorted(state.jobs.values(), key=lambda x: x.filename)
            ],
        }

    @app.get("/api/workers")
    async def api_workers():
        return {
            "workers": [
                {"id": w.worker_id, "type": w.task_type, "current_job": w.current_job, "started_at": w.started_at}
                for w in sorted(state.workers.values(), key=lambda x: x.worker_id)
            ],
        }

    return app


# ── Main ─────────────────────────────────────────────────────────────────

async def main():
    config = load_config(os.environ.get("ZMBC_FARM_CONFIG"))
    ensure_dirs(config)
    state = AppState()

    asyncio.create_task(scanner_loop(state, config))
    for i in range(config["mkv_workers"]):
        asyncio.create_task(worker_loop(state, config, f"MKV-{i + 1}", "mkv"))
    for i in range(config["zmbc_workers"]):
        asyncio.create_task(worker_loop(state, config, f"ZMBC-{i + 1}", "zmbc"))

    import uvicorn
    app = create_app(state, config)
    server_cfg = uvicorn.Config(app, host="0.0.0.0", port=8000, log_level="info")
    server = uvicorn.Server(server_cfg)
    await server.serve()


if __name__ == "__main__":
    asyncio.run(main())
