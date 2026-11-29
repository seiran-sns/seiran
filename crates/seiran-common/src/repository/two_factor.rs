//! 二段階認証のうち TOTP 以外の状態へのアクセス: メールによる二段階認証の有効/無効、
//! 信頼済みデバイス（「このデバイスを記憶する」）、ログイン用メールコードの消費。

use sqlx::PgPool;

/// メールによる二段階認証が有効か。ユーザーが無ければ `false`。
pub async fn email_2fa_enabled(pool: &PgPool, user_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE((SELECT email_2fa_enabled FROM users WHERE id = $1), false)",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
}

pub async fn set_email_2fa_enabled(
    pool: &PgPool,
    user_id: i64,
    enabled: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE users SET email_2fa_enabled = $2 WHERE id = $1")
        .bind(user_id)
        .bind(enabled)
        .execute(pool)
        .await
        .map(|_| ())
}

/// `actor_id` + `purpose` の有効なコードが `code_hash` と一致したときだけ、その組の全コードを
/// 消費して `true` を返す。1文で行うので、同じコードの同時使用は片方だけが成功する。
/// 不一致では何も消さない（打ち間違いでコードを失効させない。総当たりはレート制限で防ぐ）。
pub async fn consume_matching_short_code(
    pool: &PgPool,
    actor_id: i64,
    purpose: &str,
    code_hash: &str,
) -> Result<bool, sqlx::Error> {
    let deleted: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM email_short_codes
         WHERE actor_id = $1 AND purpose = $2
           AND EXISTS (
               SELECT 1 FROM email_short_codes
               WHERE actor_id = $1 AND purpose = $2 AND code_hash = $3 AND expires_at > now()
           )
         RETURNING id",
    )
    .bind(actor_id)
    .bind(purpose)
    .bind(code_hash)
    .fetch_all(pool)
    .await?;
    Ok(!deleted.is_empty())
}

/// 信頼済みデバイスを登録する。
pub async fn insert_trusted_device(
    pool: &PgPool,
    id: i64,
    user_id: i64,
    token_hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO user_trusted_devices (id, user_id, token_hash)
         VALUES ($1, $2, $3)",
    )
    .bind(id)
    .bind(user_id)
    .bind(token_hash)
    .execute(pool)
    .await
    .map(|_| ())
}

/// このユーザーの信頼済みデバイスなら、最終使用時刻を更新して `true` を返す。
/// 他のユーザーのトークンでは一致しない。
pub async fn touch_trusted_device(
    pool: &PgPool,
    user_id: i64,
    token_hash: &str,
) -> Result<bool, sqlx::Error> {
    let updated: Vec<i64> = sqlx::query_scalar(
        "UPDATE user_trusted_devices SET last_used_at = now()
         WHERE user_id = $1 AND token_hash = $2
         RETURNING id",
    )
    .bind(user_id)
    .bind(token_hash)
    .fetch_all(pool)
    .await?;
    Ok(!updated.is_empty())
}

/// ユーザーの信頼済みデバイスをすべて解除し、解除した件数を返す。
pub async fn delete_trusted_devices(pool: &PgPool, user_id: i64) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM user_trusted_devices WHERE user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .map(|r| r.rows_affected())
}

/// 信頼済みデバイスの数。
pub async fn count_trusted_devices(pool: &PgPool, user_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM user_trusted_devices WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await
}
