ALTER TABLE remote_cli_sessions
    ADD COLUMN chat_session_id uuid REFERENCES chats(session_id) ON DELETE SET NULL;

ALTER TABLE remote_cli_events
    ADD COLUMN progress_details jsonb
    CHECK (progress_details IS NULL OR jsonb_typeof(progress_details) = 'object');

ALTER TABLE chats
    ADD COLUMN is_agent_child boolean NOT NULL DEFAULT false;

ALTER TABLE chats
    ADD COLUMN remote_shared_at timestamptz;

-- This is durable classification only for currently verifiable typed child
-- links. Older child links already purged with their Remote session remain
-- ambiguous and are intentionally not inferred.
UPDATE chats AS c
SET is_agent_child = true
WHERE EXISTS (
    SELECT 1
    FROM remote_cli_children AS child
    JOIN remote_cli_sessions AS remote_session USING (session_id)
    WHERE child.child_chat_session_id = c.session_id
      AND remote_session.owner_user = c.user_id
      AND c.app_id = 'cortex'
);

CREATE INDEX ix_remote_cli_sessions_chat
    ON remote_cli_sessions(chat_session_id)
    WHERE chat_session_id IS NOT NULL;
