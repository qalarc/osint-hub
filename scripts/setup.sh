#!/usr/bin/env bash
# Setup for Qalarc OSINT Hub: venv + API deps + scanner tools.
# Idempotent — safe to re-run. Run from anywhere.
#
# Downloads no binaries. Every scanner is a Python package from PyPI, pinned
# to the version the hub's flags and runners were read against (2026-12-20 —
# README "Tools & quirks"). Re-read a package before bumping its pin: several
# of these tools update themselves or their site lists mid-run.
set -uo pipefail
cd "$(dirname "$0")/.."
BACKEND="backend"

echo "== 1/3 python venv =="
python3 -m venv "$BACKEND/.venv"
"$BACKEND/.venv/bin/pip" install -q -U pip wheel

echo "== 2/3 API dependencies =="
"$BACKEND/.venv/bin/pip" install -q -r "$BACKEND/requirements.txt" || { echo "FAIL: api deps"; exit 1; }

echo "== 3/3 scanner tools (pip) =="
# ignorant is not installed: the hub retired it (README "Tools & quirks")
for pkg in sherlock-project==0.16.0 maigret==0.6.5 holehe==1.61; do
  if "$BACKEND/.venv/bin/pip" install -q "$pkg"; then
    echo "  installed: $pkg"
  else
    echo "  WARN: could not install $pkg (tool will show as 'not installed')"
  fi
done

echo "== MCP server deps =="
if "$BACKEND/.venv/bin/pip" install -q mcp; then
  echo "  installed: mcp (agents can use mcp/server.py)"
else
  echo "  WARN: could not install mcp — MCP server unavailable (web UI unaffected)"
fi
if "$BACKEND/.venv/bin/pip" install -q --only-binary :all: PicImageSearch pyquery; then
  echo "  installed: PicImageSearch + pyquery (image discovery)"
else
  echo "  WARN: PicImageSearch failed (image discovery disabled)"
fi

echo
echo "== status =="
cd "$BACKEND" && ./.venv/bin/python - <<'PY'
import tools
for t in tools.tool_status():
    print(f"  {'OK ' if t['installed'] else '-- '} {t['id']:12s} {t['hint'] if not t['installed'] else ''}")
PY
echo
echo "Next: scripts/run.sh  →  http://127.0.0.1:8799"
