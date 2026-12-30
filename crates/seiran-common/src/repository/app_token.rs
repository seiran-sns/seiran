use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

/// 発行済みアプリトークン（MiAuth 経由、#60）の一覧表示用情報。
#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct AppTokenRow {
    pub id: Uuid,
    pub client_name: String,
    pub created_at: DateTime<Utc>,
}

/// 発行するアプリトークンの文字数。Misskey のアクセストークン（`secureRndstr(32)`）に
/// 合わせてある（クライアントの保存欄・表示欄が想定する長さに収まるようにするため）。
pub const APP_TOKEN_LENGTH: usize = 32;

/// アプリトークンを新しく作る。`[0-9A-Za-z]` の `APP_TOKEN_LENGTH` 文字で、OS の乱数から
/// 取る。DB には `sha256_hex` を保存し、平文は発行時の応答でしか返さない。
pub fn generate_app_token() -> String {
    const ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut token = String::with_capacity(APP_TOKEN_LENGTH);
    let mut buf = [0u8; 1];
    while token.len() < APP_TOKEN_LENGTH {
        getrandom::fill(&mut buf).expect("OS の乱数が取れない");
        // 256 は 62 で割り切れない（62 × 4 = 248）。偏らないよう 248 以上は捨てて引き直す。
        if buf[0] < 248 {
            token.push(ALPHABET[(buf[0] % 62) as usize] as char);
        }
    }
    token
}

/// `app_tokens.token_hash` に保存する値（`sha256` の hex）。
pub fn hash_app_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// 受信したアプリトークンから引き当てた持ち主。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AppTokenOwner {
    pub id: Uuid,
    pub user_id: i64,
    pub email: String,
    pub created_at: DateTime<Utc>,
}

#[async_trait]
pub trait AppTokenRepository: Send + Sync {
    /// MiAuth 認可成立時や設定画面の発行で作ったトークンを記録する。`token_hash` は
    /// `hash_app_token` の値。
    async fn insert(
        &self,
        id: Uuid,
        user_id: i64,
        client_name: &str,
        token_hash: &str,
    ) -> Result<(), sqlx::Error>;

    /// `hash_app_token` の値から有効（無効化されていない）なトークンの持ち主を引く。
    async fn find_owner_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<AppTokenOwner>, sqlx::Error>;

    /// 発行済みトークンを新しい順に返す（設定画面、#60）。
    async fn list_by_user(&self, user_id: i64) -> Result<Vec<AppTokenRow>, sqlx::Error>;

    /// 本人所有のトークンのみ無効化する。無効化できたら true。
    async fn revoke(&self, id: Uuid, user_id: i64) -> Result<bool, sqlx::Error>;

    /// 認証ミドルウェアからの照会用。`None` はこのテーブルに記録が無い jti（自社ログイン
    /// 等、管理対象外のトークン）、`Some(true)` は無効化済み、`Some(false)` は
    /// 有効な管理対象トークンを表す。`None` と `Some(false)` の区別が必要な理由:
    /// MiAuth 発行トークン（`Some`側）は `exp` クレームを持たない、またはJWT自体の
    /// `exp` が過ぎていても無効化されていなければ有効として扱うため（`extract_auth`側で
    /// この結果を見て exp 検証をスキップするかどうかを分岐する）。
    async fn status(&self, id: Uuid) -> Result<Option<bool>, sqlx::Error>;

    /// `misskey_hash`（`sha256(accessToken + appSecret)`、`repository::oauth::insert_app_token`
    /// が保存する）から本人を引く。JWT として検証できなかった受信値のフォールバック。
    /// 無効化済みの行は対象外（`None`）。
    async fn find_user_by_misskey_hash(
        &self,
        misskey_hash: &str,
    ) -> Result<Option<(i64, String)>, sqlx::Error>;

    /// Bearer の値が指すトークンのアプリ名。`jti` は値が JWT だった場合のトークンID。
    /// 自社ログイン等、アプリのトークンでなければ `None`。
    async fn find_client_name(
        &self,
        bearer: &str,
        jti: Option<Uuid>,
    ) -> Result<Option<String>, sqlx::Error>;
}

pub struct PgAppTokenRepository {
    pool: PgPool,
}

impl PgAppTokenRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl AppTokenRepository for PgAppTokenRepository {
    async fn insert(
        &self,
        id: Uuid,
        user_id: i64,
        client_name: &str,
        token_hash: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO app_tokens (id, user_id, client_name, token_hash) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(user_id)
        .bind(client_name)
        .bind(token_hash)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn find_owner_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<AppTokenOwner>, sqlx::Error> {
        sqlx::query_as::<_, AppTokenOwner>(
            "SELECT t.id, t.user_id, u.email, t.created_at
             FROM app_tokens t JOIN users u ON u.id = t.user_id
             WHERE t.token_hash = $1 AND t.revoked_at IS NULL",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await
    }

    async fn list_by_user(&self, user_id: i64) -> Result<Vec<AppTokenRow>, sqlx::Error> {
        sqlx::query_as::<_, AppTokenRow>(
            "SELECT id, client_name, created_at FROM app_tokens
             WHERE user_id = $1 AND revoked_at IS NULL
             ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    async fn revoke(&self, id: Uuid, user_id: i64) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "UPDATE app_tokens SET revoked_at = now()
             WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn status(&self, id: Uuid) -> Result<Option<bool>, sqlx::Error> {
        let row: Option<(bool,)> =
            sqlx::query_as("SELECT revoked_at IS NOT NULL FROM app_tokens WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(revoked,)| revoked))
    }

    async fn find_user_by_misskey_hash(
        &self,
        misskey_hash: &str,
    ) -> Result<Option<(i64, String)>, sqlx::Error> {
        let row: Option<(i64, String)> = sqlx::query_as(
            "SELECT t.user_id, u.email FROM app_tokens t JOIN users u ON u.id = t.user_id
             WHERE t.misskey_hash = $1 AND t.revoked_at IS NULL",
        )
        .bind(misskey_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn find_client_name(
        &self,
        bearer: &str,
        jti: Option<Uuid>,
    ) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT client_name FROM app_tokens
             WHERE (id = $1 OR token_hash = $2 OR misskey_hash = $3) AND revoked_at IS NULL",
        )
        .bind(jti)
        .bind(hash_app_token(bearer))
        .bind(bearer)
        .fetch_optional(&self.pool)
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_token_is_32_alphanumeric_chars() {
        for _ in 0..100 {
            let t = generate_app_token();
            assert_eq!(t.len(), 32);
            assert!(t.bytes().all(|b| b.is_ascii_alphanumeric()));
        }
        assert_ne!(generate_app_token(), generate_app_token());
    }

    #[test]
    fn hash_is_sha256_hex() {
        assert_eq!(
            hash_app_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
