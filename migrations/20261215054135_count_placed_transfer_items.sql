-- 跨硬碟的複製與移動改成一批一批進行：移動時，一次放好好幾個項目之後才刪除它們的來源。
-- placed_items：接在 done_items 之後、已經放到目的地但還沒刪除來源的項目數。
-- 重新啟動時只需要刪除這幾個項目的來源。舊的 placed（0 或 1）就是這個數目
ALTER TABLE transfers ADD COLUMN placed_items INTEGER NOT NULL DEFAULT 0 CHECK (placed_items >= 0);
UPDATE transfers SET placed_items = placed;
ALTER TABLE transfers DROP COLUMN placed;
