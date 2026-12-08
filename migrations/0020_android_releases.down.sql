DROP TRIGGER android_release_document_deleted ON android_releases;
DROP FUNCTION queue_android_release_document_deletion();
DROP TABLE android_release_document_cleanup;
DROP INDEX android_releases_single_active_idx;
DROP TABLE android_releases;
DELETE FROM remote_payload_fields WHERE name = 'android_release' AND version = 1;
DELETE FROM remote_payload_schemas WHERE name = 'android_release' AND version = 1;
