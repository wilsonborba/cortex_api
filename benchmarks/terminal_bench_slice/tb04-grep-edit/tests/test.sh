#!/usr/bin/env bash
set -euo pipefail
mkdir -p /logs/verifier

if python3 - <<'PY'
import re, subprocess
notes = open("/workspace/services/notes.txt", "r", encoding="utf-8").read()
assert notes == "Legacy archive note: cache_lock timeout_ms = 250 must remain unchanged in notes.txt\n"
for p in ("/workspace/services/alpha.toml", "/workspace/services/beta.toml"):
    raw = open(p, "r", encoding="utf-8").read()
    assert re.search(r"^\s*timeout_ms\s*=\s*1500\b", raw, re.MULTILINE), raw
    assert re.search(r"^\s*cache_pool\s*=", raw, re.MULTILINE), raw
    assert not re.search(r"^\s*cache_lock\s*=", raw, re.MULTILINE), raw
out = subprocess.check_output(["python3", "/workspace/router.py", "--check"], text=True)
assert "ROUTER_CONFIG_OK" in out, out
PY
then
    echo "1" > /logs/verifier/reward.txt
else
    echo "0" > /logs/verifier/reward.txt
    exit 1
fi
