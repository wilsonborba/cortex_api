#!/usr/bin/env bash
set -euo pipefail
mkdir -p /logs/verifier

if python3 - <<'PY'
lines = [
    line.strip()
    for line in open("/workspace/clean.txt", "r", encoding="utf-8").read().splitlines()
    if line.strip()
]
assert lines == ["svc-alpha", "svc-bravo", "svc-echo", "svc-zulu"], f"got {lines}"
PY
then
    echo "1" > /logs/verifier/reward.txt
else
    echo "0" > /logs/verifier/reward.txt
    exit 1
fi
