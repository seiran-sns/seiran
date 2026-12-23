-- 投稿の編集（リモートで行われた再編集の反映）。
-- edited_at: 現在の内容になった日時。編集されていなければ NULL。
ALTER TABLE posts ADD COLUMN edited_at TIMESTAMPTZ;

-- 編集前の内容。現在の内容は posts にあり、ここには過去の版だけを置く。
CREATE TABLE post_versions (
    post_id BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    -- 1 が最初の版。
    version INTEGER NOT NULL,
    body TEXT NOT NULL,
    content_html TEXT,
    content_warning TEXT,
    emoji_map JSONB,
    mention_facets JSONB,
    poll JSONB,
    attachments JSONB NOT NULL,
    -- この版の内容になった日時（最初の版は投稿日時）。
    written_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (post_id, version)
);
