-- 上傳的分段大小（位元組）。NULL：自動，依網速調整
ALTER TABLE server_settings ADD COLUMN upload_chunk_bytes INTEGER;
