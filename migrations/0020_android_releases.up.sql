INSERT INTO remote_payload_schemas VALUES ('android_release', 1);
INSERT INTO remote_payload_fields(name, version, path, field_type, required, nullable)
SELECT 'android_release', 1, path, kind, required, nullable FROM (VALUES
    ('version', 'string', true, false),
    ('filename', 'string', true, false),
    ('sha256', 'string', true, false),
    ('size_bytes', 'uint', true, false),
    ('fsm_key', 'string', true, false),
    ('version_code', 'uint', false, true),
    ('min_sdk', 'uint', false, true),
    ('release_notes', 'string', false, true),
    ('channel', 'string', false, true)
) AS f(path, kind, required, nullable);

CREATE TABLE android_releases (
    release_id uuid PRIMARY KEY,
    version text NOT NULL UNIQUE,
    fsm_key text NOT NULL CHECK (fsm_key ~ '^[0-9a-f]{32}$'),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    size_bytes bigint NOT NULL CHECK (size_bytes > 0),
    filename text NOT NULL,
    is_active boolean NOT NULL DEFAULT false,
    created_by text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    document_id uuid NOT NULL UNIQUE,
    schema_name text NOT NULL,
    schema_version integer NOT NULL,
    FOREIGN KEY (schema_name, schema_version) REFERENCES remote_payload_schemas(name, version)
);

CREATE UNIQUE INDEX android_releases_single_active_idx
    ON android_releases (is_active) WHERE is_active;

CREATE TABLE android_release_document_cleanup (
    document_id uuid PRIMARY KEY,
    available_at timestamptz NOT NULL
);

CREATE FUNCTION queue_android_release_document_deletion() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO android_release_document_cleanup VALUES (OLD.document_id, now()) ON CONFLICT DO NOTHING;
    RETURN OLD;
END $$;

CREATE TRIGGER android_release_document_deleted
    AFTER DELETE ON android_releases
    FOR EACH ROW EXECUTE FUNCTION queue_android_release_document_deletion();
