DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM chats WHERE model_id LIKE 'openrouter:%')
 OR EXISTS(SELECT 1 FROM chat_inputs WHERE model_id LIKE 'openrouter:%') THEN
  RAISE EXCEPTION 'Cannot retire external model identities while their conversations exist';
 END IF;
END $$;
DROP TABLE provider_call_usage;
ALTER TABLE chats DROP CONSTRAINT chats_model_id_check;
ALTER TABLE chats ADD CONSTRAINT chats_model_id_check CHECK(model_id IN ('cortex-t0','bonsai25-uncensored','bonsai25-official'));
ALTER TABLE chat_inputs DROP CONSTRAINT chat_inputs_model_id_check;
ALTER TABLE chat_inputs ADD CONSTRAINT chat_inputs_model_id_check CHECK(model_id IN ('cortex-t0','bonsai25-uncensored','bonsai25-official'));
