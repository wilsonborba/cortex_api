-- Public provider identity only. Provider keys remain request-scoped memory.
ALTER TABLE chats DROP CONSTRAINT chats_model_id_check;
ALTER TABLE chats ADD CONSTRAINT chats_model_id_check CHECK (
 model_id IN ('cortex-t0','bonsai25-uncensored','bonsai25-official')
 OR model_id ~ '^openrouter:[A-Za-z0-9/._:+-]{1,200}$'
);
ALTER TABLE chat_inputs DROP CONSTRAINT chat_inputs_model_id_check;
ALTER TABLE chat_inputs ADD CONSTRAINT chat_inputs_model_id_check CHECK (
 model_id IN ('cortex-t0','bonsai25-uncensored','bonsai25-official')
 OR model_id ~ '^openrouter:[A-Za-z0-9/._:+-]{1,200}$'
);
-- Operational usage and measured cost have a relational schema before any
-- related run document is written. No arbitrary payload or credential columns.
CREATE TABLE provider_call_usage (
 output_id uuid NOT NULL REFERENCES chat_outputs(output_id) ON DELETE CASCADE,
 call_index integer NOT NULL CHECK(call_index >= 0),
 model_id text NOT NULL CHECK(model_id ~ '^openrouter:[A-Za-z0-9/._:+-]{1,200}$'),
 role text NOT NULL CHECK(length(role) BETWEEN 1 AND 64),
 input_tokens bigint NOT NULL CHECK(input_tokens >= 0),
 output_tokens bigint NOT NULL CHECK(output_tokens >= 0),
 cost_nanodollars bigint CHECK(cost_nanodollars >= 0),
 PRIMARY KEY(output_id,call_index)
);
