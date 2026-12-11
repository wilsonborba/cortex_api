DROP TRIGGER IF EXISTS chat_execution_ledger_deleted ON chat_execution_ledgers;
DROP TABLE IF EXISTS chat_execution_ledgers;
DELETE FROM remote_payload_fields WHERE name = 'execution_ledger' AND version = 1;
DELETE FROM remote_payload_schemas WHERE name = 'execution_ledger' AND version = 1;
