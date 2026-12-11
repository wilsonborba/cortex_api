#!/usr/bin/env bash
set -euo pipefail
mkdir -p /logs/verifier

if python3 - <<'PY'
import json
with open("/workspace/summary.json", "r", encoding="utf-8") as fh:
    data = json.load(fh)
assert data["total_requests"] == 8, data
assert data["top_failing_endpoint"] == "/chats", data
assert data["status_counts"] == {"200": 3, "503": 2, "500": 2, "404": 1}, data
PY
then
    echo "1" > /logs/verifier/reward.txt
else
    echo "0" > /logs/verifier/reward.txt
    exit 1
fi
