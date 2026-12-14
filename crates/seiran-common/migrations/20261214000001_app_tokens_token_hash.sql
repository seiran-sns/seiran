-- アプリトークンをランダム文字列（Misskey と同じ32文字）で発行するための照合列。
--
-- 平文は保存せず、`sha256(token)` の hex だけを持つ。従来の JWT 形式のトークン（この列は
-- NULL）は引き続き `jti` で照合する。
ALTER TABLE app_tokens ADD COLUMN token_hash TEXT UNIQUE;
