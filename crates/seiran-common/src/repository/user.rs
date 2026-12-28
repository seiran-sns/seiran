use crate::edit_diff::{Edit, EditConflict};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// 新規ローカルアカウントの作成内容（`create_account`）。
pub struct NewAccount<'a> {
    pub email: &'a str,
    /// 外部プロバイダ経由の登録ではパスワードを持たない（`None`）。
    pub password_hash: Option<&'a str>,
    pub role: &'a str,
    pub actor: &'a crate::repository::actor::NewLocalActor<'a>,
    pub pending_did: Option<&'a crate::repository::did_provision::NewPendingDid<'a>>,
    /// 登録画面の利用規約同意チェックボックスがONだった場合のみ`Some`
    /// （`terms_of_service_agreements`への証跡記録も同じトランザクションに含める）。
    pub agreed_tos_text: Option<&'a str>,
    /// 外部プロバイダのアカウントを紐付けて作る場合の `(provider, subject)`。
    pub oidc: Option<(&'a str, &'a str)>,
}

/// `create_account` の失敗。
#[derive(Debug, thiserror::Error)]
pub enum AccountCreateError {
    /// メールアドレスが、他のユーザーに紐付いた外部プロバイダ側のメールアドレスと重なる。
    #[error("メールアドレスが他のユーザーに紐付いた外部アカウントのものと重なる")]
    EmailLinkedToOidc,
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// 新規ローカルアカウント（users 行＋ローカル actors 行）を1トランザクションで作成し、
/// users.id を返す。別々に挿入すると、同名ユーザーの同時登録で actors 側だけが一意制約違反に
/// なった際に actor の無い users 行が残り、そのメールアドレスは以後登録もログインもできなく
/// なる。ユーザー名・メールアドレスは名簿（`account_claims`）にも同じトランザクションで
/// 入れ、転入中の名前・メールと重なれば主キー違反になる。一意制約違反はそのまま
/// `AccountCreateError::Db`として返す（呼び出し側で`USERNAME_TAKEN`等へ変換する）。
///
/// 他ユーザーに紐付いた外部プロバイダ側のメールアドレスとの重なりは DB の制約で表せない
/// （`repository::oidc`）ため、SERIALIZABLE トランザクションで確かめ、直列化失敗はやり直す。
pub async fn create_account(
    pool: &PgPool,
    account: &NewAccount<'_>,
) -> Result<i64, AccountCreateError> {
    crate::db::retry_on_serialization_failure(|| create_account_once(pool, account))
        .await
        .map_err(AccountCreateError::Db)?
}

async fn create_account_once(
    pool: &PgPool,
    account: &NewAccount<'_>,
) -> Result<Result<i64, AccountCreateError>, sqlx::Error> {
    let actor = account.actor;
    let mut tx = crate::db::begin_serializable(pool).await?;
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (email, password_hash, role, created_at, updated_at)
         VALUES ($1, $2, $3::user_role, NOW(), NOW())
         RETURNING id",
    )
    .bind(account.email)
    .bind(account.password_hash)
    .bind(account.role)
    .fetch_one(&mut *tx)
    .await?;
    if crate::repository::oidc::email_linked_to_other(&mut tx, account.email, Some(user_id)).await?
    {
        return Ok(Err(AccountCreateError::EmailLinkedToOidc));
    }
    crate::repository::actor::insert_local_actor_row(&mut tx, user_id, actor).await?;
    crate::repository::account_claims::insert_account_claims(
        &mut tx,
        actor.username,
        actor.id,
        account.email,
        user_id,
    )
    .await?;
    if let Some((provider, subject)) = account.oidc {
        crate::repository::oidc::insert_link(
            &mut tx,
            user_id,
            provider,
            subject,
            &crate::email_norm::normalize(account.email),
        )
        .await?;
    }
    if let Some(p) = account.pending_did {
        crate::repository::did_provision::insert_pending_row(&mut tx, actor.id, p).await?;
    }
    if let Some(text) = account.agreed_tos_text {
        crate::repository::terms_of_service::record_agreement_tx(&mut tx, user_id, text).await?;
    }
    tx.commit().await?;
    Ok(Ok(user_id))
}

