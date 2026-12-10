-- Queue private payload cleanup using the existing deletion trigger.
DELETE FROM chat_history_summary_links;
DROP TABLE chat_history_summary_links;
DELETE FROM remote_payload_fields WHERE name='history_summary' AND version=1;
DELETE FROM remote_payload_schemas WHERE name='history_summary' AND version=1;
