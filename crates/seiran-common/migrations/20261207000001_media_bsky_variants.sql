-- Bsky に載せる画像 blob は 1 つあたりの大きさに上限がある（投稿画像 2MB、アバター・バナー 1MB）。
-- 超えるレコードは bsky.app のフロントエンドが検証に失敗してフィードから落とすので、
-- 保存画像（media_files）がそれを超えるときは、Bsky に載せる分だけの lossy WebP を別に作る。
-- 保存画像と分けるのは、画像本体・ドライブ一覧・重複排除・孤児GC・容量集計に影響させないため。
-- sha256/size/mime_type/width/height/storage_* は status = 'ready' のときだけ入る。
CREATE TABLE media_bsky_variants (
    media_file_id       BIGINT      PRIMARY KEY REFERENCES media_files(id) ON DELETE CASCADE,
    status              TEXT        NOT NULL DEFAULT 'pending'
                                    CHECK (status IN ('pending', 'ready', 'failed')),
    sha256              TEXT,
    size                BIGINT,
    mime_type           TEXT,
    width               INTEGER,
    height              INTEGER,
    storage_provider_id BIGINT      REFERENCES storage_providers(id),
    storage_key         TEXT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- com.atproto.sync.getBlob が CID（sha256）から変換版を引く。
CREATE INDEX media_bsky_variants_sha256_idx ON media_bsky_variants (sha256) WHERE sha256 IS NOT NULL;
-- 起動時リカバリが未完了の変換を拾う。
CREATE INDEX media_bsky_variants_pending_idx ON media_bsky_variants (media_file_id) WHERE status = 'pending';

-- 変換版の完了待ちで遅らせている投稿の、引用元（app.bsky.embed.record の strongRef）。
-- 遅延コミットのジョブが recordWithMedia を組み立て直すのに使う。
ALTER TABLE posts ADD COLUMN pending_bsky_quote_uri TEXT;
ALTER TABLE posts ADD COLUMN pending_bsky_quote_cid TEXT;
