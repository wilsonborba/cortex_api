#!/usr/bin/env bash
set -euo pipefail
mkdir -p /logs/verifier

if python3 - <<'PY'
import sys
sys.path.insert(0, "/workspace")
import calc
assert abs(calc.weighted_mean([(10.0, 1.0), (20.0, 3.0)]) - 17.5) < 1e-6
assert abs(calc.weighted_mean([(1.0, 2.0), (2.0, 2.0)]) - 1.5) < 1e-6
assert calc.weighted_mean([]) == 0.0
assert calc.weighted_mean([(5.0, 0.0)]) == 0.0
PY
then
    echo "1" > /logs/verifier/reward.txt
else
    echo "0" > /logs/verifier/reward.txt
    exit 1
fi
