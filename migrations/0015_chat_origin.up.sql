CREATE TYPE chat_origin AS ENUM ('web', 'cli');

ALTER TABLE chats
    ADD COLUMN chat_origin chat_origin NOT NULL DEFAULT 'web';

-- A child conversation has a typed persisted relationship to its originating
-- remote agent run. Parent chat bindings are not origin evidence.
UPDATE chats AS c
SET chat_origin = 'cli'
WHERE EXISTS (
    SELECT 1
    FROM remote_cli_children AS child
    JOIN remote_cli_sessions AS remote_session USING (session_id)
    WHERE child.child_chat_session_id = c.session_id
      AND remote_session.owner_user = c.user_id
      AND c.app_id = 'cortex'
);

CREATE INDEX ix_chats_user_origin_history
    ON chats(user_id, chat_origin, is_pinned DESC, updated_at DESC, session_id DESC);
