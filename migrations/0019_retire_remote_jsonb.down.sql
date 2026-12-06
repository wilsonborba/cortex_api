DO $$ BEGIN RAISE EXCEPTION 'Restore the verified pre-cutover database and binary together to revert this storage migration'; END $$;
