//! AppView の通知一覧のポーリング（`seiran-atp-repo::bsky_notification_poll`）の対象者と進み具合。

use chrono::{DateTime, Utc};
use sqlx::PgPool;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PollAccount {
    pub actor_id: i64,
    pub did: String,
    pub signing_key_pem: String,
    /// seiran のアカウントを作った日時。これより前の通知は、転入前に Bluesky で受け取ったもの。
    pub account_created_at: DateTime<Utc>,
    /// 前回取り切った時点での最新の通知の時刻。まだ一度も取り切っていなければ `None`。
    pub last_indexed_at: Option<DateTime<Utc>>,
}

/// 対象者全員。DID 転入の投稿の取り込みが終わるまで
/// （`atp_activation_pending`）は、反応の対象の投稿がまだ無いので除く。
pub async fn accounts(pool: &PgPool) -> Result<Vec<PollAccount>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id AS actor_id, a.at_did AS did, a.at_signing_key_pem AS signing_key_pem,
                u.created_at AS account_created_at, p.last_indexed_at
         FROM actors a
         JOIN users u ON u.id = a.user_id
         LEFT JOIN bsky_notification_polls p ON p.actor_id = a.id
         WHERE a.actor_type = 'local'
           AND a.at_did IS NOT NULL AND a.at_signing_key_pem IS NOT NULL
           AND a.withdrawn_at IS NULL AND a.suspended_at IS NULL
           AND a.did_moved_out_at IS NULL AND NOT a.atp_activation_pending",
    )
    .fetch_all(pool)
    .await
}

/// `at_uris` のうち、まだジョブに積んでいないもの。
pub async fn unseen(
    pool: &PgPool,
    actor_id: i64,
    at_uris: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT u.at_uri FROM UNNEST($2::text[]) AS u(at_uri)
         WHERE NOT EXISTS (
             SELECT 1 FROM bsky_notifications_seen s
             WHERE s.actor_id = $1 AND s.at_uri = u.at_uri
         )",
    )
    .bind(actor_id)
    .bind(at_uris)
    .fetch_all(pool)
    .await
}

pub async fn mark_seen(
    pool: &PgPool,
    actor_id: i64,
    at_uris: &[String],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO bsky_notifications_seen (actor_id, at_uri)
         SELECT $1, u.at_uri FROM UNNEST($2::text[]) AS u(at_uri)
         ON CONFLICT DO NOTHING",
    )
    .bind(actor_id)
    .bind(at_uris)
    .execute(pool)
    .await
    .map(|_| ())
}

/// 取り切った時点での最新の通知の時刻を記録する（戻ることはない）。
pub async fn advance(
    pool: &PgPool,
    actor_id: i64,
    last_indexed_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO bsky_notification_polls (actor_id, last_indexed_at) VALUES ($1, $2)
         ON CONFLICT (actor_id) DO UPDATE
         SET last_indexed_at = GREATEST(bsky_notification_polls.last_indexed_at, EXCLUDED.last_indexed_at)",
    )
    .bind(actor_id)
    .bind(last_indexed_at)
    .execute(pool)
    .await
    .map(|_| ())
}
