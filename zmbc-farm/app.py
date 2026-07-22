import asyncio
import os
import time
import typing as t
from collections import deque
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Optional

import jinja2
import yaml
from fastapi import FastAPI, Request
from fastapi.responses import HTMLResponse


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


@dataclass
class Job:
    filename: str
    mkv_state: str = "queued"
    zmbc_state: str = "queued"
    mkv_start_time: Optional[float] = None
    mkv_finish_time: Optional[float] = None
    zmbc_start_time: Optional[float] = None
    zmbc_finish_time: Optional[float] = None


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
        self.events: deque[Event] = deque(maxlen=100)
        self.mkv_queue: asyncio.Queue[str] = asyncio.Queue()
        self.zmbc_queue: asyncio.Queue[str] = asyncio.Queue()
        self.mkv_queued: set[str] = set()
        self.zmbc_queued: set[str] = set()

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
                t = max(j.mkv_finish_time or 0, j.zmbc_finish_time or 0)
                if t >= cutoff:
                    completed_last_hour += 1
        remaining = sum(
            1 for j in self.jobs.values()
            if j.mkv_state not in ("completed", "failed")
            or j.zmbc_state not in ("completed", "failed")
        )
        if not completed_last_hour or not remaining:
            return None
        return (remaining / completed_last_hour) * 3600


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


async def scanner_loop(state: AppState, config: dict) -> None:
    data_dir = Path(config["data_dir"])
    incoming_dir = Path(config["incoming_dir"]) if config.get("incoming_dir") else data_dir / "incoming"
    done_dirs = {
        "mkv": (data_dir / "done" / "mkv", data_dir / "failed" / "mkv"),
        "zmbc": (data_dir / "done" / "zmbc", data_dir / "failed" / "zmbc"),
    }

    while True:
        for stage, (done_dir, failed_dir) in done_dirs.items():
            for lookup_dir, state_val in [(done_dir, "completed"), (failed_dir, "failed")]:
                if not lookup_dir.exists():
                    continue
                for f in lookup_dir.iterdir():
                    if not f.is_file():
                        continue
                    name = f.stem + ".avi"
                    job = state.jobs.get(name)
                    if job is None:
                        job = Job(filename=name)
                        state.jobs[name] = job
                    attr = f"{stage}_state"
                    if getattr(job, attr) == "queued":
                        setattr(job, attr, state_val)

        incoming_dir.mkdir(parents=True, exist_ok=True)
        for f in sorted(incoming_dir.glob("*.avi")):
            name = f.name
            if name not in state.jobs:
                state.jobs[name] = Job(filename=name)

        for name, job in list(state.jobs.items()):
            if job.mkv_state == "queued" and name not in state.mkv_queued:
                state.mkv_queue.put_nowait(name)
                state.mkv_queued.add(name)
            if job.zmbc_state == "queued" and name not in state.zmbc_queued:
                state.zmbc_queue.put_nowait(name)
                state.zmbc_queued.add(name)

        await asyncio.sleep(config["scan_interval"])


async def worker_loop(state: AppState, config: dict, worker_id: str, task_type: str) -> None:
    data_dir = config["data_dir"]
    data_dir_path = Path(data_dir)
    cmd_tpl = config[f"{task_type}_command"]
    queue = state.mkv_queue if task_type == "mkv" else state.zmbc_queue
    attr_state = f"{task_type}_state"
    attr_start = f"{task_type}_start_time"
    attr_finish = f"{task_type}_finish_time"

    info = WorkerInfo(worker_id=worker_id, task_type=task_type)
    state.workers[worker_id] = info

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

        input_dir = Path(config["incoming_dir"]) if config.get("incoming_dir") else data_dir_path / "incoming"
        input_path = str(input_dir / filename)
        cmd = cmd_tpl.replace("{input}", input_path)
        log_file = log_path(data_dir, filename, task_type)
        log_file.parent.mkdir(parents=True, exist_ok=True)

        t0 = time.time()
        try:
            subprocess_env = os.environ.copy()
            subprocess_env["ZMBC_FARM_DATA_DIR"] = data_dir
            # Prepend the zmbc-encoder binary path so scripts find it reliably.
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
                f"--- stdout ---\n"
                f"{stdout_str}\n"
                f"--- stderr ---\n"
                f"{stderr_str}\n"
            )
            log_file.write_text(log_content)

            if rc == 0:
                setattr(job, attr_state, "completed")
                setattr(job, attr_finish, t1)
                state.events.appendleft(Event(t1, filename, task_type, "completed"))
            else:
                error_msg = (stderr_str.strip() or stdout_str.strip() or f"exit code {rc}")[:200]
                setattr(job, attr_state, "failed")
                setattr(job, attr_finish, t1)
                state.events.appendleft(Event(t1, filename, task_type, "failed", str(log_file), error_msg))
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
            state.events.appendleft(Event(t1, filename, task_type, "failed", str(log_file), error_msg))

        info.current_job = None
        info.started_at = None


TEMPLATES_DIR = Path(__file__).parent / "templates"
jinja_env = jinja2.Environment(
    loader=jinja2.FileSystemLoader(str(TEMPLATES_DIR)),
    autoescape=jinja2.select_autoescape(),
)


def render_template(name: str, **context: t.Any) -> HTMLResponse:
    """Render a Jinja2 template and return an HTMLResponse.

    Uses Jinja2 directly instead of Starlette's Jinja2Templates wrapper
    to avoid a version-specific cache-key bug (unhashable type: 'dict')
    in starlette.templating.Jinja2Templates.
    """
    template = jinja_env.get_template(name)
    html = template.render(**context)
    return HTMLResponse(content=html)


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
            if any_pending:
                eta_str = "Calculating..."
            else:
                eta_str = "Done"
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

    @app.get("/failed", response_class=HTMLResponse)
    async def failed_page(request: Request):
        # Build a lookup from filename+stage -> latest matching event error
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
