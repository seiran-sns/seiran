-- 外部 OpenID Connect プロバイダ（現状は Google）のアカウントとローカルユーザーの紐付け。
--
-- 紐付けキーは `(provider, subject)`（OIDC の `sub`）。`email` はプロバイダが最後に返した
-- メールアドレスを正規化（`seiran_common::email_norm`）した値で、ユーザーのメールアドレス
-- との衝突判定にだけ使う。
--
-- `email` には UNIQUE を付けない。ログインのたびにプロバイダ側の最新値で更新し、その際は
-- ユーザーのメールアドレスと重なっても拒否しないため、DB の制約では一意性を表せない。
-- 登録・メールアドレス変更・紐付けの衝突判定は SERIALIZABLE トランザクションで行う。
CREATE TABLE user_oidc_links (
    user_id    BIGINT      NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider   TEXT        NOT NULL CHECK (provider IN ('google')),
    subject    TEXT        NOT NULL,
    email      TEXT        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- 1ユーザーにつき、プロバイダごとに1つまで。
    PRIMARY KEY (user_id, provider)
);
CREATE UNIQUE INDEX idx_user_oidc_links_subject ON user_oidc_links (provider, subject);
CREATE INDEX idx_user_oidc_links_email ON user_oidc_links (email);

-- 認可リクエスト（state・nonce・PKCE verifier）と、コールバック後にフロントエンドへ
-- 渡す一回限りのチケット（ログイン完了・新規登録の続き）を持つ短命の行。
CREATE TABLE oidc_flows (
    token      UUID        PRIMARY KEY,
    kind       TEXT        NOT NULL CHECK (kind IN ('authorize', 'login_ticket', 'register_ticket')),
    user_id    BIGINT      REFERENCES users(id) ON DELETE CASCADE,
    state      JSONB       NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_oidc_flows_expires_at ON oidc_flows (expires_at);
