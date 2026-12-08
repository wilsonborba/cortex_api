-- Deployment precondition: stop every old Cortex API writer before this
-- backfill, keep it stopped through migration commit, then start the new binary.
LOCK TABLE remote_cli_output_actions IN SHARE ROW EXCLUSIVE MODE;
LOCK TABLE remote_cli_children IN SHARE ROW EXCLUSIVE MODE;

CREATE TABLE remote_cli_output_call_bindings (
    output_id uuid NOT NULL REFERENCES chat_outputs(output_id) ON DELETE CASCADE,
    call_id uuid NOT NULL,
    session_id uuid NOT NULL,
    operation_kind text NOT NULL CHECK (operation_kind IN ('invoke_subagent', 'replace_file_content', 'run_command')),
    binding_digest text CHECK (binding_digest IS NULL OR binding_digest ~ '^[0-9a-f]{64}$'),
    disposition text NOT NULL CHECK (disposition IN (
        'reserved', 'approved', 'denied', 'cancelled', 'expired',
        'claimed', 'running', 'completed', 'failed', 'unknown'
    )),
    created_at timestamptz NOT NULL,
    PRIMARY KEY (output_id, call_id)
);

CREATE INDEX ix_remote_cli_output_call_bindings_session
    ON remote_cli_output_call_bindings(session_id, output_id);

DO $migration$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM remote_cli_children c
        LEFT JOIN chat_outputs o ON o.output_id = c.parent_output_id
        WHERE c.parent_output_id IS NOT NULL
          AND c.parent_call_id IS NOT NULL
          AND o.output_id IS NULL
    ) THEN
        RAISE EXCEPTION 'bound child output references a missing parent output; manual reconciliation required';
    END IF;
    IF EXISTS (
        SELECT output_id, call_id
        FROM (
            SELECT output_id, call_id FROM remote_cli_output_actions
            UNION ALL
            SELECT parent_output_id AS output_id, parent_call_id AS call_id
            FROM remote_cli_children
            WHERE parent_output_id IS NOT NULL AND parent_call_id IS NOT NULL
        ) AS legacy_bindings
        GROUP BY output_id, call_id
        HAVING count(*) > 1
    ) THEN
        RAISE EXCEPTION 'conflicting output/call effect bindings require manual reconciliation';
    END IF;
END
$migration$;

INSERT INTO remote_cli_output_call_bindings (
    output_id, call_id, session_id, operation_kind, binding_digest, disposition, created_at
)
SELECT output_id, call_id, session_id, tool_name, action_digest,
       CASE
           WHEN claimed_at IS NOT NULL THEN 'claimed'
           WHEN cancelled_at IS NOT NULL THEN 'cancelled'
           WHEN approved IS TRUE THEN 'approved'
           WHEN approved IS FALSE THEN 'denied'
           WHEN expires_at <= now() THEN 'expired'
           ELSE 'reserved'
       END,
       created_at
FROM remote_cli_output_actions
UNION ALL
SELECT parent_output_id, parent_call_id, session_id, 'invoke_subagent', NULL,
       CASE status
           WHEN 'queued' THEN 'reserved'
           WHEN 'running' THEN 'running'
           WHEN 'completed' THEN 'completed'
           WHEN 'failed' THEN 'failed'
           WHEN 'cancelled' THEN 'cancelled'
       END,
       created_at
FROM remote_cli_children
WHERE parent_output_id IS NOT NULL AND parent_call_id IS NOT NULL;