/// パスワードで登録する通常のアカウント作成（`create_account`の薄いラッパー）。
pub async fn create_local_account(
    pool: &PgPool,
    email: &str,
    password_hash: &str,
    role: &str,
    actor: &crate::repository::actor::NewLocalActor<'_>,
    pending_did: Option<&crate::repository::did_provision::NewPendingDid<'_>>,
    agreed_tos_text: Option<&str>,
) -> Result<i64, AccountCreateError> {
    create_account(
        pool,
        &NewAccount {
            email,
            password_hash: Some(password_hash),
            role,
            actor,
            pending_did,
            agreed_tos_text,
            oidc: None,
        },
    )
    .await
}

/// ログイン処理用の users + actors 結合行。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LoginRow {
    pub id: i64,
    pub email: String,
    pub password_hash: Option<String>,
    pub username: String,
}

/// 管理画面ユーザー一覧（`GET /api/admin/users`）用の users + actors 結合行。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AdminUserRow {
    pub id: i64,
    pub email: String,
    pub role: String,
    /// 凍結日時（実体は対応するローカル `actors.suspended_at`）。
    pub suspended_at: Option<DateTime<Utc>>,
    /// `actors.id`。`actors` へのLEFT JOINが不一致の場合のみ`None`（アバター未設定時の
    /// フォールバックURL組み立てに使う）。
    pub actor_id: Option<i64>,
    pub domain: Option<String>,
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub totp_enabled: bool,
    pub passkey_count: i64,
    /// 表示名中のカスタム絵文字（`:shortcode:`）→画像URLマップ（#186）。
    pub emoji_map: Option<serde_json::Value>,
    /// 退会済み日時（#242）。管理画面は一般ユーザー向け可視性ルールの対象外のため
    /// 退会済みユーザーも一覧に表示し続けるが、判別できるようこの値を返す。
    pub withdrawn_at: Option<DateTime<Utc>>,
}

#[async_trait]
pub trait UserRepository: Send + Sync {
    /// メールアドレスが登録済みかを返す。
    async fn email_exists(&self, email: &str) -> Result<bool, sqlx::Error>;

    /// 登録済みユーザー総数を返す（セットアップ状態チェック用）。
    async fn count(&self) -> Result<i64, sqlx::Error>;

    /// 新規ユーザーを挿入し、その user_id を返す。role は 'quarantine' / 'silence' / 'user' / 'emoji-editor' / 'moderator' / 'admin'。
    async fn insert(
        &self,
        email: &str,
        password_hash: &str,
        role: &str,
    ) -> Result<i64, sqlx::Error>;

    /// ユーザー ID からロール文字列（"quarantine" / "silence" / "user" / "emoji-editor" / "moderator" / "admin"）を取得する。
    async fn find_role_by_user_id(&self, user_id: i64) -> Result<Option<String>, sqlx::Error>;

    /// ログイン用にメールアドレスでユーザー + ローカルアクターを取得する。
    async fn find_login_by_email(&self, email: &str) -> Result<Option<LoginRow>, sqlx::Error>;

    /// ログイン用にユーザーネームでユーザー + ローカルアクターを取得する。
    async fn find_login_by_username(&self, username: &str)
        -> Result<Option<LoginRow>, sqlx::Error>;

    /// メールアドレスから user_id を取得する（パスワードリセット申請用）。
    async fn find_id_by_email(&self, email: &str) -> Result<Option<i64>, sqlx::Error>;

    /// パスワードハッシュを更新する。パスワード変更で古いJWTを一括失効させるため、
    /// `token_valid_after` も同時に現在時刻へ更新する。
    async fn update_password_hash(
        &self,
        user_id: i64,
        password_hash: &str,
    ) -> Result<(), sqlx::Error>;

    /// JWT失効判定用の基準時刻を取得する（`token_valid_after`）。
    /// `None` は「制約なし」（一度もパスワード変更していない等）。
    async fn find_token_valid_after(
        &self,
        user_id: i64,
    ) -> Result<Option<DateTime<Utc>>, sqlx::Error>;

