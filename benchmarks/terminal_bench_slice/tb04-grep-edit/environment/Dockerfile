FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

RUN apt-get update \
    && apt-get install -y --no-install-recommends python3-minimal \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace
RUN mkdir -p /workspace/services \
    && printf 'name = "alpha"\ntimeout_ms = 250\ncache_lock = "redis-primary"\n' > /workspace/services/alpha.toml \
    && printf 'name = "beta"\ntimeout_ms = 250\ncache_lock = "redis-replica"\n' > /workspace/services/beta.toml \
    && printf 'Legacy archive note: cache_lock timeout_ms = 250 must remain unchanged in notes.txt\n' > /workspace/services/notes.txt \
    && cat <<'PY' > /workspace/router.py
import glob, sys, tomllib

def load_routes():
    routes = []
    for path in sorted(glob.glob("/workspace/services/*.toml")):
        with open(path, "rb") as fh:
            cfg = tomllib.load(fh)
        routes.append((cfg["name"], cfg["timeout_ms"], cfg["cache_lock"]))
    return routes

if "--check" in sys.argv:
    items = load_routes()
    assert len(items) == 2
    for name, timeout_ms, pool in items:
        assert timeout_ms == 1500, f"{name} timeout_ms={timeout_ms}"
        assert pool.startswith("redis-"), f"{name} pool={pool}"
    print("ROUTER_CONFIG_OK")
PY
