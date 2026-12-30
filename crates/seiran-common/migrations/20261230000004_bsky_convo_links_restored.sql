-- 会話の過去のメッセージに、facet のリンク先を補い終えたか。FALSE の会話は、次のポーリングで
-- 1回だけ全メッセージを取り直して本文を直す（facet を見ない版が取り込んだ分）。
ALTER TABLE bsky_convo_links ADD COLUMN links_restored BOOLEAN NOT NULL DEFAULT FALSE;
