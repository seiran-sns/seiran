//! 外部 OpenID Connect プロバイダ（Google）のアカウントとローカルユーザーの紐付け
//! （`user_oidc_links`）と、認可フローの一時状態（`oidc_flows`）。
//!
//! 「ユーザーのメールアドレスと、他ユーザーに紐付いたプロバイダ側のメールアドレスは重ならない」
//! という規則は、ログイン時のメールアドレス更新（`touch_login`）が意図的に破れるため、
//! DB の一意制約では表せない。登録（`account_claims`）・メールアドレス変更・紐付け
//! （`link`）は、互いの表を読んでから書く形になるので SERIALIZABLE トランザクションで行い、
//! 直列化失敗は `db::retry_on_serialization_failure` でやり直す。同時に走った2つの
//! トランザクションが互いの書き込みを見ていなければ、片方が直列化失敗で落ちる。

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::db::{begin_serializable, retry_on_serialization_failure};
use crate::email_norm;

pub const PROVIDER_GOOGLE: &str = "google";

/// 認可リクエストの state の有効期間（分）。
const AUTHORIZE_TTL_MINUTES: i64 = 10;
/// ログインチケット（コールバック直後に引き換える）の有効期間（分）。
const LOGIN_TICKET_TTL_MINUTES: i64 = 5;
/// 新規登録チケット（ユーザー名を決める間持つ）の有効期間（分）。
const REGISTER_TICKET_TTL_MINUTES: i64 = 15;

pub const KIND_AUTHORIZE: &str = "authorize";
pub const KIND_LOGIN_TICKET: &str = "login_ticket";
pub const KIND_REGISTER_TICKET: &str = "register_ticket";

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OidcLink {
    pub user_id: i64,
    pub provider: String,
    pub subject: String,
    pub email: String,
    pub created_at: DateTime<Utc>,
}

/// `link` の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkOutcome {
    Linked,
    /// そのプロバイダアカウント（`sub`）は、すでに（別の、または同じ）ユーザーに紐付いている。
    SubjectTaken,
    /// このユーザーは、すでにそのプロバイダのアカウントを紐付けている。
    UserAlreadyLinked,
    /// プロバイダ側のメールアドレスが、他のユーザー（転入中の確保を含む）のメールアドレス。
    EmailTaken,
}

pub async fn find_by_subject(
    pool: &PgPool,
    provider: &str,
    subject: &str,
) -> Result<Option<OidcLink>, sqlx::Error> {
    sqlx::query_as(
        "SELECT user_id, provider, subject, email, created_at
         FROM user_oidc_links WHERE provider = $1 AND subject = $2",
    )
    .bind(provider)
    .bind(subject)
    .fetch_optional(pool)
    .await
}

pub async fn find_for_user(
    pool: &PgPool,
    user_id: i64,
    provider: &str,
) -> Result<Option<OidcLink>, sqlx::Error> {
    sqlx::query_as(
        "SELECT user_id, provider, subject, email, created_at
         FROM user_oidc_links WHERE user_id = $1 AND provider = $2",
    )
    .bind(user_id)
    .bind(provider)
    .fetch_optional(pool)
    .await
}

/// `email`（正規化済み）が、`user_id` 以外のユーザーに紐付いたプロバイダ側のメールアドレスか。
/// 登録・メールアドレス変更の SERIALIZABLE トランザクションの中で呼ぶ。`user_id` が
/// `None` なら、どのユーザーとも重ならないことを確かめる。
pub(crate) async fn email_linked_to_other(
    conn: &mut PgConnection,
    email: &str,
    user_id: Option<i64>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM user_oidc_links
             WHERE email = $1 AND user_id IS DISTINCT FROM $2
         )",
    )
    .bind(email_norm::normalize(email))
    .bind(user_id)
    .fetch_one(conn)
    .await
}

/// ユーザーのメールアドレスとして使えるか（他ユーザーに紐付いたプロバイダ側のメール
/// アドレスと重ならないか）の利用者向け早期判定。最終的な排他は書き込む側の
/// SERIALIZABLE トランザクションが担う。
pub async fn email_linked_to_other_user(
    pool: &PgPool,
    email: &str,
    user_id: Option<i64>,
) -> Result<bool, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    email_linked_to_other(&mut conn, email, user_id).await
}

/// プロバイダ側のメールアドレスが、`user_id` 以外のユーザー（転入中の確保を含む）の
/// メールアドレスとして登録済みか。
async fn email_registered_to_other(
    conn: &mut PgConnection,
    normalized_email: &str,
    user_id: Option<i64>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM local_email_claims
             WHERE email = ANY($1) AND user_id IS DISTINCT FROM $2
         )",
    )
    .bind(email_norm::stored_variants(normalized_email))
    .bind(user_id)
    .fetch_one(conn)
    .await
}

