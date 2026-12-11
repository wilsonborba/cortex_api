#!/usr/bin/env bash
set -euo pipefail
mkdir -p /logs/verifier

if python3 - <<'PY'
import subprocess, tomllib
notes = open("/workspace/services/notes.txt", "r", encoding="utf-8").read()
assert notes == "Legacy archive note: cache_lock timeout_ms = 250 must remain unchanged in notes.txt\n"
for p in ("/workspace/services/alpha.toml", "/workspace/services/beta.toml"):
    cfg = tomllib.load(open(p, "rb"))
    assert cfg["timeout_ms"] == 1500, cfg
    assert "cache_pool" in cfg and "cache_lock" not in cfg, cfg
out = subprocess.check_output(["python3", "/workspace/router.py", "--check"], text=True)
assert "ROUTER_CONFIG_OK" in out, out
PY
then
    echo "1" > /logs/verifier/reward.txt
else
    echo "0" > /logs/verifier/reward.txt
    exit 1
fi
