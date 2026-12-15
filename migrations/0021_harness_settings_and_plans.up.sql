CREATE TABLE user_chat_defaults (
    user_id text PRIMARY KEY CHECK (user_id <> ''),
    effort text NOT NULL DEFAULT 'low' CHECK (effort IN ('low', 'medium', 'high')),
    memory_scope text NOT NULL DEFAULT 'local' CHECK (memory_scope IN ('off', 'local', 'global')),
    thinking boolean NOT NULL DEFAULT false,
    needs_web boolean NOT NULL DEFAULT false,
    web_mode text NOT NULL DEFAULT 'fast' CHECK (web_mode IN ('fast', 'medium', 'deep')),
    cli_auto_update boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE chats
    ADD COLUMN effort_override text CHECK (effort_override IS NULL OR effort_override IN ('low', 'medium', 'high')),
    ADD COLUMN memory_scope_override text CHECK (memory_scope_override IS NULL OR memory_scope_override IN ('off', 'local', 'global')),
    ADD COLUMN thinking_override boolean,
    ADD COLUMN needs_web_override boolean,
    ADD COLUMN web_mode_override text CHECK (web_mode_override IS NULL OR web_mode_override IN ('fast', 'medium', 'deep'));

ALTER TABLE chat_inputs
    ADD COLUMN effort text NOT NULL DEFAULT 'low' CHECK (effort IN ('low', 'medium', 'high')),
    ADD COLUMN memory_scope text NOT NULL DEFAULT 'local' CHECK (memory_scope IN ('off', 'local', 'global'));

ALTER TABLE remote_cli_sessions
    ADD COLUMN workspace_path text NOT NULL DEFAULT '';

CREATE TABLE harness_plans (
    plan_id uuid PRIMARY KEY,
    session_id uuid NOT NULL REFERENCES chats(session_id) ON DELETE CASCADE,
    user_id text NOT NULL CHECK (user_id <> ''),
    effort text NOT NULL CHECK (effort IN ('low', 'medium', 'high')),
    status text NOT NULL CHECK (status IN ('pending', 'running', 'completed', 'failed', 'cancelled')),
    goal text NOT NULL,
    current_stage text NOT NULL DEFAULT '',
    verification_status text NOT NULL DEFAULT 'pending',
    critic_status text NOT NULL DEFAULT 'pending',
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX ix_harness_plans_session ON harness_plans(session_id, updated_at DESC);

CREATE TABLE harness_subtasks (
    subtask_id uuid PRIMARY KEY,
    plan_id uuid NOT NULL REFERENCES harness_plans(plan_id) ON DELETE CASCADE,
    step_order integer NOT NULL CHECK (step_order >= 0),
    kind text NOT NULL CHECK (kind IN ('file_map', 'file_reduce', 'web_search', 'verify', 'critic', 'execute')),
    status text NOT NULL CHECK (status IN ('pending', 'running', 'completed', 'failed', 'skipped')),
    target_ref text NOT NULL DEFAULT '',
    summary text NOT NULL DEFAULT '',
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX ix_harness_subtasks_plan ON harness_subtasks(plan_id, step_order ASC);

INSERT INTO remote_payload_schemas VALUES ('file_artifacts', 1)
ON CONFLICT (name, version) DO NOTHING;

INSERT INTO remote_payload_fields(name, version, path, field_type, required, nullable)
SELECT 'file_artifacts', 1, path, kind, required, nullable FROM (VALUES
    ('schema_version', 'uint', true, false),
    ('session_id', 'string', true, false),
    ('file_id', 'string', true, false),
    ('filename', 'string', true, false),
    ('content_type', 'string', true, false),
    ('summary', 'string', true, false),
    ('chunks', 'array', true, false),
    ('chunks[]', 'object', true, false),
    ('chunks[].index', 'uint', true, false),
    ('chunks[].label', 'string', true, false),
    ('chunks[].text', 'string', true, false),
    ('created_at', 'string', true, false)
) AS f(path, kind, required, nullable)
ON CONFLICT (name, version, path) DO NOTHING;

CREATE TABLE chat_file_artifact_links (
    document_id uuid PRIMARY KEY,
    session_id uuid NOT NULL REFERENCES chats(session_id) ON DELETE CASCADE,
    file_id text NOT NULL CHECK (file_id <> ''),
    schema_name text NOT NULL,
    schema_version integer NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (session_id, file_id),
    FOREIGN KEY (schema_name, schema_version) REFERENCES remote_payload_schemas
);

CREATE TRIGGER chat_file_artifact_deleted
AFTER DELETE ON chat_file_artifact_links
FOR EACH ROW EXECUTE FUNCTION queue_remote_document_deletion();
