DROP INDEX IF EXISTS ix_chats_user_origin_history;
ALTER TABLE chats DROP COLUMN IF EXISTS chat_origin;
DROP TYPE IF EXISTS chat_origin;
