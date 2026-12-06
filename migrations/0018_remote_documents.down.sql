DO $$ BEGIN
 IF EXISTS (SELECT FROM remote_cli_events WHERE document_id IS NOT NULL)
 OR EXISTS (SELECT FROM remote_document_cleanup) THEN RAISE EXCEPTION 'Document references must be restored first'; END IF;
END $$;
DROP TRIGGER remote_document_deleted ON remote_cli_events;
DROP FUNCTION queue_remote_document_deletion();
ALTER TABLE remote_cli_events DROP COLUMN document_id, DROP COLUMN schema_name, DROP COLUMN schema_version;
DROP TABLE remote_document_cleanup, remote_payload_fields, remote_payload_schemas;
