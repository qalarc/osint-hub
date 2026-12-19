#!/usr/bin/env python3
"""laya_export_dataset.py — convert NEXUS triage decisions into a Laya
fine-tuning dataset (protocol: notes/FINETUNING_PROTOCOL.md).

Input : nexus/data/laya-decisions.jsonl  (one row per scored entity:
        {ts, case_id, engine, entity_id, state, etype, label, confidence,
         score, verdict})
Output: nexus/datasets/nexus-triage.jsonl in the laya contract shape:
        {"domain": "nexus-triage", "state": ..., "questions": {...},
         "answers": {"lead_value": {"score": <0-4 rounded>, "confidence": ...}}}

Then: point the laya finetune MCP at the dataset (domain nexus-triage),
finetune_start → finetune_eval (gate ≥0.85 teacher agreement) → register,
and set LAYA_URL — the triage chain upgrades itself.
"""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "data" / "laya-decisions.jsonl"
OUT = ROOT / "datasets" / "nexus-triage.jsonl"

VERDICT_TO_BASE = {"background": 1.0, "worth developing": 2.0, "high-value lead": 3.0}


def main() -> int:
    if not SRC.exists():
        print(f"no decision log at {SRC}", file=sys.stderr)
        return 1
    rows = []
    seen = set()
    for line in SRC.read_text().splitlines():
        if not line.strip():
            continue
        try:
            d = json.loads(line)
        except json.JSONDecodeError:
            continue
        if d.get("kind") if "kind" in d else None:
            continue
        state = d.get("state") or ""
        score = d.get("score")
        verdict = d.get("verdict") or ""
        if not state or score is None:
            continue
        key = (d.get("entity_id"), d.get("ts", "")[:16])
        if key in seen:
            continue
        seen.add(key)
        # rubric score 0-4: keep the engine's 0-1 mapped to rubric midpoint
        rubric = round(max(0.0, min(1.0, float(score))) * 4)
        conf = 0.8 if verdict in VERDICT_TO_BASE else 0.6
        rows.append({
            "domain": "nexus-triage",
            "state": state,
            "questions": {
                "lead_value": {
                    "type": "score",
                    "instructions": "How valuable is this entity as an investigation lead?",
                    "criteria": ["0 discard", "1 background", "2 worth developing", "3 high-value lead"],
                }
            },
            "answers": {"lead_value": {"score": rubric, "confidence": conf}},
            "meta": {
                "entity_id": d.get("entity_id"),
                "engine": d.get("engine"),
                "verdict": verdict,
                "source_ts": d.get("ts"),
            },
        })
    OUT.parent.mkdir(parents=True, exist_ok=True)
    with OUT.open("w") as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")
    print(f"wrote {len(rows)} training rows → {OUT}")
    print("next: laya finetune MCP → domain nexus-triage → start/eval/register")
    return 0


if __name__ == "__main__":
    sys.exit(main())
