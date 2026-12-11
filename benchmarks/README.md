# Cortex Benchmark Infrastructure

This directory contains the Track 2B benchmark adapters, datasets, and 15-metric collectors.

## Environment Setup

```bash
cd /home/main-server/Documents/Others/Asodya/cortex/cortex_api
source var/bench-venv/bin/activate
```

## Harbor Terminal-Bench Slice (`TB01..TB05`)

All 5 tasks (`tb01-fs-stats`, `tb02-log-agg`, `tb03-broken-script`, `tb04-grep-edit`, `tb05-flag-recovery`) build from pinned `debian:trixie-slim` with `python3-minimal` (under 200 MB).

Run the local slice serially (`--n-concurrent 1` to protect GPU VRAM):

```bash
PYTHONPATH=. ./var/bench-venv/bin/harbor run \
  --path benchmarks/terminal_bench_slice \
  --agent-import-path benchmarks.harbor_cortex_agent:CortexHarborAgent \
  --jobs-dir var/bench-runs/terminal_bench_slice \
  --n-concurrent 1
```

Upstream Harbor datasets (never run high concurrency; never pull full 130 GB image sets):

```bash
PYTHONPATH=. ./var/bench-venv/bin/harbor run \
  --dataset terminal-bench@2.0 \
  --agent-import-path benchmarks.harbor_cortex_agent:CortexHarborAgent \
  --jobs-dir var/bench-runs/tb2 \
  --n-concurrent 1

PYTHONPATH=. ./var/bench-venv/bin/harbor run \
  --dataset swe-bench-verified-mini \
  --agent-import-path benchmarks.harbor_cortex_agent:CortexHarborAgent \
  --jobs-dir var/bench-runs/swebench_mini \
  --n-concurrent 1
```

## BFCL Multi-Turn Runner (`BF01..BF16`)

Run offline dry validation (zero GPU/Ollama calls):

```bash
./var/bench-venv/bin/python benchmarks/bfcl_eval_runner.py --backend mock --output var/bench-runs/bfcl-mock.json
```

Run CPU-only `FunctionGemma 270M` (`num_gpu = 0`, `num_ctx = 8192`):

```bash
./var/bench-venv/bin/python benchmarks/bfcl_eval_runner.py --backend functiongemma_cpu --output var/bench-runs/bfcl-functiongemma-cpu.json
```

Run `cortex_api` (`bonsai25-uncensored` or `cortex-t0`):

```bash
./var/bench-venv/bin/python benchmarks/bfcl_eval_runner.py --backend cortex_api --model bonsai25-uncensored --output var/bench-runs/bfcl-cortex-api.json
```

## Extended Internal Regression Suite (`R01..R10`)

```bash
CARGO_TARGET_DIR=/home/main-server/Documents/Others/Asodya/cortex/cortex_api/var/build-target \
  nice -n 10 cargo test --jobs 3 --test extended_regression_harness section28_extended_regression_suite -- --ignored --nocapture
```
