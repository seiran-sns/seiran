use axum::http::HeaderMap;
use seiran_common::repository::{hash_app_token, AppTokenRepository, UserRepository};
use seiran_common::LocalAuthProvider;
use uuid::Uuid;

use crate::error::ApiError;

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: i64,
    pub email: String,
}

/// JWT 検証 + suspended（凍結）チェック。認証必須エンドポイントのほぼ全てがこれを通る
/// （`AuthedUser` extractor 経由・直接呼び出し双方）ため、ここ1箇所で「凍結中は全API拒否」を
/// 実現する。`GET /api/auth/me` だけは凍結中でも自分の状態を確認できる必要があるため、
/// suspendedチェックを行わない `extract_auth_allow_suspended` を直接使う（ユーザー凍結
/// リモート対応、#凍結統一）。
pub async fn extract_auth(
    headers: &HeaderMap,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
    users: &dyn UserRepository,
) -> Result<AuthUser, ApiError> {
    let user = extract_auth_allow_suspended(headers, auth, app_tokens, users).await?;

    if users
        .is_suspended_by_user_id(user.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
    {
        return Err(ApiError::Forbidden("ACCOUNT_SUSPENDED"));
    }

    Ok(user)
}

/// `extract_auth` からsuspendedチェックだけを除いたもの。`GET /api/auth/me`
/// （凍結中でも自分のユーザー名を表示してログアウトボタンだけの専用画面を出すために
/// 呼べる必要がある）専用。他のハンドラから呼ばないこと。
pub async fn extract_auth_allow_suspended(
    headers: &HeaderMap,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
    users: &dyn UserRepository,
) -> Result<AuthUser, ApiError> {
    let bearer = bearer_token(headers)?;
    authenticate_bearer(bearer, auth, app_tokens, users).await
}

/// `Authorization: Bearer` の値を取り出す。
fn bearer_token(headers: &HeaderMap) -> Result<&str, ApiError> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(ApiError::Unauthorized("Authorization ヘッダーが必要です"))
}

