-- Public execution content follows the existing registered private CouchDB
-- document contract. No reasoning/token stream or mutable JSONB is stored here.
INSERT INTO remote_payload_schemas VALUES ('public_work',1);
INSERT INTO remote_payload_fields(name,version,path,field_type,required,nullable) VALUES
 ('public_work',1,'summary','string',true,false),
 ('public_work',1,'details','string',true,false),
 ('public_work',1,'truncated','boolean',true,false),
 ('public_work',1,'original_bytes','uint',true,false);

CREATE TABLE chat_output_work_links (
 sequence bigserial PRIMARY KEY,
 document_id uuid NOT NULL UNIQUE,
 output_id uuid NOT NULL REFERENCES chat_outputs(output_id) ON DELETE CASCADE,
 call_id uuid NOT NULL,
 kind text NOT NULL CHECK(kind IN ('proposal','observed','deferred','delivery')),
 tool_name text NOT NULL CHECK(length(tool_name) BETWEEN 1 AND 64),
 payload_digest text NOT NULL CHECK(payload_digest ~ '^[0-9a-f]{64}$'),
 schema_name text NOT NULL DEFAULT 'public_work' CHECK(schema_name='public_work'),
 schema_version integer NOT NULL DEFAULT 1 CHECK(schema_version=1),
 recorded_at timestamptz NOT NULL DEFAULT now(),
 UNIQUE(output_id,call_id,kind),
 FOREIGN KEY(schema_name,schema_version) REFERENCES remote_payload_schemas
);
CREATE INDEX ix_output_work_page ON chat_output_work_links(output_id,sequence);
CREATE TRIGGER chat_output_work_deleted AFTER DELETE ON chat_output_work_links
 FOR EACH ROW EXECUTE FUNCTION queue_remote_document_deletion();

-- Approval/claim timestamps are operational evidence. Preserve these facts
-- beyond executor-session expiry, without copying an action's display payload.
CREATE TABLE chat_output_work_actions (
 sequence bigserial NOT NULL UNIQUE,
 output_id uuid NOT NULL REFERENCES chat_outputs(output_id) ON DELETE CASCADE,
 call_id uuid NOT NULL,
 executor_session_id uuid NOT NULL,
 tool_name text NOT NULL CHECK(tool_name IN ('run_command','replace_file_content')),
 action_id uuid NOT NULL,
 approved boolean,
 answered_at timestamptz,
 claimed_at timestamptz,
 cancelled_at timestamptz,
 proposed_at timestamptz NOT NULL,
 PRIMARY KEY(output_id,call_id,executor_session_id,action_id),
 CHECK(claimed_at IS NULL OR approved IS TRUE)
);
CREATE FUNCTION snapshot_output_work_action() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 -- Serialize fact allocation with committed output work cursors.
 PERFORM 1 FROM chat_outputs WHERE output_id=NEW.output_id FOR UPDATE;
 -- Temporary outputs live only in Valkey. The permanent FK and explicit
 -- session/owner join prevent this trigger from creating another storage mode.
 IF NOT EXISTS (
  SELECT 1 FROM chat_outputs o JOIN chats c USING(session_id)
  JOIN remote_cli_sessions s ON s.session_id=NEW.session_id
  WHERE o.output_id=NEW.output_id AND o.session_id=NEW.chat_session_id
    AND c.user_id=s.owner_user
 ) THEN RETURN NEW; END IF;
 INSERT INTO chat_output_work_actions
  (output_id,call_id,executor_session_id,tool_name,action_id,approved,answered_at,claimed_at,cancelled_at,proposed_at)
 VALUES(NEW.output_id,NEW.call_id,NEW.session_id,NEW.tool_name,NEW.action_id,NEW.approved,NEW.answered_at,
        NEW.claimed_at,NEW.cancelled_at,NEW.created_at)
 ON CONFLICT(output_id,call_id,executor_session_id,action_id) DO UPDATE SET
  approved=COALESCE(chat_output_work_actions.approved,EXCLUDED.approved),
  answered_at=COALESCE(chat_output_work_actions.answered_at,EXCLUDED.answered_at),
  claimed_at=COALESCE(chat_output_work_actions.claimed_at,EXCLUDED.claimed_at),
  cancelled_at=COALESCE(chat_output_work_actions.cancelled_at,EXCLUDED.cancelled_at);
 RETURN NEW;
END $$;
CREATE TRIGGER output_work_action_snapshot AFTER INSERT OR UPDATE ON remote_cli_output_actions
 FOR EACH ROW EXECUTE FUNCTION snapshot_output_work_action();
INSERT INTO chat_output_work_actions
 (output_id,call_id,executor_session_id,tool_name,action_id,approved,answered_at,claimed_at,cancelled_at,proposed_at)
 SELECT a.output_id,a.call_id,a.session_id,a.tool_name,a.action_id,a.approved,a.answered_at,a.claimed_at,a.cancelled_at,a.created_at
 FROM remote_cli_output_actions a JOIN chat_outputs o ON o.output_id=a.output_id AND o.session_id=a.chat_session_id
 JOIN chats c ON c.session_id=o.session_id JOIN remote_cli_sessions s ON s.session_id=a.session_id AND s.owner_user=c.user_id;