/// プロバイダ側のメールアドレスがすでにだれかのメールアドレスか（新規登録の早期判定用）。
pub async fn email_registered_to_anyone(
    pool: &PgPool,
    normalized_email: &str,
) -> Result<bool, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    email_registered_to_other(&mut conn, normalized_email, None).await
}

pub(crate) async fn insert_link(
    conn: &mut PgConnection,
    user_id: i64,
    provider: &str,
    subject: &str,
    normalized_email: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO user_oidc_links (user_id, provider, subject, email)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(user_id)
    .bind(provider)
    .bind(subject)
    .bind(normalized_email)
    .execute(conn)
    .await
    .map(|_| ())
}

/// 既存ユーザーにプロバイダのアカウントを紐付ける。
pub async fn link(
    pool: &PgPool,
    user_id: i64,
    provider: &str,
    subject: &str,
    email: &str,
) -> Result<LinkOutcome, sqlx::Error> {
    let normalized = email_norm::normalize(email);
    retry_on_serialization_failure(|| async {
        let mut tx = begin_serializable(pool).await?;
        let subject_taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM user_oidc_links WHERE provider = $1 AND subject = $2
             )",
        )
        .bind(provider)
        .bind(subject)
        .fetch_one(&mut *tx)
        .await?;
        if subject_taken {
            return Ok(LinkOutcome::SubjectTaken);
        }
        let user_linked: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM user_oidc_links WHERE user_id = $1 AND provider = $2
             )",
        )
        .bind(user_id)
        .bind(provider)
        .fetch_one(&mut *tx)
        .await?;
        if user_linked {
            return Ok(LinkOutcome::UserAlreadyLinked);
        }
        if email_registered_to_other(&mut tx, &normalized, Some(user_id)).await? {
            return Ok(LinkOutcome::EmailTaken);
        }
        insert_link(&mut tx, user_id, provider, subject, &normalized).await?;
        tx.commit().await?;
        Ok(LinkOutcome::Linked)
    })
    .await
}

/// 紐付けを外す。外す行があれば `true`。
pub async fn unlink(pool: &PgPool, user_id: i64, provider: &str) -> Result<bool, sqlx::Error> {
    sqlx::query("DELETE FROM user_oidc_links WHERE user_id = $1 AND provider = $2")
        .bind(user_id)
        .bind(provider)
        .execute(pool)
        .await
        .map(|r| r.rows_affected() > 0)
}

/// ログインのたびに、プロバイダが返した最新のメールアドレスで更新する。ユーザーのメール
/// アドレスと重なっても拒否しない（すでに重なってしまった事実を内部状態に反映し、
/// 困ったアドレスのユーザーが別のアドレスへ変えたあとで元に戻るのを防ぐ）。
pub async fn touch_login(
    pool: &PgPool,
    provider: &str,
    subject: &str,
    email: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE user_oidc_links SET email = $3 WHERE provider = $1 AND subject = $2")
        .bind(provider)
        .bind(subject)
        .bind(email_norm::normalize(email))
        .execute(pool)
        .await
        .map(|_| ())
}

/// 一時状態を保存する（ついでに期限切れを掃除する）。有効期間は種別ごとの定数。
pub async fn save_flow(
    pool: &PgPool,
    token: Uuid,
    kind: &str,
    user_id: Option<i64>,
    state: serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM oidc_flows WHERE expires_at <= now()")
        .execute(pool)
        .await?;
    let ttl = match kind {
        KIND_AUTHORIZE => AUTHORIZE_TTL_MINUTES,
        KIND_REGISTER_TICKET => REGISTER_TICKET_TTL_MINUTES,
        _ => LOGIN_TICKET_TTL_MINUTES,
    };
    sqlx::query(
        "INSERT INTO oidc_flows (token, kind, user_id, state, expires_at)
         VALUES ($1, $2, $3, $4, now() + make_interval(mins => $5::int))",
    )
    .bind(token)
    .bind(kind)
    .bind(user_id)
    .bind(state)
    .bind(ttl as i32)
    .execute(pool)
    .await
    .map(|_| ())
}

/// 有効な一時状態を一度だけ消費して `(user_id, state)` を返す。
pub async fn consume_flow(
    pool: &PgPool,
    token: Uuid,
    kind: &str,
) -> Result<Option<(Option<i64>, serde_json::Value)>, sqlx::Error> {
    sqlx::query_as(
        "DELETE FROM oidc_flows
         WHERE token = $1 AND kind = $2 AND expires_at > now()
         RETURNING user_id, state",
    )
    .bind(token)
    .bind(kind)
    .fetch_optional(pool)
    .await
}

/// 有効な一時状態を消費せずに読む（新規登録画面が、確保済みのメールアドレスを表示する用）。
pub async fn peek_flow(
    pool: &PgPool,
    token: Uuid,
    kind: &str,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT state FROM oidc_flows WHERE token = $1 AND kind = $2 AND expires_at > now()",
    )
    .bind(token)
    .bind(kind)
    .fetch_optional(pool)
    .await
}
