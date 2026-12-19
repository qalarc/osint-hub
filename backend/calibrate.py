"""Soft-404 control calibration — keeps hits.SOFT_HOSTS_SEED honest.

A soft-404 site is a property of the site, not of the username: it answers
"found" for a handle nobody owns. So every username scan schedules a control
probe (both username tools against a random handle) at most once per
OSINT_SOFT_TTL seconds, off the job's critical path. Hosts the controls flag
are merged with the seed and persisted to data/soft_sites.json.

Endpoints: GET /api/soft-sites (view) · POST /api/calibrate (force a run now).
"""

from __future__ import annotations

import json
import secrets
import string
import threading
import time

import hits

_lock = threading.Lock()  # one calibration at a time
_running = False


def _runs() -> list[dict]:
    try:
        runs = json.loads(hits.SOFT_FILE.read_text()).get("runs", [])
        return runs[-4:] if isinstance(runs, list) else []
    except (OSError, ValueError):
        return []


def status() -> dict:
    runs = _runs()
    return {
        "soft_hosts": sorted(hits.soft_hosts()),
        "runs": [
            {k: run.get(k) for k in ("ts", "control", "hosts", "sites", "errors")}
            for run in runs
        ],
        "running": _running,
        "ttl_s": hits.CALIBRATE_TTL,
        "stale": is_stale(),
    }


def is_stale() -> bool:
    runs = _runs()
    return not runs or time.time() - float(runs[-1].get("ts", 0)) > hits.CALIBRATE_TTL


def run(manager) -> dict | None:
    """Blocking control probe. Returns the run record (None when already running)."""
    global _running
    with _lock:
        if _running:
            return None
        _running = True
    try:
        return _run_locked(manager)
    finally:
        _running = False


def _busy() -> bool:
    with _lock:
        return _running


def maybe_run(manager) -> bool:
    """Spawn the control probe in a daemon thread when the calibration is stale."""
    if not is_stale():
        return False
    return spawn(manager)


def maybe_run_force(manager) -> bool:
    """Spawn the control probe now (POST /api/calibrate); False when one is running."""
    return spawn(manager)


def spawn(manager) -> bool:
    if _busy():
        return False

    def go():
        try:
            run(manager)
        except Exception:  # calibration is best-effort; never surface on a job
            pass

    threading.Thread(target=go, name="soft-calibrate", daemon=True).start()
    return True


def _run_locked(manager) -> dict:
    import jobs
    import tools

    control = "z" + "".join(secrets.choice(string.ascii_lowercase + string.digits) for _ in range(9))
    job = jobs.Job("username", control, ["sherlock", "maigret"], {"timeout": 10})
    record: dict = {"ts": time.time(), "control": control, "hosts": {}, "sites": {}, "errors": {}}
    for res in job.results:
        tool = res["tool"]
        try:
            manager._run_tool(job, res)
        except Exception as exc:  # noqa: BLE001 — a missing tool just leaves the seed in charge
            record["errors"][tool] = f"{type(exc).__name__}: {exc}"
            continue
        hosts = sorted(
            {hits.host_of(i["url"]) for i in res["found"] if i.get("url")}
        )
        sites = sorted({str(i["site"]).lower() for i in res["found"] if not i.get("url")})
        if hosts:
            record["hosts"][tool] = hosts
        if sites:
            record["sites"][tool] = sites
    runs = _runs() + [record]
    try:
        hits.SOFT_FILE.parent.mkdir(parents=True, exist_ok=True)
        hits.SOFT_FILE.write_text(json.dumps({"runs": runs}, indent=1))
    except OSError:
        pass
    return record
