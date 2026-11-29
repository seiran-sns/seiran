-- メールによる二段階認証（有効にすると、ログイン時に登録メールへ確認コードを送る）。
-- TOTP（`user_totp`）とは独立に切り替えられ、どちらかが有効なら二段階目を求める。
ALTER TABLE users ADD COLUMN email_2fa_enabled BOOLEAN NOT NULL DEFAULT false;

-- 「このデバイスで二段階認証は不要」で発行する信頼済みデバイス。ブラウザが持つランダムなトークンの
-- SHA-256 だけを保存し、パスワードが合ったログインでこのトークンがあれば二段階目を省く。期限は無い。
CREATE TABLE user_trusted_devices (
    id           BIGINT PRIMARY KEY,
    user_id      BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash   TEXT NOT NULL UNIQUE,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX user_trusted_devices_user_id_idx ON user_trusted_devices (user_id);
