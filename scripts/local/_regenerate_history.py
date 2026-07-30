#!/usr/bin/env python3
"""Regenerate reports/history.html from all archived benchmark runs.

Scans every reports/benchmark-*/ directory, reads meta.json and
report-rows.txt, and writes reports/history.html — a cross-commit
comparison with tables and SVG charts.

Usage:
    scripts/local/_regenerate_history.py [--archive-root DIR]
"""

import json
import os
import sys


def regenerate(archive_root: str) -> str:
    """Regenerate history.html and return the file path written."""
    history_file = os.path.join(archive_root, "history.html")

    archives: list[dict] = []
    for d in sorted(os.listdir(archive_root)):
        if not d.startswith("benchmark-"):
            continue
        dp = os.path.join(archive_root, d)
        if not os.path.isdir(dp):
            continue
        meta_path = os.path.join(dp, "meta.json")
        rows_path = os.path.join(dp, "report-rows.txt")
        if not os.path.isfile(meta_path) or not os.path.isfile(rows_path):
            continue
        try:
            with open(meta_path) as f:
                meta = json.load(f)
        except (json.JSONDecodeError, IOError):
            continue

        # Parse per-fixture rows to compute run-wide averages
        m1_src_pcts: list[float] = []
        m1_times: list[float] = []
        m1_dec_speeds: list[float] = []
        m1_dec_mems: list[float] = []
        m0_src_pcts: list[float] = []
        m0_times: list[float] = []
        m0_dec_speeds: list[float] = []
        m0_dec_mems: list[float] = []
        n_fixtures = 0

        try:
            with open(rows_path) as f:
                for line in f:
                    line = line.strip()
                    if not line:
                        continue
                    parts = line.split("|")
                    if len(parts) < 22:
                        continue

                    def pct_val(s: str) -> float | None:
                        if s and s != "FAIL" and "%" in s:
                            try:
                                return float(s.replace("%", ""))
                            except ValueError:
                                return None
                        return None

                    def float_val(s: str) -> float | None:
                        if s and s != "FAIL" and s != "":
                            try:
                                return float(s)
                            except ValueError:
                                return None
                        return None

                    m1sp = pct_val(parts[19] if len(parts) > 19 else "")
                    if m1sp is not None:
                        m1_src_pcts.append(m1sp)
                    m1t = float_val(parts[18] if len(parts) > 18 else "")
                    if m1t is not None:
                        m1_times.append(m1t)

                    m0sp = pct_val(parts[13] if len(parts) > 13 else "")
                    if m0sp is not None:
                        m0_src_pcts.append(m0sp)
                    m0t = float_val(parts[12] if len(parts) > 12 else "")
                    if m0t is not None:
                        m0_times.append(m0t)

                    fr = float_val(parts[5] if len(parts) > 5 else "")
                    if fr is not None and fr > 0:
                        m1dt = float_val(parts[21] if len(parts) > 21 else "")
                        if m1dt is not None and m1dt > 0:
                            m1_dec_speeds.append(fr / m1dt)
                        m0dt = float_val(parts[15] if len(parts) > 15 else "")
                        if m0dt is not None and m0dt > 0:
                            m0_dec_speeds.append(fr / m0dt)

                    m1dm = float_val(parts[22] if len(parts) > 22 else "")
                    if m1dm is not None:
                        m1_dec_mems.append(m1dm)
                    m0dm = float_val(parts[16] if len(parts) > 16 else "")
                    if m0dm is not None:
                        m0_dec_mems.append(m0dm)

                    n_fixtures += 1
        except IOError:
            pass

        def avg(arr: list[float]) -> float | None:
            return sum(arr) / len(arr) if arr else None

        def fmt_pct(v: float | None) -> str:
            return f"{v:.1f}%" if v is not None else "\u2014"

        def fmt_time(v: float | None) -> str:
            return f"{v:.1f}s" if v is not None else "\u2014"

        def fmt_speed(v: float | None) -> str:
            return f"{v:.0f}/s" if v is not None else "\u2014"

        def fmt_mem(v: float | None) -> str:
            if v is None:
                return "\u2014"
            kb = v * 1024  # report-rows stores KB, hb needs bytes
            for unit in ["B", "K", "M", "G"]:
                if abs(kb) < 1024.0:
                    return f"{kb:.1f}{unit}" if unit != "B" else f"{int(kb)}B"
                kb /= 1024.0
            return f"{kb:.1f}T"

        archives.append(
            {
                "name": d,
                "ts": meta.get("timestamp", ""),
                "hash": meta.get("git_hash", "unknown"),
                "fixtures": meta.get("fixture_count", n_fixtures),
                "m1_src": fmt_pct(avg(m1_src_pcts)),
                "m1_time": fmt_time(avg(m1_times)),
                "m1_dec": fmt_speed(avg(m1_dec_speeds)),
                "m1_mem": fmt_mem(avg(m1_dec_mems)),
                "m0_src": fmt_pct(avg(m0_src_pcts)),
                "m0_time": fmt_time(avg(m0_times)),
                "m0_dec": fmt_speed(avg(m0_dec_speeds)),
                "m0_mem": fmt_mem(avg(m0_dec_mems)),
                "m1_src_raw": avg(m1_src_pcts),
                "m1_time_raw": avg(m1_times),
                "m1_dec_raw": avg(m1_dec_speeds),
                "m1_mem_raw": avg(m1_dec_mems) if m1_dec_mems else None,
                "m0_src_raw": avg(m0_src_pcts),
                "m0_time_raw": avg(m0_times),
                "m0_dec_raw": avg(m0_dec_speeds),
                "m0_mem_raw": avg(m0_dec_mems) if m0_dec_mems else None,
                "short_ts": (
                    meta.get("timestamp", "")[:10]
                    if meta.get("timestamp")
                    else d[-12:-8]
                ),
            }
        )

    if not archives:
        with open(history_file, "w") as f:
            f.write(
                """<!doctype html><html lang="en"><head><meta charset="utf-8">
<title>Benchmark History</title><style>body{font-family:system-ui,sans-serif;
margin:2rem auto;max-width:800px;color:#888;}</style>
</head><body><h1>Benchmark History</h1>
<p>No archived runs yet. Run <code>scripts/local/zmbv-benchmark.sh</code> to start collecting data.</p>
</body></html>"""
            )
        return history_file

    # ── SVG timeline chart ───────────────────────────────────────────
    def svg_timeline(data, key, fmt_func, color="#4a78c8"):
        vals = [d[key] for d in data if d[key] is not None]
        if not vals:
            return "<p style='color:#888;font-style:italic;'>No data available.</p>"
        n = len(vals)
        w, h = 800, 160
        pad_l, pad_r, pad_t, pad_b = 60, 20, 20, 30
        chart_w = w - pad_l - pad_r
        chart_h = h - pad_t - pad_b
        vmin = min(vals)
        vmax = max(vals)
        vrange = vmax - vmin if vmax > vmin else 1

        lines = [
            f'<svg viewBox="0 0 {w} {h}" xmlns="http://www.w3.org/2000/svg"'
            f' style="width:100%;height:auto;max-width:{w}px;">'
        ]

        for tick in [0, 0.25, 0.5, 0.75, 1.0]:
            y = pad_t + chart_h - tick * chart_h
            lines.append(
                f'<line x1="{pad_l}" y1="{y:.0f}" x2="{w - pad_r}" y2="{y:.0f}"'
                f' stroke="#8883" stroke-width="0.5"/>'
            )
            val = vmin + tick * vrange
            lines.append(
                f'<text x="{pad_l - 6}" y="{y + 3}" text-anchor="end"'
                f' font-size="10" font-family="monospace" fill="#888">{fmt_func(val)}</text>'
            )

        bar_w = max(chart_w // n, 8)
        gap = min(4, bar_w // 3)
        for i, d in enumerate(data):
            v = d[key]
            if v is None:
                continue
            x = pad_l + i * (bar_w + gap)
            bar_h = ((v - vmin) / vrange) * chart_h
            y = pad_t + chart_h - bar_h
            lines.append(
                f'<rect x="{x}" y="{y}" width="{bar_w}" height="{bar_h}"'
                f' fill="{color}" rx="2">'
                f'<title>{d["short_ts"]} ({d["hash"]}): {fmt_func(v)}</title></rect>'
            )
            lines.append(
                f'<text x="{x + bar_w / 2}" y="{pad_t + chart_h + 14}"'
                f' text-anchor="end" font-size="8"'
                f' transform="rotate(-45,{x + bar_w / 2},{pad_t + chart_h + 14})"'
                f' font-family="monospace" fill="#888">{d["hash"][:6]}</text>'
            )
        lines.append("</svg>")
        return "\n".join(lines)

    def fmt_m1_src(v):
        return f"{v:.1f}%"

    def fmt_time_sec(v):
        return f"{v:.1f}s"

    def fmt_fps(v):
        return f"{v:.0f}/s"

    def fmt_mem_kb(v):
        mb = v * 1024 / 1048576
        return f"{mb:.0f}MB"

    # ── Build HTML ──────────────────────────────────────────────────
    rows_html = ""
    for d in reversed(archives):
        rows_html += (
            f"<tr>\n"
            f'<td>{d["short_ts"]}</td>\n'
            f'<td><code>{d["hash"][:8]}</code></td>\n'
            f'<td>{d["fixtures"]}</td>\n'
            f'<td>{d["m0_src"]}</td>\n'
            f'<td>{d["m1_src"]}</td>\n'
            f'<td>{d["m0_time"]}</td>\n'
            f'<td>{d["m1_time"]}</td>\n'
            f'<td>{d["m0_dec"]}</td>\n'
            f'<td>{d["m1_dec"]}</td>\n'
            f'<td>{d["m0_mem"]}</td>\n'
            f'<td>{d["m1_mem"]}</td>\n'
            f"</tr>\n"
        )

    m1_src_chart = svg_timeline(archives, "m1_src_raw", fmt_m1_src, "#3d9e6a")
    m1_time_chart = svg_timeline(archives, "m1_time_raw", fmt_time_sec, "#e68a2e")
    m1_dec_chart = svg_timeline(archives, "m1_dec_raw", fmt_fps, "#4a78c8")
    m1_mem_chart = svg_timeline(archives, "m1_mem_raw", fmt_mem_kb, "#9b59b6")

    best_src = min(
        (d for d in archives if d["m1_src_raw"] is not None),
        key=lambda d: d["m1_src_raw"],  # type: ignore[arg-type,return-value]
        default=archives[0],
    )
    best_dec = max(
        (d for d in archives if d["m1_dec_raw"] is not None),
        key=lambda d: d["m1_dec_raw"],  # type: ignore[arg-type,return-value]
        default=archives[0],
    )

    archives_li = "".join(
        f'  <li><a href="{d["name"]}/benchmark-report.md">{d["name"]}</a></li>\n'
        for d in archives
    )

    # fmt: off
    html = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<title>Benchmark History — lowres.stream</title>
<style>
:root {{ color-scheme: light dark; }}
body {{ font-family: system-ui, sans-serif; margin: 2rem auto; max-width: 1200px; padding: 0 1rem;
       background: #fff; color: #111; }}
@media (prefers-color-scheme: dark) {{ body {{ background: #16181d; color: #e8e8e8; }} }}
h1 {{ margin-bottom: 0.2rem; }}
h2 {{ margin-top: 2rem; border-bottom: 1px solid #8888; padding-bottom: 0.3rem; }}
h3 {{ margin-top: 1.5rem; font-size: 1.05rem; }}
.subtitle {{ color: #888; margin-top: 0; font-family: monospace; }}
table {{ border-collapse: collapse; width: 100%; margin-top: 0.5rem; }}
th, td {{ text-align: right; padding: 0.3rem 0.6rem; border-bottom: 1px solid #8883;
        font-family: monospace; font-size: 0.82rem; }}
th {{ text-align: right; font-weight: 600; color: #666; background: #8881;
     position: sticky; top: 0; }}
th:first-child, td:first-child {{ text-align: left; }}
@media (prefers-color-scheme: dark) {{ th {{ color: #aaa; }} }}
tbody tr:hover {{ background: #8881; }}
code {{ background: #8882; padding: 0.05rem 0.25rem; border-radius: 2px; }}
.chart-container {{ margin: 1rem 0; }}
.stats-cards {{ display: flex; gap: 1rem; flex-wrap: wrap; margin: 1rem 0; }}
.stat-card {{ flex: 1; min-width: 140px; padding: 1rem; border: 1px solid #8884;
             border-radius: 8px; text-align: center; }}
.stat-card .num {{ font-size: 1.4rem; font-weight: 700; font-family: monospace; }}
.stat-card .label {{ font-size: 0.85rem; color: #888; margin-top: 0.3rem; }}
.best {{ color: #2a8; }}
a {{ color: #4a78c8; text-decoration: none; }}
a:hover {{ text-decoration: underline; }}
</style>
</head><body>
<h1>Benchmark History</h1>
<p class="subtitle">{len(archives)} archived run(s) across {len({d["hash"] for d in archives})} commit(s)</p>

<div class="stats-cards">
  <div class="stat-card"><div class="num">{len(archives)}</div><div class="label">Runs</div></div>
  <div class="stat-card"><div class="num">{len({d["hash"] for d in archives})}</div><div class="label">Commits</div></div>
  <div class="stat-card"><div class="num best">{best_src["m1_src"]}</div><div class="label">Best M1/src</div></div>
  <div class="stat-card"><div class="num best">{best_dec["m1_dec"]}</div><div class="label">Best M1 dec speed</div></div>
</div>

<h2>Timeline</h2>
<div class="chart-container">
<h3>M1 avg compression ratio (% of source)</h3>
{m1_src_chart}
</div>
<div class="chart-container">
<h3>M1 avg encode time</h3>
{m1_time_chart}
</div>
<div class="chart-container">
<h3>M1 avg decode speed</h3>
{m1_dec_chart}
</div>
<div class="chart-container">
<h3>M1 avg decode memory</h3>
{m1_mem_chart}
</div>

<h2>All Runs</h2>
<table>
<thead><tr>
<th>Date</th><th>Commit</th><th>N</th>
<th>M0/src</th><th>M1/src</th><th>M0 time</th><th>M1 time</th>
<th>M0 dec/s</th><th>M1 dec/s</th><th>M0 mem</th><th>M1 mem</th>
</tr></thead>
<tbody>
{rows_html}
</tbody>
</table>

<h2>Per-Run Archives</h2>
<ul>
{archives_li}
</ul>
<p class="subtitle">Auto-generated by <code>scripts/local/_regenerate_history.py</code> after each benchmark run.</p>
</body></html>
"""
    # fmt: on

    with open(history_file, "w") as f:
        f.write(html)

    print(f"wrote {history_file} ({len(html)} bytes, {len(archives)} runs)")
    return history_file


if __name__ == "__main__":
    archive_root = os.path.expanduser(
        sys.argv[1] if len(sys.argv) > 1 else "reports"
    )
    regenerate(archive_root)
