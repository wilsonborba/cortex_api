DROP INDEX IF EXISTS ix_remote_cli_sessions_chat;
ALTER TABLE remote_cli_events DROP COLUMN IF EXISTS progress_details;
ALTER TABLE chats DROP COLUMN IF EXISTS remote_shared_at;
ALTER TABLE chats DROP COLUMN IF EXISTS is_agent_child;
ALTER TABLE remote_cli_sessions DROP COLUMN IF EXISTS chat_session_id;
