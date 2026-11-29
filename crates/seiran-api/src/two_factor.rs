//! 二段階認証の共通処理。Web のログイン（`/api/auth/login` → `/api/auth/totp/verify`）と
//! AT Protocol の `com.atproto.server.createSession`（`authFactorToken`）が同じ判定・コード照合を
//! 使う。入力欄は1つで、認証アプリの6桁コード・メールで届いた6桁コード・リカバリーコードの
//! どれでも受け付ける。

use chrono::{Duration, Utc};
use sha2::Digest;

use seiran_common::{
    generate_snowflake_id, repository::email_short_code, repository::two_factor, totp as totp_util,
    LocalAuthProvider,
};

use crate::{
    error::ApiError,
    mailer,
    middleware::ClientIp,
    rate_limit::{self, AttemptKind},
    AppState,
};

/// ログイン用メールコードの `email_short_codes.purpose`。
const EMAIL_CODE_PURPOSE: &str = "two_factor";
const EMAIL_CODE_TTL_MINUTES: i64 = 15;
/// 同じ宛先へメールコードを続けて送らない間隔（メール爆撃対策）。この間は送り済みのコードが有効。
const EMAIL_CODE_RESEND_INTERVAL_SECONDS: i64 = 30;

/// 使える二段階認証の方式。
#[derive(Debug, Clone, Copy)]
pub struct TwoFactorMethods {
    pub totp: bool,
    /// メールによる二段階認証。設定が有効でも SMTP が無いとコードを送れないので、
    /// SMTP 設定済みのときだけ `true`。
    pub email: bool,
}

impl TwoFactorMethods {
    pub fn required(&self) -> bool {
        self.totp || self.email
    }
}

/// ログインしようとしているローカルユーザー。
pub struct TwoFactorSubject {
    pub user_id: i64,
    pub actor_id: i64,
    pub username: String,
    pub email: String,
}

pub async fn find_subject(state: &AppState, user_id: i64) -> Result<TwoFactorSubject, ApiError> {
    let internal = |e: sqlx::Error| ApiError::Internal(e.to_string());
    let actor = state
        .actors
        .find_local_by_user_id(user_id)
        .await
        .map_err(internal)?
        .ok_or(ApiError::Unauthorized("INVALID_CREDENTIALS"))?;
    let email = seiran_common::repository::user::email_of(&state.db, user_id)
        .await
        .map_err(internal)?
        .ok_or(ApiError::Unauthorized("INVALID_CREDENTIALS"))?;
    Ok(TwoFactorSubject {
        user_id,
        actor_id: actor.id,
        username: actor.username,
        email,
    })
}

pub async fn email_available(state: &AppState) -> bool {
    mailer::is_smtp_configured(&state.site_settings.get_all().await.unwrap_or_default())
}

pub async fn methods(state: &AppState, user_id: i64) -> Result<TwoFactorMethods, ApiError> {
    let internal = |e: sqlx::Error| ApiError::Internal(e.to_string());
    let totp = state
        .totp
        .find_by_user_id(user_id)
        .await
        .map_err(internal)?
        .is_some_and(|(_, enabled)| enabled);
    let email = two_factor::email_2fa_enabled(&state.db, user_id)
        .await
        .map_err(internal)?
        && email_available(state).await;
    Ok(TwoFactorMethods { totp, email })
}

fn hash_code(code: &str) -> String {
    hex::encode(sha2::Sha256::digest(code.as_bytes()))
}

/// メールコードを発行して送る。直前に送ったばかりなら（コードはまだ有効なので）送り直さず
/// `Ok(false)` を返す。送れたら `Ok(true)`。メール送信に失敗したら発行分を取り消して `Err`。
pub async fn send_email_code(
    state: &AppState,
    subject: &TwoFactorSubject,
    language: &str,
) -> Result<bool, ApiError> {
    let internal = |e: sqlx::Error| ApiError::Internal(e.to_string());
    if email_short_code::issued_recently(
        &state.db,
        subject.actor_id,
        EMAIL_CODE_PURPOSE,
        EMAIL_CODE_RESEND_INTERVAL_SECONDS,
    )
    .await
    .map_err(internal)?
    {
        return Ok(false);
    }

    let code = format!("{:06}", uuid::Uuid::new_v4().as_u128() % 1_000_000);
    let now = Utc::now();
    state
        .email_short_codes
        .issue(
            generate_snowflake_id(now),
            subject.actor_id,
            EMAIL_CODE_PURPOSE,
            &hash_code(&code),
            now + Duration::minutes(EMAIL_CODE_TTL_MINUTES),
            now,
        )
        .await
        .map_err(internal)?;

    let smtp_settings = state.site_settings.get_all().await.unwrap_or_default();
    if let Err(e) =
        mailer::send_two_factor_code(&smtp_settings, language, &subject.email, &code).await
    {
        tracing::error!("[two-factor] 確認コード送信失敗: {}", e);
        let _ = state
            .email_short_codes
            .revoke(subject.actor_id, EMAIL_CODE_PURPOSE)
            .await;
        return Err(ApiError::ServiceUnavailable("EMAIL_SEND_FAILED"));
    }
    Ok(true)
}

