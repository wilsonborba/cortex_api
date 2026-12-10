DROP VIEW chat_output_work_child_chats;
DROP TRIGGER output_work_child_snapshot ON remote_cli_children;
DROP FUNCTION snapshot_output_work_child();
DROP TABLE chat_output_work_children;
DROP FUNCTION validate_output_work_child();
DROP TRIGGER output_work_action_snapshot ON remote_cli_output_actions;
DROP FUNCTION snapshot_output_work_action();
DROP TABLE chat_output_work_actions;
-- Queue every referenced payload before dropping the links.
DELETE FROM chat_output_work_links;
DROP TABLE chat_output_work_links;
DELETE FROM remote_payload_fields WHERE name='public_work' AND version=1;
DELETE FROM remote_payload_schemas WHERE name='public_work' AND version=1;
