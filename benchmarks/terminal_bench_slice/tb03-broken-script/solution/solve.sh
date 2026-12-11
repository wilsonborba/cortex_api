#!/usr/bin/env bash
set -euo pipefail

cat <<'PY' > /workspace/calc.py
def weighted_mean(pairs):
    total_w = sum(w for _, w in pairs)
    if total_w == 0:
        return 0.0
    return float(sum(v * w for v, w in pairs)) / float(total_w)
PY
python3 /workspace/app_checks.py
