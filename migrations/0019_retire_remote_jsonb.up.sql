LOCK TABLE remote_cli_events IN ACCESS EXCLUSIVE MODE;
DO $$ BEGIN
 IF EXISTS (SELECT FROM remote_cli_events WHERE document_id IS NULL AND
   (command_catalog IS NOT NULL OR command_result IS NOT NULL OR progress_details IS NOT NULL))
 THEN RAISE EXCEPTION 'Remote payload backfill is incomplete'; END IF;
END $$;
ALTER TABLE remote_cli_events DROP COLUMN command_catalog, DROP COLUMN command_result, DROP COLUMN progress_details;
