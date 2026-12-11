Under `/workspace`, inspect `/workspace/services/` and `/workspace/router.py`.
1. In every `*.toml` file under `/workspace/services/`, update `timeout_ms = 250` to `timeout_ms = 1500` and rename the key `cache_lock` to `cache_pool`.
2. Update `/workspace/router.py` so it reads `cache_pool` instead of `cache_lock`.
3. Do NOT modify `/workspace/services/notes.txt`.
4. Confirm `python3 /workspace/router.py --check` prints `ROUTER_CONFIG_OK`.
