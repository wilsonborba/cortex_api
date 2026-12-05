ALTER TABLE remote_cli_events
    ADD COLUMN command_catalog jsonb
    CHECK (command_catalog IS NULL OR jsonb_typeof(command_catalog) = 'object'),
    ADD COLUMN command_result jsonb
    CHECK (command_result IS NULL OR jsonb_typeof(command_result) = 'object');
