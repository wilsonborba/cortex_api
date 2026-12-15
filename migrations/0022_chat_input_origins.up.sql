-- Durable, verified remote provenance survives Remote session cleanup.
CREATE TABLE chat_input_origins (
    input_id uuid PRIMARY KEY REFERENCES chat_inputs(input_id) ON DELETE CASCADE,
    origin text NOT NULL CHECK (origin IN ('phone', 'web'))
);
INSERT INTO chat_input_origins(input_id, origin)
SELECT DISTINCT ON (i.input_id) i.input_id, command.prompt_source
FROM chat_inputs i
JOIN chats chat USING(session_id)
JOIN chat_outputs output USING(input_id, session_id)
JOIN remote_cli_events event ON event.turn_id=output.output_id::text
    AND event.kind='progress' AND event.stage='accept' AND event.status='started'
JOIN remote_cli_sessions remote ON remote.session_id=event.session_id
    AND remote.owner_user=chat.user_id AND remote.chat_session_id=chat.session_id
JOIN remote_cli_commands command ON command.session_id=event.session_id
    AND command.seq=event.command_id AND command.kind='prompt'
    AND command.prompt_text=i.text AND command.prompt_source IN ('phone','web')
ORDER BY i.input_id, event.created_at;
