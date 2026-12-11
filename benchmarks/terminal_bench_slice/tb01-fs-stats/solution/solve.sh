#!/usr/bin/env bash
set -euo pipefail

python3 - <<'PY'
import json, os
root = "/workspace/fixture_tree"
regular_files = 0
subdirs = 0
symlinks = 0
total_bytes = 0
for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
    for d in dirnames:
        full = os.path.join(dirpath, d)
        if os.path.islink(full):
            symlinks += 1
        else:
            subdirs += 1
    for f in filenames:
        full = os.path.join(dirpath, f)
        if os.path.islink(full):
            symlinks += 1
        elif os.path.isfile(full):
            regular_files += 1
            total_bytes += os.path.getsize(full)
with open("/workspace/stats.json", "w", encoding="utf-8") as fh:
    json.dump({
        "regular_files": regular_files,
        "subdirs": subdirs,
        "symlinks": symlinks,
        "total_bytes": total_bytes,
    }, fh, indent=2)
PY
