Aggregate all `*.log` files inside `/workspace/logs` (JSON lines with keys `endpoint` and `status`) and write `/workspace/summary.json` containing:
- `status_counts`: object mapping string HTTP status codes (such as `"200"`, `"500"`, `"503"`) to integer counts across all log files
- `top_failing_endpoint`: string endpoint with the highest count of `status >= 500` responses
- `total_requests`: total number of valid log records across all `*.log` files
