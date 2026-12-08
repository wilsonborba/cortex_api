CREATE TABLE remote_payload_schemas (
    name text NOT NULL, version integer NOT NULL CHECK (version > 0),
    PRIMARY KEY (name, version)
);
CREATE TABLE remote_payload_fields (
    name text NOT NULL, version integer NOT NULL, path text NOT NULL,
    field_type text NOT NULL CHECK(field_type IN ('object','array','string','boolean','uint')),
    required boolean NOT NULL, nullable boolean NOT NULL DEFAULT false,
    PRIMARY KEY(name,version,path),
    FOREIGN KEY(name,version) REFERENCES remote_payload_schemas
);
INSERT INTO remote_payload_schemas VALUES ('remote_event',1);
INSERT INTO remote_payload_fields(name,version,path,field_type,required,nullable)
SELECT 'remote_event',1,path,kind,required,nullable FROM (VALUES
 ('command_catalog','object',false,false),
 ('command_catalog.version','uint',true,false),
 ('command_catalog.commands','array',true,false),
 ('command_catalog.commands[]','object',true,false),
 ('command_catalog.commands[].name','string',true,false),
 ('command_catalog.commands[].description','string',true,false),
 ('command_catalog.commands[].remote_safe','boolean',true,false),
 ('command_result','object',false,false),
 ('command_result.version','uint',true,false),
 ('command_result.text','string',true,false),
 ('progress_details','object',false,false),
 ('progress_details.event','string',false,true),
 ('progress_details.step','string',false,true),
 ('progress_details.progress','array',false,true),
 ('progress_details.progress[]','uint',true,false),
 ('progress_details.elapsed_ms','uint',false,true),
 ('progress_details.expected_ms','uint',false,true),
 ('progress_details.notice_number','uint',false,true)
) AS f(path,kind,required,nullable);
ALTER TABLE remote_cli_events
 ADD COLUMN document_id uuid UNIQUE, ADD COLUMN schema_name text,
 ADD COLUMN schema_version integer,
 ADD FOREIGN KEY(schema_name,schema_version) REFERENCES remote_payload_schemas,
 ADD CHECK ((document_id IS NULL AND schema_name IS NULL AND schema_version IS NULL)
         OR (document_id IS NOT NULL AND schema_name IS NOT NULL AND schema_version IS NOT NULL));
-- Queue deletion on session expiry and reserve new documents before CouchDB writes.
CREATE TABLE remote_document_cleanup (document_id uuid PRIMARY KEY, available_at timestamptz NOT NULL);
CREATE FUNCTION queue_remote_document_deletion() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 INSERT INTO remote_document_cleanup VALUES (OLD.document_id,now()) ON CONFLICT DO NOTHING;
 RETURN OLD;
END $$;
CREATE TRIGGER remote_document_deleted AFTER DELETE ON remote_cli_events
FOR EACH ROW WHEN (OLD.document_id IS NOT NULL) EXECUTE FUNCTION queue_remote_document_deletion();
