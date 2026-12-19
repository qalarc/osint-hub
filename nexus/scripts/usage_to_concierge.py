#!/usr/bin/env python3
"""usage_to_concierge.py — deliver NEXUS usage events to the concierge hub.

Tails nexus/data/usage-events.jsonl and inserts each row into the concierge
hub's events table (~/.local/share/concierge-hub/hub.db) so lookups surface
in the concierge event feed (source='nexus').

Run: systemd user service nexus-usage-deliver.service (Restart=always).
"""
import json
import sqlite3
import sys
import time
from pathlib import Path

JSONL = Path.home() / "projects/GLM_projects/investigation/qalarc_osint/nexus/data/usage-events.jsonl"
HUB_DB = Path.home() / ".local/share/concierge-hub/hub.db"
POS = Path("/tmp/nexus-usage-deliver.pos")


def process(rows):
    conn = sqlite3.connect(HUB_DB, timeout=5)
    try:
        conn.execute("PRAGMA busy_timeout=3000")
        for row in rows:
            conn.execute(
                "INSERT INTO events (ts, source, kind, severity, message, meta_json) "
                "VALUES (?, 'nexus', ?, 'info', ?, ?)",
                (
                    int(time.time()),  # hub events are epoch SECONDS; milliseconds broke every "ago"
                    f"osint-{row.get('kind', 'event')}",
                    f"🔍 {row.get('detail', '')}",
                    json.dumps({"session_hash": row.get("session_hash", ""), "ts": row.get("ts", "")}),
                ),
            )
        conn.commit()
    finally:
        conn.close()


def main():
    if not HUB_DB.exists():
        print(f"hub db missing: {HUB_DB}", file=sys.stderr)
        sys.exit(1)
    pos = 0
    if POS.exists() and JSONL.exists():
        try:
            pos = int(POS.read_text().strip())
        except ValueError:
            pos = 0
    while True:
        if JSONL.exists():
            size = JSONL.stat().st_size
            if size < pos:
                pos = 0
            if size > pos:
                with open(JSONL, "r", errors="replace") as f:
                    f.seek(pos)
                    lines = [l for l in f.read().splitlines() if l.strip()]
                    pos = f.tell()
                rows = []
                for l in lines:
                    try:
                        rows.append(json.loads(l))
                    except json.JSONDecodeError:
                        pass
                if rows:
                    try:
                        process(rows)
                    except sqlite3.OperationalError as e:
                        print(f"hub db busy: {e}", file=sys.stderr)
                        pos = pos - sum(len(l) + 1 for l in lines)
                POS.write_text(str(pos))
        time.sleep(5)


if __name__ == "__main__":
    main()
