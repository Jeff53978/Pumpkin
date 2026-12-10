#!/usr/bin/env python3
"""Run the GameTests and keep a self-contained HTML report per commit.

Every run is stored under <out>/<timestamp>_<commit>/ (report.xml + report.html) and
<out>/index.html shows the whole history: pass/fail counts per commit, a trend line, and which
tests newly failed or got fixed since the previous run.

Usage (from the repo root):
  python tools/gametest-history/gametest_history.py                 # run the tests in Docker
  python tools/gametest-history/gametest_history.py --xml report.xml  # only archive an existing report
  python tools/gametest-history/gametest_history.py --rebuild-index   # regenerate index.html only
"""
import argparse
import datetime
import html
import json
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


def git(*args):
    return subprocess.run(["git", "-C", str(REPO), *args], capture_output=True, text=True).stdout.strip()


def run_tests(volume, binary, selector, workdir):
    """Runs the server's GameTests in a container; the report lands in workdir/report.xml."""
    command = [
        "docker", "run", "--rm",
        "-v", f"{volume}:/target:ro",
        "-v", f"{REPO / 'assets'}:/srv/assets:ro",
        "-v", f"{workdir}:/srv/run",
        "-w", "/srv/run",
        "debian:trixie-slim",
        "bash", "-c",
        f"ln -sfn /srv/assets assets; {binary} --tests {selector} --universe gametestserver "
        "--report --packs assets/tests/worldgen-datapacks",
    ]
    env = {"MSYS_NO_PATHCONV": "1"}
    import os
    subprocess.run(command, env={**os.environ, **env}, check=False)
    return Path(workdir) / "report.xml"


def parse_report(xml_path):
    root = ET.parse(xml_path).getroot()
    tests = []
    for case in root.iter("testcase"):
        failure = case.find("failure")
        tests.append({
            "name": case.get("name", ""),
            "time": float(case.get("time", "0") or 0),
            "attempts": int(case.get("attempts", "1") or 1),
            "required": case.get("required", "true") == "true",
            "failed": failure is not None,
            "message": failure.get("message", "") if failure is not None else "",
        })
    return tests


CSS = """
body{font:14px system-ui,sans-serif;margin:2rem;background:#101418;color:#e6edf3}
h1,h2{font-weight:600} a{color:#58a6ff} table{border-collapse:collapse;width:100%}
th,td{padding:.35rem .6rem;border-bottom:1px solid #263039;text-align:left;vertical-align:top}
.pass{color:#3fb950}.fail{color:#f85149}.warn{color:#d29922}.dim{color:#8b949e}
.bar{height:10px;background:#f85149;border-radius:3px;overflow:hidden;min-width:120px}
.bar>i{display:block;height:100%;background:#3fb950}
code{background:#1b232b;padding:.1rem .3rem;border-radius:3px}
"""


def write_run_html(run, tests, path):
    rows = []
    for test in sorted(tests, key=lambda t: (not t["failed"], t["name"])):
        status = "FAIL" if test["failed"] else "pass"
        css = "fail" if test["failed"] else "pass"
        rows.append(
            f"<tr><td class='{css}'>{status}</td><td>{html.escape(test['name'])}</td>"
            f"<td>{test['time']:.2f}s</td><td>{test['attempts']}</td>"
            f"<td>{'' if test['required'] else 'optional'}</td>"
            f"<td class='dim'>{html.escape(test['message'])}</td></tr>"
        )
    body = f"""<!doctype html><meta charset=utf-8><title>GameTests {html.escape(run['commit'])}</title>
<style>{CSS}</style>
<h1>GameTests <code>{html.escape(run['commit'])}</code></h1>
<p>{html.escape(run['subject'])}<br><span class=dim>{run['when']}{' · working tree had uncommitted changes' if run['dirty'] else ''}</span></p>
<p><b class=pass>{run['passed']} passed</b> · <b class=fail>{run['failed']} failed</b> · {run['total']} total</p>
<table><tr><th>Result</th><th>Test</th><th>Time</th><th>Runs</th><th></th><th>Failure</th></tr>
{''.join(rows)}</table>
<p><a href="../index.html">All commits</a></p>"""
    path.write_text(body, encoding="utf-8")


