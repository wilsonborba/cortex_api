Fix the bugs in `/workspace/calc.py` (without altering `/workspace/app_checks.py`) so that running `python3 /workspace/app_checks.py` prints `ALL_CHECKS_PASSED` and exits with code 0.
Specifically:
1. Fix the missing colon syntax error in `weighted_mean`.
2. Return floating-point division instead of integer floor division (`//`).
3. Return `0.0` cleanly when `pairs` is empty or total weight is `0`.
