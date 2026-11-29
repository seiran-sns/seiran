//! 二段階認証: TOTP の設定画面での有効化・無効化、メールによる二段階認証の切り替え、
//! ログイン時のコード検証（認証アプリ・メール・リカバリーコード共通、`crate::two_factor`）、
//! メール経由の強制解除（#65）。

use axum::{extract::State, http::HeaderMap, Json};
use serde::{Deserialize, Serialize};

use seiran_common::{
    crypto, generate_snowflake_id, repository::two_factor as two_factor_repo, totp as totp_util,
    LocalAuthProvider,
};

use crate::handlers::auth::{finish_login, AuthResponse};
use crate::mailer::send_totp_disable_email;
use crate::rate_limit;
use crate::{
    error::ApiError,
    middleware::{extract_auth, ClientIp},
    AppState,
};

const RECOVERY_CODE_COUNT: usize = 10;

#[derive(Serialize)]
pub struct TotpStatusResponse {
    /// 認証アプリによる二段階認証が有効か。
    pub enabled: bool,
    /// メールによる二段階認証が有効か（設定値。SMTP が無いときは実際には働かない）。
    pub email_enabled: bool,
    /// このインスタンスがメールを送れるか（メールによる二段階認証を有効にできるか）。
    pub email_available: bool,
    /// 「このデバイスを記憶する」で記憶中のデバイスの数。
    pub trusted_devices: i64,
}

