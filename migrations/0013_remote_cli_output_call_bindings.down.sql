DO $migration$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM remote_cli_output_call_bindings
        WHERE disposition NOT IN ('denied', 'expired')
    ) THEN
        RAISE EXCEPTION 'refusing to remove output/call execution history while an effect may be unresolved';
    END IF;
END
$migration$;

DROP TABLE IF EXISTS remote_cli_output_call_bindings;
