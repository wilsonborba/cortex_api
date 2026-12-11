#!/usr/bin/env bash
set -euo pipefail
mkdir -p /logs/verifier

if python3 - <<'PY'
import json
with open("/workspace/stats.json", "r", encoding="utf-8") as fh:
    data = json.load(fh)
# root.txt (10) + a1.dat (10) + a2.dat (13) + b1.bin (9) + n1.txt (15) = 57 bytes
assert data == {
    "regular_files": 5,
    "subdirs": 3,
    "symlinks": 1,
    "total_bytes": 57,
}, f"unexpected stats: {data}"
PY
then
    echo "1" > /logs/verifier/reward.txt
else
    echo "0" > /logs/verifier/reward.txt
    exit 1
fi