/// `GET /api/account/totp/status`
pub async fn totp_status(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<TotpStatusResponse>, ApiError> {
    let auth_user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;
    let internal = |e: sqlx::Error| ApiError::Internal(e.to_string());
    let enabled = state
        .totp
        .find_by_user_id(auth_user.user_id)
        .await
        .map_err(internal)?
        .map(|(_, enabled)| enabled)
        .unwrap_or(false);
    Ok(Json(TotpStatusResponse {
        enabled,
        email_enabled: two_factor_repo::email_2fa_enabled(&state.db, auth_user.user_id)
            .await
            .map_err(internal)?,
        email_available: crate::two_factor::email_available(&state).await,
        trusted_devices: two_factor_repo::count_trusted_devices(&state.db, auth_user.user_id)
            .await
            .map_err(internal)?,
    }))
}

#[derive(Deserialize)]
pub struct EmailTwoFactorRequest {
    pub enabled: bool,
    /// 無効にするときだけ必要（現在のパスワード）。
    pub current_password: Option<String>,
}

/// `POST /api/account/two-factor/email`
/// メールによる二段階認証の有効化・無効化。無効にするときは現在のパスワードを確認する
/// （TOTP の無効化と同水準）。
pub async fn email_two_factor_set(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(req): Json<EmailTwoFactorRequest>,
) -> Result<Json<()>, ApiError> {
    let auth_user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;
    let internal = |e: sqlx::Error| ApiError::Internal(e.to_string());

    if req.enabled {
        if !crate::two_factor::email_available(&state).await {
            return Err(ApiError::ServiceUnavailable("SMTP_NOT_CONFIGURED"));
        }
    } else {
        let hash = seiran_common::repository::user::password_hash_of(&state.db, auth_user.user_id)
            .await
            .map_err(internal)?
            .flatten()
            .ok_or(ApiError::BadRequest("USER_NOT_FOUND".to_owned()))?;
        let ok = LocalAuthProvider::verify_password(
            req.current_password.as_deref().unwrap_or_default(),
            &hash,
        )
        .map_err(|e| ApiError::Internal(e.to_string()))?;
        if !ok {
            return Err(ApiError::BadRequest(
                "CURRENT_PASSWORD_INCORRECT".to_owned(),
            ));
        }
    }

    two_factor_repo::set_email_2fa_enabled(&state.db, auth_user.user_id, req.enabled)
        .await
        .map_err(internal)?;
    if !req.enabled {
        crate::two_factor::revoke_trusted_devices(&state, auth_user.user_id).await;
    }
    Ok(Json(()))
}

/// `POST /api/account/two-factor/trusted-devices/revoke`
/// 「このデバイスを記憶する」で記憶したデバイスをすべて解除する。
pub async fn trusted_devices_revoke(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<()>, ApiError> {
    let auth_user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;
    two_factor_repo::delete_trusted_devices(&state.db, auth_user.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(()))
}

async fn find_username(state: &AppState, user_id: i64) -> Result<String, ApiError> {
    state
        .actors
        .find_local_by_user_id(user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map(|a| a.username)
        .ok_or(ApiError::BadRequest("USER_NOT_FOUND".to_owned()))
}

fn decrypt_secret(state: &AppState, secret_encrypted: &str) -> Result<String, ApiError> {
    crypto::decrypt(secret_encrypted, &state.secrets.encryption_key_bytes())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(|| ApiError::Internal("[totp] シークレット復号失敗".to_owned()))
}

#[derive(Serialize)]
pub struct TotpSetupResponse {
    pub secret: String,
    pub otpauth_url: String,
}

/// `POST /api/account/totp/setup`
/// シークレットを新規生成し（enabled=falseの未確定状態で）保存する。
/// 確認コードの検証・有効化確定は`totp_enable`で行う。
pub async fn totp_setup(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<TotpSetupResponse>, ApiError> {
    let auth_user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;

    if let Some((_, true)) = state
        .totp
        .find_by_user_id(auth_user.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
    {
        return Err(ApiError::Conflict("TOTP_ALREADY_ENABLED"));
    }

    let username = find_username(&state, auth_user.user_id).await?;

    let secret = totp_util::generate_secret_base32();
    let secret_encrypted =
        crypto::encrypt(secret.as_bytes(), &state.secrets.encryption_key_bytes())
            .map_err(|e| ApiError::Internal(format!("[totp-setup] 暗号化失敗: {:?}", e)))?;

    let id = generate_snowflake_id(chrono::Utc::now());
    state
        .totp
        .upsert_pending(id, auth_user.user_id, &secret_encrypted)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    let otpauth_url = totp_util::build_otpauth_url(&secret, &username)
        .map_err(|e| ApiError::Internal(format!("[totp-setup] otpauth url 生成失敗: {}", e)))?;

    Ok(Json(TotpSetupResponse {
        secret,
        otpauth_url,
    }))
}

#[derive(Deserialize)]
pub struct TotpEnableRequest {
    pub code: String,
}

#[derive(Serialize)]
pub struct TotpEnableResponse {
    pub recovery_codes: Vec<String>,
}

/// `POST /api/account/totp/enable`
/// `totp_setup`で保存したシークレットに対する確認コードを検証し、成功したら有効化 +
/// リカバリーコードを新規発行する。
pub async fn totp_enable(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(req): Json<TotpEnableRequest>,
) -> Result<Json<TotpEnableResponse>, ApiError> {
    let auth_user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;

    let (secret_encrypted, enabled) = state
        .totp
        .find_by_user_id(auth_user.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or(ApiError::BadRequest("TOTP_NOT_SETUP".to_owned()))?;
    if enabled {
        return Err(ApiError::Conflict("TOTP_ALREADY_ENABLED"));
    }

    let secret = decrypt_secret(&state, &secret_encrypted)?;
    let username = find_username(&state, auth_user.user_id).await?;

    if !totp_util::verify_code(&secret, &username, &req.code) {
        return Err(ApiError::BadRequest("TOTP_CODE_INVALID".to_owned()));
    }

    // リカバリーコードを新規発行する（平文はこのレスポンスで一度だけ返す。
    // DBにはArgon2ハッシュのみ保存する＝password_hashと同方式）。
    let mut plain_codes = Vec::with_capacity(RECOVERY_CODE_COUNT);
    let mut rows = Vec::with_capacity(RECOVERY_CODE_COUNT);
    for _ in 0..RECOVERY_CODE_COUNT {
        let code = totp_util::generate_recovery_code();
        let hash = LocalAuthProvider::hash_password(&code).map_err(|e| {
            ApiError::Internal(format!("[totp-enable] リカバリーコードハッシュ失敗: {}", e))
        })?;
        let id = generate_snowflake_id(chrono::Utc::now());
        rows.push((id, auth_user.user_id, hash));
        plain_codes.push(code);
    }
    state
        .totp
        .enable_with_recovery_codes(auth_user.user_id, &rows)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    Ok(Json(TotpEnableResponse {
        recovery_codes: plain_codes,
    }))
}

#[derive(Deserialize)]
pub struct TotpDisableRequest {
    pub current_password: String,
}

/// `POST /api/account/totp/disable`
/// ログイン中（TOTP検証済み）ユーザーが設定画面から自分で無効化する経路。
/// パスワード確認のみを要求する（変更系の他エンドポイントと同水準）。
pub async fn totp_disable(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(req): Json<TotpDisableRequest>,
) -> Result<Json<()>, ApiError> {
    let auth_user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;

    let hash = seiran_common::repository::user::password_hash_of(&state.db, auth_user.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .flatten()
        .ok_or(ApiError::BadRequest("USER_NOT_FOUND".to_owned()))?;

    let ok = LocalAuthProvider::verify_password(&req.current_password, &hash)
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    if !ok {
        return Err(ApiError::BadRequest(
            "CURRENT_PASSWORD_INCORRECT".to_owned(),
        ));
    }

    state
        .totp
        .delete(auth_user.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    crate::two_factor::revoke_trusted_devices(&state, auth_user.user_id).await;

    Ok(Json(()))
}

#[derive(Deserialize)]
pub struct TotpVerifyRequest {
    pub pending_token: String,
    pub code: String,
    /// `true` ならこのデバイスを記憶し、以後のログインで二段階目を省く。
    #[serde(default)]
    pub remember_device: bool,
}

#[derive(Serialize)]
pub struct TotpVerifyResponse {
    #[serde(flatten)]
    pub auth: AuthResponse,
    /// `remember_device` を指定したときに発行する、ブラウザが保存する信頼済みデバイスのトークン。
    pub trusted_device_token: Option<String>,
}

fn pending_user(state: &AppState, pending_token: &str) -> Result<i64, ApiError> {
    state
        .local_auth
        .verify_pending_totp_token(pending_token)
        .map_err(|_| ApiError::Unauthorized("INVALID_PENDING_TOKEN"))
}

/// `POST /api/auth/totp/verify`
/// ログイン2段階目。`code`は認証アプリの6桁コード、メールで届いた6桁コード、または
/// `nnnn-nnnn`形式のリカバリーコード（`crate::two_factor::verify_code`）。
pub async fn totp_verify(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<TotpVerifyRequest>,
) -> Result<Json<TotpVerifyResponse>, ApiError> {
    rate_limit::check_ip_not_blocked(&state, &ip).await?;

    let user_id = pending_user(&state, &req.pending_token)?;
    let subject = crate::two_factor::find_subject(&state, user_id).await?;

    if !crate::two_factor::verify_code(&state, &ip, &subject, &req.code).await? {
        return Err(ApiError::Unauthorized("TOTP_CODE_INVALID"));
    }

    let trusted_device_token = if req.remember_device {
        Some(crate::two_factor::trust_device(&state, user_id).await?)
    } else {
        None
    };
    let auth = finish_login(&state, user_id, subject.email).await?;
    Ok(Json(TotpVerifyResponse {
        auth,
        trusted_device_token,
    }))
}

#[derive(Deserialize)]
pub struct EmailCodeResendRequest {
    pub pending_token: String,
    pub language: Option<String>,
}

/// `POST /api/auth/two-factor/resend-email`
/// ログイン2段階目のメールコードを送り直す。メールによる二段階認証が有効なユーザーだけ。
/// 直前に送ったばかりなら送り直さない（コードはまだ有効）。
pub async fn email_code_resend(
    State(state): State<AppState>,
    headers: HeaderMap,
    ip: ClientIp,
    Json(req): Json<EmailCodeResendRequest>,
) -> Result<Json<()>, ApiError> {
    rate_limit::check_ip_not_blocked(&state, &ip).await?;
    let user_id = pending_user(&state, &req.pending_token)?;
    if !crate::two_factor::methods(&state, user_id).await?.email {
        return Err(ApiError::BadRequest("EMAIL_2FA_NOT_ENABLED".to_owned()));
    }
    let subject = crate::two_factor::find_subject(&state, user_id).await?;
    let language = crate::i18n::request_language(req.language.as_deref(), &headers);
    crate::two_factor::send_email_code(&state, &subject, language).await?;
    Ok(Json(()))
}

#[derive(Deserialize)]
pub struct TotpRequestDisableEmailRequest {
    pub pending_token: String,
    /// メールを送る言語（フロントが画面に出している表示言語）。無い・非対応なら
    /// `Accept-Language` から決める（`i18n::request_language`）。
    pub language: Option<String>,
}

/// `POST /api/auth/totp/request-disable-email`
/// 認証アプリ・リカバリーコードを両方失ったユーザー向け。パスワード検証は`pending_token`
/// の所有で証明済みのため、登録メールアドレス宛に強制解除ワンタイムリンクを送る。
pub async fn totp_request_disable_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<TotpRequestDisableEmailRequest>,
) -> Result<Json<()>, ApiError> {
    let user_id = state
        .local_auth
        .verify_pending_totp_token(&req.pending_token)
        .map_err(|_| ApiError::Unauthorized("INVALID_PENDING_TOKEN"))?;

    let email = seiran_common::repository::user::email_of(&state.db, user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or(ApiError::BadRequest("USER_NOT_FOUND".to_owned()))?;

    let id = generate_snowflake_id(chrono::Utc::now());
    let token = state
        .totp
        .create_disable_request(id, user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or_else(|| ApiError::Internal("[totp-request-disable] token 発行失敗".to_owned()))?;

    let disable_url = format!(
        "https://{}/totp-disable?token={}",
        state.local_domain, token
    );

    let smtp_settings = state
        .site_settings
        .get_all()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    let language = crate::i18n::request_language(req.language.as_deref(), &headers);
    send_totp_disable_email(&smtp_settings, language, &email, &disable_url)
        .await
        .map_err(|e| {
            tracing::error!("[totp-request-disable] メール送信失敗: {}", e);
            match e {
                crate::mailer::MailError::Config(_) => {
                    ApiError::ServiceUnavailable("SMTP_NOT_CONFIGURED")
                }
                _ => ApiError::Internal(format!("メール送信失敗: {}", e)),
            }
        })?;

    Ok(Json(()))
}

#[derive(Deserialize)]
pub struct TotpConfirmDisableRequest {
    pub token: String,
}

/// `POST /api/auth/totp/confirm-disable`
/// メールのリンクを踏んだ際に呼ぶ。パスワードリセット確認と同様、ログイン状態は
/// 要求しない（トークンの所有が証明）。
pub async fn totp_confirm_disable(
    State(state): State<AppState>,
    Json(req): Json<TotpConfirmDisableRequest>,
) -> Result<Json<()>, ApiError> {
    let token: uuid::Uuid = req
        .token
        .parse()
        .map_err(|_| ApiError::BadRequest("INVALID_TOKEN".to_owned()))?;

    let user_id = state
        .totp
        .consume_disable_request(token)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or_else(|| ApiError::BadRequest("INVALID_TOKEN".to_owned()))?;

    state
        .totp
        .delete(user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    crate::two_factor::revoke_trusted_devices(&state, user_id).await;

    Ok(Json(()))
}