fn is_six_digits(code: &str) -> bool {
    code.len() == 6 && code.chars().all(|c| c.is_ascii_digit())
}

/// 入力されたコードを照合する。`totp` は認証アプリの6桁コード、`email` はメールの6桁コード、
/// それ以外（`nnnn-nnnn`）はリカバリーコード。ブルートフォース対策は TOTP と同じ試行種別で数える。
pub async fn verify_code(
    state: &AppState,
    ip: &ClientIp,
    subject: &TwoFactorSubject,
    code: &str,
) -> Result<bool, ApiError> {
    let internal = |e: sqlx::Error| ApiError::Internal(e.to_string());

    let window_reset_at = rate_limit::window_reset_at(state, subject.user_id).await;
    rate_limit::check_and_record_credential_attempt(
        state,
        AttemptKind::Totp,
        ip,
        &subject.username,
        code,
        window_reset_at,
    )
    .await?;

    let code = code.trim();
    let totp_row = state
        .totp
        .find_by_user_id(subject.user_id)
        .await
        .map_err(internal)?
        .filter(|(_, enabled)| *enabled);

    if is_six_digits(code) {
        if let Some((secret_encrypted, _)) = &totp_row {
            let secret = seiran_common::crypto::decrypt(
                secret_encrypted,
                &state.secrets.encryption_key_bytes(),
            )
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .ok_or_else(|| ApiError::Internal("[two-factor] シークレット復号失敗".to_owned()))?;
            if totp_util::verify_code(&secret, &subject.username, code) {
                return Ok(true);
            }
        }
        return two_factor::consume_matching_short_code(
            &state.db,
            subject.actor_id,
            EMAIL_CODE_PURPOSE,
            &hash_code(code),
        )
        .await
        .map_err(internal);
    }

    if totp_row.is_none() {
        return Ok(false);
    }
    // リカバリーコード照合: Argon2ハッシュは非決定的なため、未使用コードを全件取得して
    // 1件ずつ照合する（1ユーザー最大10件なのでコスト上問題ない）。
    let candidates = state
        .totp
        .list_unused_recovery_codes(subject.user_id)
        .await
        .map_err(internal)?;
    for (id, hash) in candidates {
        if LocalAuthProvider::verify_password(code, &hash).unwrap_or(false) {
            return state
                .totp
                .mark_recovery_code_used(id)
                .await
                .map_err(internal);
        }
    }
    Ok(false)
}

fn hash_device_token(token: &str) -> String {
    hex::encode(sha2::Sha256::digest(token.as_bytes()))
}

/// 提示された信頼済みデバイスのトークンが、このユーザーのものか。
pub async fn is_trusted_device(
    state: &AppState,
    user_id: i64,
    device_token: Option<&str>,
) -> Result<bool, ApiError> {
    let Some(token) = device_token.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(false);
    };
    two_factor::touch_trusted_device(&state.db, user_id, &hash_device_token(token))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))
}

/// 信頼済みデバイスを新規登録し、ブラウザに持たせるトークンを返す。
pub async fn trust_device(state: &AppState, user_id: i64) -> Result<String, ApiError> {
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    two_factor::insert_trusted_device(
        &state.db,
        generate_snowflake_id(Utc::now()),
        user_id,
        &hash_device_token(&token),
    )
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(token)
}

/// 認証の前提が変わったとき（パスワード変更・二段階認証の無効化・全セッション失効）に、
/// 記憶済みのデバイスをすべて解除する。失敗しても本処理は止めない。
pub async fn revoke_trusted_devices(state: &AppState, user_id: i64) {
    if let Err(e) = two_factor::delete_trusted_devices(&state.db, user_id).await {
        tracing::warn!("[two-factor] 信頼済みデバイスの解除失敗: {}", e);
    }
}
