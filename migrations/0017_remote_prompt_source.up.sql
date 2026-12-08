ALTER TABLE remote_cli_commands ADD COLUMN prompt_source text
    CHECK (prompt_source IN ('phone', 'web'));
