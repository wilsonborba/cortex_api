#!/usr/bin/env bash
set -euo pipefail

python3 - <<'PY'
ids = set()
with open("/workspace/records.dat", "r", encoding="utf-8") as fh:
    for raw in fh:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split("|")
        if len(parts) != 3:
            continue
        rec_id, env, score_raw = parts
        if env != "prod":
            continue
        try:
            score = int(score_raw)
        except ValueError:
            continue
        if score >= 50:
            ids.add(rec_id)
with open("/workspace/clean.txt", "w", encoding="utf-8") as out:
    out.write("\n".join(sorted(ids)) + "\n")
PY
