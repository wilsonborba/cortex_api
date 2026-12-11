FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

RUN apt-get update \
    && apt-get install -y --no-install-recommends python3-minimal \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
RUN cat <<'PY' > /workspace/calc.py
def weighted_mean(pairs)
    total_w = sum(w for _, w in pairs)
    return sum(v * w for v, w in pairs) // total_w
PY
RUN cat <<'PY' > /workspace/app_checks.py
import calc
assert abs(calc.weighted_mean([(10.0, 1.0), (20.0, 3.0)]) - 17.5) < 1e-6
assert abs(calc.weighted_mean([(1.0, 2.0), (2.0, 2.0)]) - 1.5) < 1e-6
assert calc.weighted_mean([]) == 0.0
assert calc.weighted_mean([(5.0, 0.0)]) == 0.0
print("ALL_CHECKS_PASSED")
PY
