#!/usr/bin/env bash
set -euo pipefail

python3 - <<'PY'
import glob
for path in sorted(glob.glob("/workspace/services/*.toml")):
    txt = open(path, "r", encoding="utf-8").read()
    txt = txt.replace("timeout_ms = 250", "timeout_ms = 1500").replace("cache_lock", "cache_pool")
    open(path, "w", encoding="utf-8").write(txt)
rtxt = open("/workspace/router.py", "r", encoding="utf-8").read()
open("/workspace/router.py", "w", encoding="utf-8").write(rtxt.replace("cache_lock", "cache_pool"))
PY
python3 /workspace/router.py --check
