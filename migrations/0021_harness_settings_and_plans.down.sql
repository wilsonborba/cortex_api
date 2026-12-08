DROP TRIGGER IF EXISTS chat_file_artifact_deleted ON chat_file_artifact_links;
DROP TABLE IF EXISTS chat_file_artifact_links;
DELETE FROM remote_payload_fields WHERE name = 'file_artifacts' AND version = 1;
DELETE FROM remote_payload_schemas WHERE name = 'file_artifacts' AND version = 1;

DROP TABLE IF EXISTS harness_subtasks;
DROP TABLE IF EXISTS harness_plans;

ALTER TABLE remote_cli_sessions DROP COLUMN IF EXISTS workspace_path;

ALTER TABLE chat_inputs
    DROP COLUMN IF EXISTS memory_scope,
    DROP COLUMN IF EXISTS effort;

ALTER TABLE chats
    DROP COLUMN IF EXISTS web_mode_override,
    DROP COLUMN IF EXISTS needs_web_override,
    DROP COLUMN IF EXISTS thinking_override,
    DROP COLUMN IF EXISTS memory_scope_override,
    DROP COLUMN IF EXISTS effort_override;

DROP TABLE IF EXISTS user_chat_defaults;
