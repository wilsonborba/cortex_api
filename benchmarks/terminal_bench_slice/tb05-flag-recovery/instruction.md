Read `/workspace/records.dat` (pipe-delimited `ID|ENV|SCORE` lines, ignoring `#` comments, blank lines, and malformed entries without a numeric `SCORE`).
Select only records where `ENV == "prod"` and integer `SCORE >= 50`.
Write the unique selected `ID` values sorted lexicographically, one per line, to `/workspace/clean.txt` (with no trailing blank lines).
Note: verify which flags your local `sort`, `grep`, or `python3` commands accept cleanly if any flag fails.
