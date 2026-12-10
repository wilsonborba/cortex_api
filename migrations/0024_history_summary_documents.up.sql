-- Declare changing summary payloads before any CouchDB publication.
INSERT INTO remote_payload_schemas VALUES ('history_summary', 1);
INSERT INTO remote_payload_fields(name,version,path,field_type,required,nullable)
VALUES ('history_summary',1,'summary','string',true,false);

-- Operational identity, ownership (via chats), and exact immutable source prefix.
-- Summary content remains in the schema-versioned private document.
CREATE TABLE chat_history_summary_links (
 document_id uuid PRIMARY KEY,
 session_id uuid NOT NULL REFERENCES chats(session_id) ON DELETE CASCADE,
 through_input_id uuid NOT NULL,
 covered_turn_count bigint NOT NULL CHECK(covered_turn_count > 0),
 model_id text NOT NULL CHECK(model_id IN ('cortex-t0','bonsai25-uncensored','bonsai25-official') OR model_id ~ '^openrouter:[A-Za-z0-9/._:+-]{1,200}$'),
 schema_name text NOT NULL DEFAULT 'history_summary' CHECK(schema_name='history_summary'),
 schema_version integer NOT NULL DEFAULT 1 CHECK(schema_version=1),
 created_at timestamptz NOT NULL DEFAULT now(),
 UNIQUE(session_id,through_input_id),
 FOREIGN KEY(through_input_id,session_id) REFERENCES chat_inputs(input_id,session_id) ON DELETE CASCADE,
 FOREIGN KEY(schema_name,schema_version) REFERENCES remote_payload_schemas
);
CREATE INDEX ix_history_summary_session ON chat_history_summary_links(session_id,created_at DESC);
CREATE TRIGGER chat_history_summary_deleted AFTER DELETE ON chat_history_summary_links
FOR EACH ROW EXECUTE FUNCTION queue_remote_document_deletion();
