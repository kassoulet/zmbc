Specification: Lightweight Video Processing Dashboard & Worker System (Python)
Goal

Build a lightweight self-hosted application that orchestrates and visualizes a video processing pipeline:

AVI
 ├─> MKV (ZMBV + FLAC)
 │      └─> youtube-upload/
 │
 └─> ZMBC (ZMBC + Opus)
        └─> lowres.stream/


This is not a transcoding framework, media manager, or distributed cluster system.

The application shall:

Run locally on one machine.
Handle hundreds to a few thousand files.
Use the filesystem as the source of truth.
Execute existing shell commands/scripts.
Provide a clean web dashboard showing progress and worker status.
Design Principles
Keep It Simple

No:

PostgreSQL
SQLite
RabbitMQ
Celery
Kubernetes
Docker requirement
Prometheus
Grafana

Use:

Python 3.12+
FastAPI
Jinja2 templates
HTMX or simple polling
Standard library subprocesses
Processing Stages

Each AVI has two independent pipelines.

Pipeline A
AVI
  ↓
MKV repack
  ↓
FLAC audio conversion
  ↓
youtube-upload/


Command:

avi-to-mkv.sh input.avi


The Python application does not implement encoding.

It only launches the command.

Pipeline B
AVI
  ↓
ZMBC encoding
  ↓
Opus audio encoding
  ↓
lowres.stream/


Command:

avi-to-zmbc.sh input.avi


Again, Python only orchestrates.

Folder Structure
data/

incoming/
    game1.avi
    game2.avi

working/
    mkv/
    zmbc/

done/
    mkv/
    zmbc/

failed/
    mkv/
    zmbc/

logs/

outputs/
    youtube-upload/
    lowres-stream/

Job Discovery

A scanner runs every 10 seconds.

Rules:

Scan incoming/.
Detect AVI files.
Create in-memory jobs.
Ignore files already completed.
Ignore files currently being processed.

No database storage required.

The filesystem is authoritative.

Job States

Every job may have two independent statuses.

queued
running
completed
failed


Example:

{
  "file": "doom.avi",
  "mkv": "completed",
  "zmbc": "running"
}

Worker Pools

Workers are grouped by task type.

Configuration:

mkv_workers: 4
zmbc_workers: 2


Example runtime:

MKV worker #1 -> duke3d.avi
MKV worker #2 -> doom.avi

ZMBC worker #1 -> blood.avi
ZMBC worker #2 -> heretic.avi


Workers continuously pull work from the queue.

Concurrency Requirements

Worker counts must be configurable from a config file.

Example:

mkv_workers: 8
zmbc_workers: 1


Reason:

MKV work is expected to be lighter.
ZMBC encoding may be CPU-intensive.

The application must not assume both workloads are equal.

Failure Handling

If a command exits non-zero:

exit 1


then:

mark task as failed
store stderr log
continue processing remaining files

Failed jobs must not stop workers.

Logging

For every task:

logs/
  doom.avi.mkv.log

logs/
  doom.avi.zmbc.log


Capture:

stdout
stderr
exit code
start time
finish time
Dashboard
Home Page

Display:

Total Files
Queued
Running
Completed
Failed


Example:

Total:      650
Queued:      71
Running:      6
Completed:  570
Failed:       3

Progress Bars

Per pipeline.

Example:

MKV Progress

████████████░░░░░░ 63%

412 / 650

ZMBC Progress

████████░░░░░░░░░░ 42%

271 / 650

Active Workers

Display:

Worker Status

MKV-1
  doom.avi

MKV-2
  duke3d.avi

ZMBC-1
  blood.avi

ZMBC-2
  hexen.avi


Auto-refresh every 5 seconds.

Recent Activity

Display last N events.

Example:

Completed:
  doom.avi

Completed:
  duke3d.avi

Failed:
  blood.avi

Failure View

Page:

/failed


Shows:

filename
stage
timestamp
error
log link
Log Viewer

Page:

/logs/{filename}


Displays log file contents in browser.

ETA Calculation

Calculate:

files completed in last hour


Estimate:

remaining files / throughput


Display:

ETA: 2h 43m


If insufficient data:

ETA: Calculating...

Configuration

Single YAML file.

Example:

scan_interval: 10

mkv_workers: 4
zmbc_workers: 2

mkv_command: "./avi-to-mkv.sh {input}"
zmbc_command: "./avi-to-zmbc.sh {input}"

incoming_dir: "./incoming"

REST API

Provide JSON endpoints.

Summary
GET /api/status


Response:

{
  "total": 650,
  "queued": 71,
  "running": 6,
  "completed": 570,
  "failed": 3
}

Jobs
GET /api/jobs


Returns all jobs.

Workers
GET /api/workers


Returns active worker information.

Technology Stack

Backend:

Python 3.12
FastAPI
Uvicorn
Jinja2
PyYAML


Frontend:

HTMX
Bootstrap


No React.

No SPA.

Simple server-rendered pages.

Non-Goals

Do not implement:

Video encoding
FFmpeg wrappers
Distributed workers
Docker orchestration
User accounts
Authentication
Database support
Job priorities
Multi-machine scheduling

This project is intentionally simple: a local orchestrator and dashboard for shell-based video processing workflows.
