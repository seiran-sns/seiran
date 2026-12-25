-- 過去の版が引用していた投稿。列の意味は posts の同名の列と同じ。
ALTER TABLE post_versions
    ADD COLUMN quote_of_post_id BIGINT REFERENCES posts(id) ON DELETE SET NULL,
    ADD COLUMN quote_of_ap_uri TEXT,
    ADD COLUMN quote_of_ref_status post_reference_status;

-- 投稿の物理削除で外部キーを確かめるとき、全件走査にならないようにする。
CREATE INDEX idx_post_versions_quote_of ON post_versions(quote_of_post_id)
    WHERE quote_of_post_id IS NOT NULL;
