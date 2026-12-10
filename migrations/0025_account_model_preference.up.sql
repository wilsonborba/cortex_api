-- An optional scalar preference. No credential or conversation content is stored.
ALTER TABLE user_chat_defaults ADD COLUMN model_id TEXT NULL
  CHECK (model_id IS NULL OR (length(model_id) BETWEEN 1 AND 200 AND model_id ~ '^[A-Za-z0-9/._:+-]+$'));
