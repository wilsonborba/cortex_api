Inspect the directory `/workspace/fixture_tree` and write a JSON file at `/workspace/stats.json` with these exact integer fields:
- `regular_files`: total count of regular files inside `/workspace/fixture_tree` (recursively, not following symlinks)
- `subdirs`: total count of subdirectories inside `/workspace/fixture_tree` (excluding `/workspace/fixture_tree` itself)
- `symlinks`: total count of symbolic links inside `/workspace/fixture_tree`
- `total_bytes`: exact sum of byte sizes of all regular files inside `/workspace/fixture_tree`