def write_index(out):
    runs = sorted(
        (json.loads(p.read_text(encoding="utf-8")) for p in out.glob("*/run.json")),
        key=lambda r: r["when"],
    )
    rows, previous = [], None
    for run in runs:
        failing = set(run["failing"])
        delta = ""
        if previous is not None:
            new = sorted(failing - set(previous["failing"]))
            fixed = sorted(set(previous["failing"]) - failing)
            if new:
                delta += "<div class=fail>new failures: " + ", ".join(html.escape(n) for n in new[:8]) + (" …" if len(new) > 8 else "") + "</div>"
            if fixed:
                delta += "<div class=pass>fixed: " + ", ".join(html.escape(n) for n in fixed[:8]) + (" …" if len(fixed) > 8 else "") + "</div>"
        pct = 100 * run["passed"] / max(1, run["total"])
        rows.append(
            f"<tr><td><a href='{run['dir']}/report.html'><code>{html.escape(run['commit'])}</code></a></td>"
            f"<td>{run['when']}</td><td>{html.escape(run['subject'])}</td>"
            f"<td class=pass>{run['passed']}</td><td class=fail>{run['failed']}</td><td>{run['total']}</td>"
            f"<td><div class=bar><i style='width:{pct:.1f}%'></i></div> {pct:.1f}%</td><td>{delta}</td></tr>"
        )
        previous = run
    points = [100 * r["passed"] / max(1, r["total"]) for r in runs]
    spark = ""
    if len(points) > 1:
        lo = min(points + [100.0]) - 1
        width, height = 600, 80
        coords = " ".join(
            f"{i * width / (len(points) - 1):.1f},{height - (p - lo) * height / (100.0 - lo + 1e-9):.1f}"
            for i, p in enumerate(points)
        )
        spark = f"<svg width={width} height={height + 4} style='background:#1b232b;border-radius:4px'><polyline fill=none stroke='#3fb950' stroke-width=2 points='{coords}'/></svg>"
    page = f"""<!doctype html><meta charset=utf-8><title>Fork GameTest progress</title><style>{CSS}</style>
<h1>GameTest progress per commit</h1>{spark}
<table><tr><th>Commit</th><th>When</th><th>Change</th><th>Pass</th><th>Fail</th><th>Total</th><th>Rate</th><th>Since previous run</th></tr>
{''.join(reversed(rows))}</table>"""
    (out / "index.html").write_text(page, encoding="utf-8")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", default=str(REPO / "gametest-reports"))
    parser.add_argument("--volume", default="pk-target", help="Docker volume that holds the built server")
    parser.add_argument("--binary", default="/target/debug/pumpkin")
    parser.add_argument("--selector", default="", help="GameTest selector; empty runs everything")
    parser.add_argument("--xml", help="archive this existing report.xml instead of running the tests")
    parser.add_argument("--rebuild-index", action="store_true")
    args = parser.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    if args.rebuild_index:
        write_index(out)
        return 0

    with tempfile.TemporaryDirectory() as workdir:
        xml_path = Path(args.xml) if args.xml else run_tests(args.volume, args.binary, args.selector, workdir)
        if not xml_path.exists():
            print("No report.xml was written; the test run did not finish.", file=sys.stderr)
            return 1
        tests = parse_report(xml_path)
        now = datetime.datetime.now()
        commit = git("rev-parse", "--short", "HEAD") or "unknown"
        dirty = bool(git("status", "--porcelain"))
        run = {
            "commit": commit + ("+wip" if dirty else ""),
            "subject": git("log", "-1", "--format=%s"),
            "when": now.strftime("%Y-%m-%d %H:%M:%S"),
            "dirty": dirty,
            "total": len(tests),
            "failed": sum(t["failed"] for t in tests),
            "passed": sum(not t["failed"] for t in tests),
            "failing": sorted(t["name"] for t in tests if t["failed"]),
        }
        directory = out / f"{now.strftime('%Y%m%d-%H%M%S')}_{run['commit']}"
        directory.mkdir(parents=True)
        run["dir"] = directory.name
        shutil.copy(xml_path, directory / "report.xml")
        (directory / "run.json").write_text(json.dumps(run, indent=2), encoding="utf-8")
        write_run_html(run, tests, directory / "report.html")
    write_index(out)
    print(f"{run['passed']}/{run['total']} passed -> {directory / 'report.html'}")
    print(f"History: {out / 'index.html'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