    /// `token_valid_after` を現在時刻へ更新し、それより前に発行された全JWT
    /// （このリクエストの認証に使ったトークン自身を含む）を一括失効させる。
    /// アカウント設定画面の「全セッションからログアウト」ボタン用（パスワード変更・
    /// リセット以外の明示的な一括失効操作）。
    async fn revoke_all_tokens(&self, user_id: i64) -> Result<(), sqlx::Error>;

    /// メールアドレスを更新する（設定画面からのメールアドレス変更確定用）。新しいアドレスが
    /// 他のアカウントか転入中のものなら何も変えずに `false`（`account_claims::change_email`）。
    async fn update_email(&self, user_id: i64, email: &str) -> Result<bool, sqlx::Error>;

    /// 管理画面のユーザー一覧をカーソルページネーションで返す（ID昇順）。
    /// `q` は表示名/ユーザー名/メールアドレスの部分一致絞り込み（`None`/空文字なら絞り込み無し）。
    /// `after_id` を渡すと、その ID より大きい行から返す（無限スクロール用カーソル）。
    async fn list_for_admin(
        &self,
        q: Option<&str>,
        after_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<AdminUserRow>, sqlx::Error>;

    /// 指定ロールのユーザーのローカルアクターIDを ID 昇順で返す（Misskey 互換
    /// `admin/show-users` 用）。
    async fn list_local_actor_ids_by_roles(
        &self,
        roles: &[String],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<i64>, sqlx::Error>;

    /// アカウントの凍結状態を更新する（実体は対応するローカル `actors.suspended_at`）。
    /// admin・moderator は凍結しない（`ActorRepository::set_suspended` と同じ）。
    async fn set_suspended(
        &self,
        user_id: i64,
        suspended: bool,
    ) -> Result<crate::repository::actor::SuspendOutcome, sqlx::Error>;

    /// ロール（`quarantine` / `silence` / `user` / `emoji-editor` / `moderator` / `admin`）を更新する。
    /// ロールの差分を当てる（`crate::edit_diff`）。現在値が編集前・編集後のどちらでもなければ
    /// 変えずに `Err(EditConflict)`（ユーザーが無いときも同じ）。
    async fn update_role(
        &self,
        user_id: i64,
        role: &Edit<String>,
    ) -> Result<Result<(), EditConflict>, sqlx::Error>;

    /// 表示言語設定（`ja` / `en`）を取得する。`None` は「自動」（ブラウザ設定に従う）。
    async fn find_language_preference_by_user_id(
        &self,
        user_id: i64,
    ) -> Result<Option<String>, sqlx::Error>;

    /// 表示言語設定の差分を当てる（`None` は「自動」、`crate::edit_diff`）。現在値が
    /// 編集前・編集後のどちらでもなければ変えずに `Err(EditConflict)`。
    async fn update_language_preference(
        &self,
        user_id: i64,
        language: &Edit<Option<String>>,
    ) -> Result<Result<(), EditConflict>, sqlx::Error>;

    /// 「今後は表示しない」にしたガイドのキー一覧（`guides::HIDEABLE_GUIDES` のうち）。
    async fn find_hidden_guides(&self, user_id: i64) -> Result<Vec<String>, sqlx::Error>;

    /// ガイドの非表示状態を切り替え、更新後の一覧を返す。冪等（既に同じ状態なら変わらない）。
    async fn set_guide_hidden(
        &self,
        user_id: i64,
        key: &str,
        hidden: bool,
    ) -> Result<Vec<String>, sqlx::Error>;

    /// 投稿のボタンバーの下にワンタッチリアクションバー（よく使う絵文字）を出すか。
    async fn find_show_quick_reactions(&self, user_id: i64) -> Result<bool, sqlx::Error>;

    /// ワンタッチリアクションバーの表示設定を更新する。
    async fn update_show_quick_reactions(
        &self,
        user_id: i64,
        show: bool,
    ) -> Result<(), sqlx::Error>;

    /// 絵文字リアクションを使うか（オフなら❤️だけで反応し、付いたリアクションも表示しない）。
    async fn find_use_emoji_reactions(&self, user_id: i64) -> Result<bool, sqlx::Error>;

    /// 絵文字リアクションを使うかの設定を更新する。
    async fn update_use_emoji_reactions(
        &self,
        user_id: i64,
        enabled: bool,
    ) -> Result<(), sqlx::Error>;

    /// 最終ログイン成功時刻を取得する（ブルートフォース判定ウィンドウの起点用、#223）。
    async fn find_last_login_success_at(
        &self,
        user_id: i64,
    ) -> Result<Option<DateTime<Utc>>, sqlx::Error>;

    /// 最終ログイン成功時刻を現在時刻へ更新する。ログイン成功でブルートフォース試行の
    /// 種類数カウントをリセットするため、パスワード認証成功時・TOTP検証成功時の両方で呼ぶ。
    async fn touch_last_login_success(&self, user_id: i64) -> Result<(), sqlx::Error>;

    /// ブラウザのタイムゾーン（IANA 名。呼び出し側が名前を確かめてから渡す）を記録する。
    async fn set_time_zone(&self, user_id: i64, time_zone: &str) -> Result<(), sqlx::Error>;

    /// 記録したタイムゾーン（IANA 名）。未記録なら `None`。
    async fn find_time_zone(&self, user_id: i64) -> Result<Option<String>, sqlx::Error>;

    /// アカウントが凍結中かを返す（`extract_auth` の全API拒否判定、プロフィールページの
    /// 【凍結中】インジケーター用。実体は対応するローカル `actors.suspended_at`）。
    async fn is_suspended_by_user_id(&self, user_id: i64) -> Result<bool, sqlx::Error>;

    /// ローカルアクターが退会済み（`actors.withdrawn_at` 設定済み）かを返す
    /// （退会後のログイン・トークン拒否用、#242）。ローカルアクターが存在しない場合は `false`。
    async fn is_withdrawn_by_user_id(&self, user_id: i64) -> Result<bool, sqlx::Error>;
}

pub struct PgUserRepository {
    pool: PgPool,
}

impl PgUserRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl UserRepository for PgUserRepository {
    async fn email_exists(&self, email: &str) -> Result<bool, sqlx::Error> {
        // 退会済みユーザーのメールアドレスは使える（名簿からも外れる）。
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT u.id FROM users u
             WHERE u.email = $1
               AND NOT EXISTS (SELECT 1 FROM actors a
                               WHERE a.user_id = u.id AND a.actor_type = 'local'
                                 AND a.withdrawn_at IS NOT NULL)
             LIMIT 1",
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    async fn count(&self) -> Result<i64, sqlx::Error> {
        let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.0)
    }

    async fn insert(
        &self,
        email: &str,
        password_hash: &str,
        role: &str,
    ) -> Result<i64, sqlx::Error> {
        let row: (i64,) = sqlx::query_as(
            "INSERT INTO users (email, password_hash, role, created_at, updated_at)
             VALUES ($1, $2, $3::user_role, NOW(), NOW())
             RETURNING id",
        )
        .bind(email)
        .bind(password_hash)
        .bind(role)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    async fn find_role_by_user_id(&self, user_id: i64) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(String,)> = sqlx::query_as("SELECT role::text FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(r,)| r))
    }

    async fn find_login_by_email(&self, email: &str) -> Result<Option<LoginRow>, sqlx::Error> {
        sqlx::query_as::<_, LoginRow>(
            "SELECT u.id, u.email, u.password_hash, a.username
             FROM users u
             JOIN actors a ON a.user_id = u.id AND a.actor_type = 'local'
             WHERE u.email = $1 AND a.withdrawn_at IS NULL
             LIMIT 1",
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_login_by_username(
        &self,
        username: &str,
    ) -> Result<Option<LoginRow>, sqlx::Error> {
        sqlx::query_as::<_, LoginRow>(
            "SELECT u.id, u.email, u.password_hash, a.username
             FROM users u
             JOIN actors a ON a.user_id = u.id AND a.actor_type::text = 'local'
             WHERE a.username = $1 AND a.withdrawn_at IS NULL",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_id_by_email(&self, email: &str) -> Result<Option<i64>, sqlx::Error> {
        let row: Option<(i64,)> = sqlx::query_as(
            "SELECT u.id FROM users u
             WHERE u.email = $1
               AND NOT EXISTS (SELECT 1 FROM actors a
                               WHERE a.user_id = u.id AND a.actor_type = 'local'
                                 AND a.withdrawn_at IS NOT NULL)
             LIMIT 1",
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(id,)| id))
    }

    async fn update_password_hash(
        &self,
        user_id: i64,
        password_hash: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE users SET password_hash = $1, updated_at = NOW(), token_valid_after = NOW() WHERE id = $2",
        )
            .bind(password_hash)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    async fn find_token_valid_after(
        &self,
        user_id: i64,
    ) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
        let row: Option<(Option<DateTime<Utc>>,)> =
            sqlx::query_as("SELECT token_valid_after FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(v,)| v))
    }

    async fn revoke_all_tokens(&self, user_id: i64) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE users SET token_valid_after = NOW() WHERE id = $1")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    async fn update_email(&self, user_id: i64, email: &str) -> Result<bool, sqlx::Error> {
        crate::repository::account_claims::change_email(&self.pool, user_id, email).await
    }

    async fn list_for_admin(
        &self,
        q: Option<&str>,
        after_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<AdminUserRow>, sqlx::Error> {
        // リスト機能のメンバー追加サジェスト（`actor_search.rs::search_actors`）と同じ
        // 「LOWER(...) LIKE LOWER($) ESCAPE '\'」の部分一致ロジックを、表示名/ユーザー名/
        // メールアドレスの結合文字列に適用する。
        let pattern = q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", escape_like(s)));

        sqlx::query_as::<_, AdminUserRow>(
            "SELECT u.id, u.email, u.role::text AS role, a.suspended_at, a.id AS actor_id, a.domain,
                    a.username, a.display_name,
                    COALESCE(rtrim(sp.public_url, '/') || '/' || mf.storage_key, a.avatar_url)
                        AS avatar_url,
                    EXISTS (
                        SELECT 1 FROM user_totp t
                        WHERE t.user_id = u.id AND t.enabled
                    ) AS totp_enabled,
                    (
                        SELECT COUNT(*) FROM user_passkeys p
                        WHERE p.user_id = u.id
                    ) AS passkey_count,
                    a.emoji_map, a.withdrawn_at
             FROM users u
             LEFT JOIN actors a ON a.user_id = u.id AND a.actor_type::text = 'local'
             LEFT JOIN media_files mf ON mf.id = a.avatar_media_id
             LEFT JOIN storage_providers sp ON sp.id = mf.storage_provider_id
             WHERE u.id > COALESCE($1::bigint, 0)
               AND (
                 $2::text IS NULL
                 OR LOWER(
                      COALESCE(a.display_name, '') || E'\\n' || u.email
                      || CASE WHEN a.username IS NOT NULL THEN E'\\n@' || a.username ELSE '' END
                    ) LIKE LOWER($2) ESCAPE '\\'
               )
             ORDER BY u.id
             LIMIT $3",
        )
        .bind(after_id)
        .bind(pattern)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    async fn list_local_actor_ids_by_roles(
        &self,
        roles: &[String],
        limit: i64,
        offset: i64,
    ) -> Result<Vec<i64>, sqlx::Error> {
        sqlx::query_scalar::<_, i64>(
            "SELECT a.id
             FROM users u
             JOIN actors a ON a.user_id = u.id AND a.actor_type::text = 'local'
             WHERE u.role::text = ANY($1)
             ORDER BY a.id
             LIMIT $2 OFFSET $3",
        )
        .bind(roles)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
    }

    async fn set_suspended(
        &self,
        user_id: i64,
        suspended: bool,
    ) -> Result<crate::repository::actor::SuspendOutcome, sqlx::Error> {
        use crate::repository::actor::{set_suspended_sql, suspend_outcome};
        sqlx::query_as(set_suspended_sql!(
            "a.user_id = $2 AND a.actor_type::text = 'local'"
        ))
        .bind(suspended)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map(suspend_outcome)
    }

    async fn update_role(
        &self,
        user_id: i64,
        role: &Edit<String>,
    ) -> Result<Result<(), EditConflict>, sqlx::Error> {
        if role.is_unchanged() {
            return Ok(Ok(()));
        }
        let result = sqlx::query(
            "UPDATE users SET role = $2::user_role WHERE id = $1
               AND (NOT $3 OR role::text = $4 OR role::text = $2)",
        )
        .bind(user_id)
        .bind(role.target())
        .bind(role.expected().is_some())
        .bind(role.expected())
        .execute(&self.pool)
        .await?;
        Ok(if result.rows_affected() > 0 {
            Ok(())
        } else {
            Err(EditConflict)
        })
    }

    async fn find_language_preference_by_user_id(
        &self,
        user_id: i64,
    ) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT language_preference FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(v,)| v))
    }

    async fn update_language_preference(
        &self,
        user_id: i64,
        language: &Edit<Option<String>>,
    ) -> Result<Result<(), EditConflict>, sqlx::Error> {
        if language.is_unchanged() {
            return Ok(Ok(()));
        }
        let result = sqlx::query(
            "UPDATE users SET language_preference = $2, updated_at = NOW() WHERE id = $1
               AND (NOT $3
                    OR language_preference IS NOT DISTINCT FROM $4
                    OR language_preference IS NOT DISTINCT FROM $2)",
        )
        .bind(user_id)
        .bind(language.target())
        .bind(language.expected().is_some())
        .bind(language.expected().cloned().flatten())
        .execute(&self.pool)
        .await?;
        Ok(if result.rows_affected() > 0 {
            Ok(())
        } else {
            Err(EditConflict)
        })
    }

    async fn find_hidden_guides(&self, user_id: i64) -> Result<Vec<String>, sqlx::Error> {
        let row: Option<(Vec<String>,)> =
            sqlx::query_as("SELECT hidden_guides FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(v,)| v).unwrap_or_default())
    }

    async fn set_guide_hidden(
        &self,
        user_id: i64,
        key: &str,
        hidden: bool,
    ) -> Result<Vec<String>, sqlx::Error> {
        // 追加は「一度外してから末尾へ足す」ことで重複させない。1文なので同時操作でも壊れない。
        let (guides,): (Vec<String>,) = sqlx::query_as(
            "UPDATE users
             SET hidden_guides = CASE WHEN $3
                     THEN array_append(array_remove(hidden_guides, $2), $2)
                     ELSE array_remove(hidden_guides, $2) END,
                 updated_at = NOW()
             WHERE id = $1
             RETURNING hidden_guides",
        )
        .bind(user_id)
        .bind(key)
        .bind(hidden)
        .fetch_one(&self.pool)
        .await?;
        Ok(guides)
    }

    async fn find_show_quick_reactions(&self, user_id: i64) -> Result<bool, sqlx::Error> {
        let row: Option<(bool,)> =
            sqlx::query_as("SELECT show_quick_reactions FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(v,)| v).unwrap_or(true))
    }

    async fn update_show_quick_reactions(
        &self,
        user_id: i64,
        show: bool,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE users SET show_quick_reactions = $1, updated_at = NOW() WHERE id = $2")
            .bind(show)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    async fn find_use_emoji_reactions(&self, user_id: i64) -> Result<bool, sqlx::Error> {
        let row: Option<(bool,)> =
            sqlx::query_as("SELECT use_emoji_reactions FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(v,)| v).unwrap_or(true))
    }

    async fn update_use_emoji_reactions(
        &self,
        user_id: i64,
        enabled: bool,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE users SET use_emoji_reactions = $1, updated_at = NOW() WHERE id = $2")
            .bind(enabled)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    async fn find_last_login_success_at(
        &self,
        user_id: i64,
    ) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
        let row: Option<(Option<DateTime<Utc>>,)> =
            sqlx::query_as("SELECT last_login_success_at FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(v,)| v))
    }

    async fn touch_last_login_success(&self, user_id: i64) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE users SET last_login_success_at = NOW() WHERE id = $1")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    async fn set_time_zone(&self, user_id: i64, time_zone: &str) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE users SET time_zone = $2 WHERE id = $1")
            .bind(user_id)
            .bind(time_zone)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    async fn find_time_zone(&self, user_id: i64) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT time_zone FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await
            .map(Option::flatten)
    }

    async fn is_suspended_by_user_id(&self, user_id: i64) -> Result<bool, sqlx::Error> {
        let row: Option<(bool,)> = sqlx::query_as(
            "SELECT suspended_at IS NOT NULL FROM actors
             WHERE user_id = $1 AND actor_type::text = 'local'",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(v,)| v).unwrap_or(false))
    }

    async fn is_withdrawn_by_user_id(&self, user_id: i64) -> Result<bool, sqlx::Error> {
        let row: Option<(bool,)> = sqlx::query_as(
            "SELECT withdrawn_at IS NOT NULL FROM actors
             WHERE user_id = $1 AND actor_type::text = 'local'",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(v,)| v).unwrap_or(false))
    }
}

/// `ILIKE` パターン中の `%`/`_`/`\` をエスケープする（ユーザー入力をそのままワイルドカードに
/// しないため。`actor_search.rs::escape_like` と同一ロジック）。
pub(super) fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// ユーザーのパスワードハッシュ。ユーザーが無ければ `None`、パスワード未設定なら `Some(None)`。
pub async fn password_hash_of(
    pool: &sqlx::PgPool,
    user_id: i64,
) -> Result<Option<Option<String>>, sqlx::Error> {
    sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
}

/// 退会手続きに使う、ユーザーのローカルアクター。
#[derive(Debug, sqlx::FromRow)]
pub struct LocalActorForWithdraw {
    pub id: i64,
    pub username: String,
    pub at_did: Option<String>,
    pub withdrawn_at: Option<DateTime<Utc>>,
}

pub async fn local_actor_for_withdraw(
    pool: &sqlx::PgPool,
    user_id: i64,
) -> Result<Option<LocalActorForWithdraw>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id, a.username, a.at_did, a.withdrawn_at
         FROM actors a
         WHERE a.user_id = $1 AND a.actor_type = 'local'
         LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

/// 退会を DB に確定する: 全投稿の論理削除、`withdrawn_at` の設定、ブロック・ミュート・
/// リポストミュートの関係（自分発・自分宛の両方）、メールアドレスの名簿と外部プロバイダの紐付けの削除を
/// 1トランザクションで行う。
/// 関係まで消すのは「退会済みアクターは他者から存在しない」ため（相手側の一覧からも消える）。
pub async fn withdraw_local_actor(
    pool: &sqlx::PgPool,
    actor_id: i64,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE posts SET deleted_at = $1 WHERE actor_id = $2 AND deleted_at IS NULL")
        .bind(now)
        .bind(actor_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE actors SET withdrawn_at = $1 WHERE id = $2")
        .bind(now)
        .bind(actor_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM blocks WHERE blocker_actor_id = $1 OR blocked_actor_id = $1")
        .bind(actor_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM mutes WHERE muter_actor_id = $1 OR muted_actor_id = $1")
        .bind(actor_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM repost_mutes WHERE muter_actor_id = $1 OR muted_actor_id = $1")
        .bind(actor_id)
        .execute(&mut *tx)
        .await?;
    // メールアドレスを名簿から外し、ほかのユーザーが使えるようにする（ユーザー名は残す）。
    sqlx::query(
        "DELETE FROM local_email_claims c USING actors a
         WHERE a.id = $1 AND c.user_id = a.user_id",
    )
    .bind(actor_id)
    .execute(&mut *tx)
    .await?;
    // 外部プロバイダ（Google）との紐付けも解く。退会済みユーザーが紐付けていたアカウントを、
    // 別のユーザーが使えるようにするため（紐付けのメールアドレスによる他者の登録の制限も外れる）。
    sqlx::query(
        "DELETE FROM user_oidc_links l USING actors a
         WHERE a.id = $1 AND l.user_id = a.user_id",
    )
    .bind(actor_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

pub async fn email_of(pool: &sqlx::PgPool, user_id: i64) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
}

/// ユーザーのメールアドレスとローカルアクターのユーザー名。
pub async fn email_and_local_username(
    pool: &sqlx::PgPool,
    user_id: i64,
) -> Result<Option<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT u.email, a.username FROM users u
         JOIN actors a ON a.user_id = u.id AND a.actor_type = 'local'
         WHERE u.id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
}
