-- Registered CouchDB payload schema for persistent per-session execution ledgers.
-- PostgreSQL keeps ownership, foreign keys, token estimate, and cleanup triggers
-- without relational JSONB columns.
INSERT INTO remote_payload_schemas VALUES ('execution_ledger', 1);
INSERT INTO remote_payload_fields(name, version, path, field_type, required, nullable)
VALUES
 ('execution_ledger', 1, 'schema_version', 'uint', true, false),
 ('execution_ledger', 1, 'ledger', 'string', true, false);

CREATE TABLE chat_execution_ledgers (
 session_id uuid PRIMARY KEY REFERENCES chats(session_id) ON DELETE CASCADE,
 document_id uuid NOT NULL UNIQUE,
 schema_name text NOT NULL DEFAULT 'execution_ledger' CHECK (schema_name = 'execution_ledger'),
 schema_version integer NOT NULL DEFAULT 1 CHECK (schema_version = 1),
 ledger_version smallint NOT NULL DEFAULT 1 CHECK (ledger_version = 1),
 token_estimate integer NOT NULL CHECK (token_estimate >= 0),
 updated_at timestamptz NOT NULL DEFAULT now(),
 FOREIGN KEY (schema_name, schema_version) REFERENCES remote_payload_schemas
);
CREATE TRIGGER chat_execution_ledger_deleted AFTER DELETE ON chat_execution_ledgers
FOR EACH ROW EXECUTE FUNCTION queue_remote_document_deletion();
