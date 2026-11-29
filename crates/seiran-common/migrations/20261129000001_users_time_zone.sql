-- ユーザーが最後にログイン（またはアカウント作成）したときのブラウザのタイムゾーン（IANA 名）。
-- 日付だけで指定される条件（Mastodon 互換 API の検索語 `before:`・`after:`・`during:` 等）を
-- その人の暦の日付として解釈するのに使う。Mastodon 互換クライアントはタイムゾーンを送らない
-- ので、Web 画面でログインしたときの値をサーバー側に持っておく。未記録は NULL（UTC 扱い）。
ALTER TABLE users ADD COLUMN time_zone TEXT;