-- Parent/child orchestration identity outlives its remote executor. No task,
-- answer or display text is copied into SQL; child content keeps its own store.
CREATE TABLE chat_output_work_children (
 parent_output_id uuid NOT NULL REFERENCES chat_outputs(output_id) ON DELETE CASCADE,
 parent_call_id uuid NOT NULL,
 child_output_id uuid NOT NULL UNIQUE REFERENCES chat_outputs(output_id) ON DELETE CASCADE,
 executor_session_id uuid NOT NULL,
 child_id uuid NOT NULL,
 orchestration_status text NOT NULL CHECK(orchestration_status IN ('queued','running','completed','failed','cancelled')),
 created_at timestamptz NOT NULL,
 PRIMARY KEY(parent_output_id,parent_call_id),
 CHECK(parent_output_id<>child_output_id)
);
CREATE FUNCTION validate_output_work_child() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS (
  SELECT 1 FROM chat_outputs p JOIN chats pc ON pc.session_id=p.session_id
  JOIN chat_outputs c ON c.output_id=NEW.child_output_id JOIN chats cc ON cc.session_id=c.session_id
  WHERE p.output_id=NEW.parent_output_id AND pc.user_id=cc.user_id AND pc.app_id=cc.app_id
 ) THEN RAISE EXCEPTION 'public work child ownership mismatch'; END IF;
 IF EXISTS (
  WITH RECURSIVE descendants(output_id) AS (
   SELECT NEW.child_output_id
   UNION SELECT w.child_output_id FROM chat_output_work_children w JOIN descendants d ON w.parent_output_id=d.output_id
  ) SELECT 1 FROM descendants WHERE output_id=NEW.parent_output_id
 ) THEN RAISE EXCEPTION 'public work child cycle'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER output_work_child_validated BEFORE INSERT OR UPDATE ON chat_output_work_children
 FOR EACH ROW EXECUTE FUNCTION validate_output_work_child();
CREATE FUNCTION snapshot_output_work_child() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.parent_output_id IS NULL OR NEW.parent_call_id IS NULL OR NEW.child_output_id IS NULL THEN RETURN NEW; END IF;
 IF NOT EXISTS (
  SELECT 1 FROM chat_outputs p JOIN chats pc ON pc.session_id=p.session_id
  JOIN chat_outputs c ON c.output_id=NEW.child_output_id JOIN chats cc ON cc.session_id=c.session_id
  JOIN remote_cli_sessions s ON s.session_id=NEW.session_id
  WHERE p.output_id=NEW.parent_output_id AND p.session_id=NEW.parent_chat_session_id
    AND c.session_id=NEW.child_chat_session_id AND pc.user_id=cc.user_id AND pc.app_id=cc.app_id AND pc.user_id=s.owner_user
 ) THEN RETURN NEW; END IF;
 INSERT INTO chat_output_work_children(parent_output_id,parent_call_id,child_output_id,executor_session_id,child_id,orchestration_status,created_at)
 VALUES(NEW.parent_output_id,NEW.parent_call_id,NEW.child_output_id,NEW.session_id,NEW.child_id,NEW.status,NEW.created_at)
 ON CONFLICT(parent_output_id,parent_call_id) DO UPDATE SET orchestration_status=EXCLUDED.orchestration_status
 WHERE chat_output_work_children.child_output_id=EXCLUDED.child_output_id
   AND chat_output_work_children.executor_session_id=EXCLUDED.executor_session_id
   AND chat_output_work_children.child_id=EXCLUDED.child_id;
 IF NOT FOUND THEN RAISE EXCEPTION 'public work child identity conflict'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER output_work_child_snapshot AFTER INSERT OR UPDATE ON remote_cli_children
 FOR EACH ROW EXECUTE FUNCTION snapshot_output_work_child();
INSERT INTO chat_output_work_children(parent_output_id,parent_call_id,child_output_id,executor_session_id,child_id,orchestration_status,created_at)
 SELECT r.parent_output_id,r.parent_call_id,r.child_output_id,r.session_id,r.child_id,r.status,r.created_at
 FROM remote_cli_children r JOIN chat_outputs p ON p.output_id=r.parent_output_id AND p.session_id=r.parent_chat_session_id
 JOIN chats pc ON pc.session_id=p.session_id JOIN chat_outputs c ON c.output_id=r.child_output_id AND c.session_id=r.child_chat_session_id
 JOIN chats cc ON cc.session_id=c.session_id JOIN remote_cli_sessions s ON s.session_id=r.session_id
 WHERE pc.user_id=cc.user_id AND pc.app_id=cc.app_id AND pc.user_id=s.owner_user;
CREATE VIEW chat_output_work_child_chats AS
 SELECT p.session_id AS parent_chat_session_id,c.session_id AS child_chat_session_id
 FROM chat_output_work_children w JOIN chat_outputs p ON p.output_id=w.parent_output_id
 JOIN chat_outputs c ON c.output_id=w.child_output_id;