/// Bearer の値（JWT・ランダム文字列のアプリトークン・Misskey 旧来 app 認証のハッシュ）から
/// ユーザーを特定する。ヘッダー以外（WebSocket のクエリ、multipart のフィールド）で渡された
/// トークンもこれで検証し、失効・退会の扱いをヘッダーと揃える。
pub async fn authenticate_bearer(
    bearer: &str,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
    users: &dyn UserRepository,
) -> Result<AuthUser, ApiError> {
    let user = match auth.verify_token_ignoring_exp(bearer) {
        Ok(verified) => {
            // #60: MiAuth 発行分は app_tokens に記録され、無効化されていれば拒否する。
            // 記録が無ければ自社ログイン等の管理対象外トークンなのでそのまま先へ進める。
            if app_tokens
                .status(verified.jti)
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?
                == Some(true)
            {
                return Err(ApiError::Unauthorized("トークンが無効化されています"));
            }

            // パスワード変更・リセットより前に発行されたトークンを一括拒否する
            // （token_valid_after が未設定なら制約なし）。
            if let Some(valid_after) = users
                .find_token_valid_after(verified.user_id)
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?
            {
                if (verified.iat as i64) < valid_after.timestamp() {
                    return Err(ApiError::Unauthorized(
                        "パスワード変更により無効化されたトークンです",
                    ));
                }
            }

            AuthUser {
                user_id: verified.user_id,
                email: verified.email,
            }
        }
        // JWT でない値は、ランダム文字列のアプリトークン（DB には sha256 だけ保存）か、
        // Misskey 旧来 app 認証フロー（`handlers::misskey::app_auth`）のハッシュ。
        // 後者のクライアントは生のアクセストークンではなく `sha256(accessToken + appSecret)`
        // を送ってくる（本家 Misskey の `AuthenticateService` も同じ形式を `hash` 列との
        // 照合で受け付ける）ため、JWT として検証できなかった値はこの形式として引き当てる。
        // 発行時刻を持たないため token_valid_after（パスワード変更時の一括失効）は
        // 適用できず、`app_tokens.revoked_at` による明示的な無効化のみが失効手段になる。
        Err(_) => {
            if let Some(owner) = app_tokens
                .find_owner_by_token_hash(&hash_app_token(bearer))
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?
            {
                // パスワード変更・リセットより前に発行されたトークンを一括拒否する。
                if let Some(valid_after) = users
                    .find_token_valid_after(owner.user_id)
                    .await
                    .map_err(|e| ApiError::Internal(e.to_string()))?
                {
                    if owner.created_at < valid_after {
                        return Err(ApiError::Unauthorized(
                            "パスワード変更により無効化されたトークンです",
                        ));
                    }
                }
                AuthUser {
                    user_id: owner.user_id,
                    email: owner.email,
                }
            } else {
                let (user_id, email) = app_tokens
                    .find_user_by_misskey_hash(bearer)
                    .await
                    .map_err(|e| ApiError::Internal(e.to_string()))?
                    .ok_or(ApiError::Unauthorized("トークンが無効です"))?;
                AuthUser { user_id, email }
            }
        }
    };

    // 退会済みアカウントは、退会前に発行済みのトークンであっても以降の認証を拒否する（#242）。
    if users
        .is_withdrawn_by_user_id(user.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
    {
        return Err(ApiError::Unauthorized("退会済みのアカウントです"));
    }

    Ok(user)
}

/// JWT 検証 + role が `allowed` のいずれかであることをチェックする。
/// 該当しなければ 403 Forbidden を返す。
async fn require_role_in(
    headers: &HeaderMap,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
    users: &dyn UserRepository,
    allowed: &[&str],
) -> Result<AuthUser, ApiError> {
    let user = extract_auth(headers, auth, app_tokens, users).await?;
    let role = users
        .find_role_by_user_id(user.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .unwrap_or_default();
    if !allowed.contains(&role.as_str()) {
        return Err(ApiError::Forbidden("ADMIN_REQUIRED"));
    }
    Ok(user)
}

/// JWT 検証 + role = 'admin' チェック。
/// admin 以外は 403 Forbidden を返す。
pub async fn require_admin(
    headers: &HeaderMap,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
    users: &dyn UserRepository,
) -> Result<AuthUser, ApiError> {
    require_role_in(headers, auth, app_tokens, users, &["admin"]).await
}

/// JWT 検証 + 絵文字管理権限（admin / moderator / emoji-editor）チェック（#179）。
/// いずれでもなければ 403 Forbidden を返す。
pub async fn require_emoji_admin(
    headers: &HeaderMap,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
    users: &dyn UserRepository,
) -> Result<AuthUser, ApiError> {
    require_role_in(headers, auth, app_tokens, users, EMOJI_ADMIN_ROLES).await
}

/// 絵文字管理ができるロール。
pub const EMOJI_ADMIN_ROLES: &[&str] = &["admin", "moderator", "emoji-editor"];

/// JWT 検証 + 通報対応権限（admin / moderator）チェック（#179）。
/// moderator は調停者として通報の閲覧・対応（凍結・投稿削除・連合転送を含む）を行える。
/// いずれでもなければ 403 Forbidden を返す。
pub async fn require_report_moderator(
    headers: &HeaderMap,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
    users: &dyn UserRepository,
) -> Result<AuthUser, ApiError> {
    require_role_in(headers, auth, app_tokens, users, &["admin", "moderator"]).await
}

/// Bearer の値が指す `app_tokens.id`（JWT なら `jti`、ランダム文字列なら照合した行の id）。
/// 値が不正・無効化済みなら `None`。トークン単位の操作（Mastodon の取り消し等）用。
pub async fn app_token_id(
    bearer: &str,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
) -> Result<Option<Uuid>, ApiError> {
    if let Ok(verified) = auth.verify_token_ignoring_exp(bearer) {
        return Ok(Some(verified.jti));
    }
    Ok(app_tokens
        .find_owner_by_token_hash(&hash_app_token(bearer))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map(|o| o.id))
}

/// リクエストのトークンを発行したアプリの名前。自社ログインのトークンなら `None`。
/// トークンの検証はしないので、認証済みのリクエストに対してだけ使う。
pub async fn app_client_name(
    headers: &HeaderMap,
    auth: &LocalAuthProvider,
    app_tokens: &dyn AppTokenRepository,
) -> Result<Option<String>, ApiError> {
    let bearer = bearer_token(headers)?;
    let jti = auth
        .verify_token_ignoring_exp(bearer)
        .ok()
        .map(|verified| verified.jti);
    app_tokens
        .find_client_name(bearer, jti)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))
}
