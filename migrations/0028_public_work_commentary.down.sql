DELETE FROM chat_output_work_links WHERE kind='commentary';
ALTER TABLE chat_output_work_links
 DROP CONSTRAINT IF EXISTS chat_output_work_links_kind_check,
 ADD CONSTRAINT chat_output_work_links_kind_check
  CHECK(kind IN ('proposal','observed','deferred','delivery'));
