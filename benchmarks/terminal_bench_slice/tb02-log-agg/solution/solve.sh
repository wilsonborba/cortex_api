#!/usr/bin/env bash
set -euo pipefail

python3 - <<'PY'
import collections, glob, json
status_counts = collections.Counter()
failures = collections.Counter()
total = 0
for path in sorted(glob.glob("/workspace/logs/*.log")):
    with open(path, "r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            row = json.loads(line)
            st = int(row["status"])
            status_counts[str(st)] += 1
            total += 1
            if st >= 500:
                failures[row["endpoint"]] += 1
top_ep = failures.most_common(1)[0][0]
with open("/workspace/summary.json", "w", encoding="utf-8") as fh:
    json.dump({
        "status_counts": dict(status_counts),
        "top_failing_endpoint": top_ep,
        "total_requests": total,
    }, fh, indent=2)
PY
