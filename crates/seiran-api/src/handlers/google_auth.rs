//! Google アカウントでのログイン・新規登録・紐付け（OpenID Connect、認可コードフロー + PKCE）。
//!
//! client id / secret は各インスタンスの管理者が `site_settings`（`google_client_id` /
//! `google_client_secret`）に登録する。紐付けのキーは ID トークンの `sub` で、メール
//! アドレスは衝突判定用に保存するだけ（`seiran_common::repository::oidc`）。
//!
//! 画面遷移は次のとおり。ブラウザは Google から `callback` へ戻り、`callback` が結果に応じて
//! フロントエンドの画面へリダイレクトする。トークンを URL に載せないため、ログイン完了・
//! 新規登録の続きは一回限りの `ticket` で受け渡す。
//! - ログイン: `/login?google_ticket=` → `login_finish` が通常ログインと同じ応答を返す。
//! - 新規登録: `/signup/google?ticket=` → ユーザー名を決めて `register` を呼ぶ。
//! - 紐付け: 設定画面へ戻る（`?google=linked` / `?google_error=`）。
//!
//! 二段階認証は課さない（Google 側の認証を信頼する）。

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::Redirect,
    Json,
};
use base64::Engine;
use seiran_common::repository::{account_claims, oidc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::ApiError;
use crate::handlers::auth::{
    create_account_and_login, ensure_account_available, ensure_registration_open, finish_login,
    parse_birthday, resolve_tos_agreement, validate_username, AuthResponse, NewAccountRequest,
};
use crate::middleware::{extract_auth, ClientIp};
use crate::rate_limit;
use crate::AppState;

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];

const PURPOSE_LOGIN: &str = "login";
const PURPOSE_REGISTER: &str = "register";
const PURPOSE_LINK: &str = "link";

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(e.to_string())
}

struct GoogleConfig {
    client_id: String,
    client_secret: String,
}

async fn load_config(state: &AppState) -> Result<GoogleConfig, ApiError> {
    let get = |key: &'static str| async move {
        state
            .site_settings
            .get(key)
            .await
            .map(|v| v.unwrap_or_default().trim().to_string())
            .map_err(internal)
    };
    let client_id = get("google_client_id").await?;
    let client_secret = get("google_client_secret").await?;
    if client_id.is_empty() || client_secret.is_empty() {
        return Err(ApiError::NotFound("GOOGLE_NOT_CONFIGURED"));
    }
    Ok(GoogleConfig {
        client_id,
        client_secret,
    })
}

/// Google の「承認済みのリダイレクト URI」に登録する値。管理画面にも表示する。
pub fn redirect_uri(state: &AppState) -> String {
    format!("https://{}/api/auth/google/callback", state.local_domain)
}

#[derive(Serialize)]
pub struct StartResponse {
    pub url: String,
}

#[derive(Deserialize)]
pub struct StartRequest {
    /// `login` / `register`。
    pub purpose: String,
}

/// `POST /api/auth/google/start`: ログイン・新規登録のために Google の認可画面の URL を返す。
pub async fn start(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<StartRequest>,
) -> Result<Json<StartResponse>, ApiError> {
    let purpose = match req.purpose.as_str() {
        PURPOSE_LOGIN => PURPOSE_LOGIN,
        PURPOSE_REGISTER => {
            ensure_registration_open(&state).await?;
            PURPOSE_REGISTER
        }
        _ => return Err(ApiError::BadRequest("INVALID_INPUT".into())),
    };
    rate_limit::check_ip_not_blocked(&state, &ip).await?;
    Ok(Json(begin_authorize(&state, purpose, None).await?))
}

/// `POST /api/account/google/start`: ログイン中のユーザーが Google アカウントを紐付けるための
/// 認可画面の URL を返す。
pub async fn link_start(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<StartResponse>, ApiError> {
    let user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;
    Ok(Json(
        begin_authorize(&state, PURPOSE_LINK, Some(user.user_id)).await?,
    ))
}

async fn begin_authorize(
    state: &AppState,
    purpose: &str,
    user_id: Option<i64>,
) -> Result<StartResponse, ApiError> {
    let config = load_config(state).await?;
    let token = Uuid::new_v4();
    let nonce = Uuid::new_v4().simple().to_string();
    // PKCE の code_verifier は 43〜128 文字。UUID(hex 32文字)2つで64文字にする。
    let code_verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(code_verifier.as_bytes()));
    oidc::save_flow(
        &state.db,
        token,
        oidc::KIND_AUTHORIZE,
        user_id,
        serde_json::json!({
            "purpose": purpose,
            "nonce": nonce,
            "code_verifier": code_verifier,
        }),
    )
    .await
    .map_err(internal)?;

    let mut url = url::Url::parse(AUTH_URL).map_err(internal)?;
    url.query_pairs_mut()
        .append_pair("client_id", &config.client_id)
        .append_pair("redirect_uri", &redirect_uri(state))
        .append_pair("response_type", "code")
        .append_pair("scope", "openid email")
        .append_pair("state", &token.to_string())
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("prompt", "select_account");
    Ok(StartResponse {
        url: url.to_string(),
    })
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

/// Google が確認した ID トークンの主張のうち、使うもの。
struct GoogleIdentity {
    subject: String,
    /// 前後の空白を除いて小文字にしたメールアドレス（ユーザーのメールアドレスと同じ表記）。
    email: String,
}

/// `GET /api/auth/google/callback`: Google からの戻り先。結果に応じてフロントエンドの画面へ
/// リダイレクトする（失敗は `?google_error=<コード>`）。
pub async fn callback(
    State(state): State<AppState>,
    ip: ClientIp,
    Query(query): Query<CallbackQuery>,
) -> Redirect {
    let flow = match query.state.as_deref().and_then(|s| s.parse::<Uuid>().ok()) {
        Some(token) => oidc::consume_flow(&state.db, token, oidc::KIND_AUTHORIZE)
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let Some((flow_user_id, flow_state)) = flow else {
        return redirect_error(PURPOSE_LOGIN, "GOOGLE_STATE_INVALID");
    };
    let purpose = flow_state["purpose"].as_str().unwrap_or(PURPOSE_LOGIN);
    let result = handle_callback(&state, &ip, &query, flow_user_id, &flow_state, purpose).await;
    match result {
        Ok(redirect) => redirect,
        Err(code) => redirect_error(purpose, &code),
    }
}

fn redirect_error(purpose: &str, code: &str) -> Redirect {
    let path = match purpose {
        PURPOSE_REGISTER => "/signup/google",
        PURPOSE_LINK => "/settings/account",
        _ => "/login",
    };
    Redirect::to(&format!("{path}?google_error={code}"))
}

fn api_error_code(e: ApiError) -> String {
    match e {
        ApiError::Unauthorized(c)
        | ApiError::NotFound(c)
        | ApiError::Conflict(c)
        | ApiError::Forbidden(c)
        | ApiError::ServiceUnavailable(c)
        | ApiError::TooManyRequests(c, _) => c.to_string(),
        ApiError::BadRequest(c) => c,
        other => {
            tracing::error!("[google] {}", other);
            "INTERNAL_ERROR".to_string()
        }
    }
}

async fn handle_callback(
    state: &AppState,
    ip: &ClientIp,
    query: &CallbackQuery,
    flow_user_id: Option<i64>,
    flow_state: &serde_json::Value,
    purpose: &str,
) -> Result<Redirect, String> {
    if query.error.is_some() {
        return Err("GOOGLE_AUTH_DENIED".to_string());
    }
    let code = query
        .code
        .as_deref()
        .ok_or_else(|| "GOOGLE_AUTH_FAILED".to_string())?;
    let identity = exchange_code(
        state,
        code,
        flow_state["code_verifier"].as_str().unwrap_or_default(),
        flow_state["nonce"].as_str().unwrap_or_default(),
    )
    .await?;
    match purpose {
        PURPOSE_LOGIN => finish_authorized_login(state, ip, identity, None)
            .await
            .map_err(api_error_code),
        PURPOSE_REGISTER => begin_registration(state, ip, identity)
            .await
            .map_err(api_error_code),
        PURPOSE_LINK => {
            let user_id = flow_user_id.ok_or_else(|| "GOOGLE_STATE_INVALID".to_string())?;
            link_identity(state, user_id, identity)
                .await
                .map_err(api_error_code)
        }
        _ => Err("GOOGLE_STATE_INVALID".to_string()),
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: String,
}

/// 認可コードを ID トークンに引き換え、主張を検証する。ID トークンは Google のトークン
/// エンドポイントから TLS で直接受け取るため、署名の検証は省き（OpenID Connect Core 3.1.3.7）、
/// 発行者・宛先・有効期限・nonce・メールアドレスの確認状態を検証する。
async fn exchange_code(
    state: &AppState,
    code: &str,
    code_verifier: &str,
    nonce: &str,
) -> Result<GoogleIdentity, String> {
    let config = load_config(state).await.map_err(api_error_code)?;
    let response = state
        .http_client
        .post(TOKEN_URL)
        .form(&[
            ("code", code),
            ("client_id", config.client_id.as_str()),
            ("client_secret", config.client_secret.as_str()),
            ("redirect_uri", redirect_uri(state).as_str()),
            ("grant_type", "authorization_code"),
            ("code_verifier", code_verifier),
        ])
        .send()
        .await
        .map_err(|e| {
            tracing::warn!("[google] トークン交換の通信に失敗: {}", e);
            "GOOGLE_AUTH_FAILED".to_string()
        })?;
    if !response.status().is_success() {
        tracing::warn!("[google] トークン交換が拒否された: {}", response.status());
        return Err("GOOGLE_AUTH_FAILED".to_string());
    }
    let token: TokenResponse = response.json().await.map_err(|e| {
        tracing::warn!("[google] トークン応答を読めない: {}", e);
        "GOOGLE_AUTH_FAILED".to_string()
    })?;
    let claims = decode_claims(&token.id_token).ok_or_else(|| "GOOGLE_AUTH_FAILED".to_string())?;
    verify_claims(
        &claims,
        &config.client_id,
        nonce,
        chrono::Utc::now().timestamp(),
    )
}

fn decode_claims(id_token: &str) -> Option<serde_json::Value> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// ID トークンの主張を検証し、使う値を取り出す。
fn verify_claims(
    claims: &serde_json::Value,
    client_id: &str,
    nonce: &str,
    now_unix: i64,
) -> Result<GoogleIdentity, String> {
    let failed = || "GOOGLE_AUTH_FAILED".to_string();
    let issuer_ok = claims["iss"]
        .as_str()
        .is_some_and(|iss| ISSUERS.contains(&iss));
    let audience_ok = claims["aud"].as_str() == Some(client_id);
    let not_expired = claims["exp"].as_i64().is_some_and(|exp| exp > now_unix);
    let nonce_ok = !nonce.is_empty() && claims["nonce"].as_str() == Some(nonce);
    if !(issuer_ok && audience_ok && not_expired && nonce_ok) {
        return Err(failed());
    }
    let subject = claims["sub"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(failed)?;
    let email = claims["email"].as_str().map(|e| e.trim().to_lowercase());
    let email = email.filter(|e| e.contains('@')).ok_or_else(failed)?;
    // メール実在確認を省く根拠なので、Google が確認していないアドレスは受け付けない。
    // `email_verified` は真偽値のほか、文字列 "true" で届く場合がある。
    let verified = claims["email_verified"].as_bool() == Some(true)
        || claims["email_verified"].as_str() == Some("true");
    if !verified {
        return Err("GOOGLE_EMAIL_NOT_VERIFIED".to_string());
    }
    Ok(GoogleIdentity {
        subject: subject.to_string(),
        email,
    })
}

async fn finish_authorized_login(
    state: &AppState,
    ip: &ClientIp,
    identity: GoogleIdentity,
    notice: Option<&str>,
) -> Result<Redirect, ApiError> {
    rate_limit::check_ip_not_blocked(state, ip).await?;
    let link = oidc::find_by_subject(&state.db, oidc::PROVIDER_GOOGLE, &identity.subject)
        .await
        .map_err(internal)?
        .ok_or(ApiError::Unauthorized("GOOGLE_NOT_LINKED"))?;
    // 退会済みのアカウントは、連携が残っていても入れない。
    if state
        .users
        .is_withdrawn_by_user_id(link.user_id)
        .await
        .map_err(internal)?
    {
        return Err(ApiError::Unauthorized("GOOGLE_NOT_LINKED"));
    }
    // Google 側のメールアドレスの変更に追従する（衝突していても拒否しない）。
    oidc::touch_login(
        &state.db,
        oidc::PROVIDER_GOOGLE,
        &identity.subject,
        &identity.email,
    )
    .await
    .map_err(internal)?;
    let ticket = Uuid::new_v4();
    oidc::save_flow(
        &state.db,
        ticket,
        oidc::KIND_LOGIN_TICKET,
        Some(link.user_id),
        serde_json::json!({}),
    )
    .await
    .map_err(internal)?;
    // `notice` は画面に一言出す理由（登録のつもりが、連携済みでログインになったとき）。
    let notice = notice
        .map(|n| format!("&google_notice={n}"))
        .unwrap_or_default();
    Ok(Redirect::to(&format!(
        "/login?google_ticket={ticket}{notice}"
    )))
}

async fn begin_registration(
    state: &AppState,
    ip: &ClientIp,
    identity: GoogleIdentity,
) -> Result<Redirect, ApiError> {
    // 連携済みの Google アカウントでの登録は、ログインとして扱う（登録の受付停止にも左右されない）。
    if oidc::find_by_subject(&state.db, oidc::PROVIDER_GOOGLE, &identity.subject)
        .await
        .map_err(internal)?
        .is_some()
    {
        return finish_authorized_login(state, ip, identity, Some("ALREADY_LINKED")).await;
    }
    ensure_registration_open(state).await?;
    if email_in_use(state, &identity.email).await? {
        return Err(ApiError::Conflict("EMAIL_ALREADY_REGISTERED"));
    }
    let ticket = Uuid::new_v4();
    oidc::save_flow(
        &state.db,
        ticket,
        oidc::KIND_REGISTER_TICKET,
        None,
        serde_json::json!({ "subject": identity.subject, "email": identity.email }),
    )
    .await
    .map_err(internal)?;
    Ok(Redirect::to(&format!("/signup/google?ticket={ticket}")))
}

/// そのメールアドレスが、すでにだれかのユーザーのメールアドレス（転入中の確保を含む）か、
/// 他のユーザーに紐付いた Google 側のメールアドレスか（利用者向けの早期判定。最終的な排他は
/// アカウントを作るトランザクションが担う）。
async fn email_in_use(state: &AppState, email: &str) -> Result<bool, ApiError> {
    let normalized = seiran_common::email_norm::normalize(email);
    Ok(state.users.email_exists(email).await.map_err(internal)?
        || oidc::email_registered_to_anyone(&state.db, &normalized)
            .await
            .map_err(internal)?
        || account_claims::email_claimed(&state.db, email)
            .await
            .map_err(internal)?
        || oidc::email_linked_to_other_user(&state.db, email, None)
            .await
            .map_err(internal)?)
}

async fn link_identity(
    state: &AppState,
    user_id: i64,
    identity: GoogleIdentity,
) -> Result<Redirect, ApiError> {
    let outcome = oidc::link(
        &state.db,
        user_id,
        oidc::PROVIDER_GOOGLE,
        &identity.subject,
        &identity.email,
    )
    .await
    .map_err(internal)?;
    match outcome {
        oidc::LinkOutcome::Linked => Ok(Redirect::to("/settings/account?google=linked")),
        oidc::LinkOutcome::SubjectTaken => Err(ApiError::Conflict("GOOGLE_ALREADY_LINKED")),
        oidc::LinkOutcome::UserAlreadyLinked => {
            Err(ApiError::Conflict("GOOGLE_USER_ALREADY_LINKED"))
        }
        oidc::LinkOutcome::EmailTaken => Err(ApiError::Conflict("GOOGLE_EMAIL_TAKEN")),
    }
}

#[derive(Deserialize)]
pub struct TicketRequest {
    pub ticket: String,
}

fn parse_ticket(ticket: &str) -> Result<Uuid, ApiError> {
    ticket
        .parse()
        .map_err(|_| ApiError::BadRequest("GOOGLE_TICKET_INVALID".into()))
}

/// `POST /api/auth/google/login`: コールバックで受け取ったチケットを、通常のログインと同じ
/// 応答（トークン + ユーザー情報）に引き換える。
pub async fn login_finish(
    State(state): State<AppState>,
    Json(req): Json<TicketRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    let ticket = parse_ticket(&req.ticket)?;
    let (user_id, _) = oidc::consume_flow(&state.db, ticket, oidc::KIND_LOGIN_TICKET)
        .await
        .map_err(internal)?
        .ok_or_else(|| ApiError::BadRequest("GOOGLE_TICKET_INVALID".into()))?;
    let user_id = user_id.ok_or_else(|| ApiError::BadRequest("GOOGLE_TICKET_INVALID".into()))?;
    let username = state
        .actors
        .find_local_by_user_id(user_id)
        .await
        .map_err(internal)?
        .map(|a| a.username)
        .ok_or(ApiError::Unauthorized("GOOGLE_NOT_LINKED"))?;
    let login = state
        .users
        .find_login_by_username(&username)
        .await
        .map_err(internal)?
        .ok_or(ApiError::Unauthorized("GOOGLE_NOT_LINKED"))?;
    Ok(Json(finish_login(&state, user_id, login.email).await?))
}

#[derive(Deserialize)]
pub struct RegisterTicketQuery {
    pub ticket: String,
}

#[derive(Serialize)]
pub struct RegisterTicketResponse {
    pub email: String,
}

/// `GET /api/auth/google/register-ticket`: 新規登録画面に、確認済みのメールアドレスを見せる。
pub async fn register_ticket(
    State(state): State<AppState>,
    Query(query): Query<RegisterTicketQuery>,
) -> Result<Json<RegisterTicketResponse>, ApiError> {
    let ticket = parse_ticket(&query.ticket)?;
    let value = oidc::peek_flow(&state.db, ticket, oidc::KIND_REGISTER_TICKET)
        .await
        .map_err(internal)?
        .ok_or_else(|| ApiError::BadRequest("GOOGLE_TICKET_INVALID".into()))?;
    let email = value["email"].as_str().unwrap_or_default().to_string();
    Ok(Json(RegisterTicketResponse { email }))
}

#[derive(Deserialize)]
pub struct RegisterRequest {
    pub ticket: String,
    pub username: String,
    pub birthday: Option<String>,
    pub agree_tos: Option<bool>,
}

/// `POST /api/auth/google/register`: Google で確認済みのメールアドレスで、ユーザー名を決めて
/// アカウントを作る。メール実在確認・パスワードは要らない。
pub async fn register(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    ensure_registration_open(&state).await?;
    rate_limit::check_ip_not_blocked(&state, &ip).await?;
    let reservation = rate_limit::reserve_account_creation(&state, &ip).await?;
    let result = register_account(&state, req).await;
    if result.is_err() {
        rate_limit::cancel_account_creation(&state, reservation).await;
    }
    result.map(Json)
}

async fn register_account(
    state: &AppState,
    req: RegisterRequest,
) -> Result<AuthResponse, ApiError> {
    let ticket = parse_ticket(&req.ticket)?;
    validate_username(&req.username)?;
    // ユーザー名が使用済みなどで失敗したら同じチケットでやり直せるよう、読むだけにして
    // おき、アカウントを作れたあとで消費する。
    let value = oidc::peek_flow(&state.db, ticket, oidc::KIND_REGISTER_TICKET)
        .await
        .map_err(internal)?
        .ok_or_else(|| ApiError::BadRequest("GOOGLE_TICKET_INVALID".into()))?;
    let subject = value["subject"].as_str().unwrap_or_default();
    let email = value["email"].as_str().unwrap_or_default();
    ensure_account_available(state, email, &req.username).await?;
    let agreed_tos_text = resolve_tos_agreement(state, req.agree_tos.unwrap_or(false)).await?;
    let birth_date = parse_birthday(req.birthday.as_deref())?;
    let auth = create_account_and_login(
        state,
        NewAccountRequest {
            email,
            password_hash: None,
            username: &req.username,
            birth_date,
            agreed_tos_text: agreed_tos_text.as_deref(),
            oidc: Some((oidc::PROVIDER_GOOGLE, subject)),
            log_tag: "google-register",
        },
    )
    .await?;
    oidc::consume_flow(&state.db, ticket, oidc::KIND_REGISTER_TICKET)
        .await
        .map_err(internal)?;
    Ok(auth)
}

#[derive(Serialize)]
pub struct LinkStatus {
    /// 管理者が Google 認証を設定済みか（未設定なら設定画面に項目を出さない）。
    pub enabled: bool,
    pub linked: bool,
    /// 紐付け中の Google アカウントの最新のメールアドレス（正規化済み）。
    pub email: Option<String>,
}

/// `GET /api/account/google`
pub async fn link_status(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<LinkStatus>, ApiError> {
    let user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;
    let link = oidc::find_for_user(&state.db, user.user_id, oidc::PROVIDER_GOOGLE)
        .await
        .map_err(internal)?;
    Ok(Json(LinkStatus {
        enabled: load_config(&state).await.is_ok(),
        linked: link.is_some(),
        email: link.map(|l| l.email),
    }))
}

/// `DELETE /api/account/google`: 紐付けを外す。パスワードを持たないユーザーが最後のログイン手段を
/// 外しても、パスワードリセットでログインできるため制限しない。
pub async fn unlink(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<()>, ApiError> {
    let user = extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await?;
    if !oidc::unlink(&state.db, user.user_id, oidc::PROVIDER_GOOGLE)
        .await
        .map_err(internal)?
    {
        return Err(ApiError::NotFound("GOOGLE_NOT_LINKED"));
    }
    Ok(Json(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CLIENT_ID: &str = "client.apps.googleusercontent.com";

    fn claims() -> serde_json::Value {
        json!({
            "iss": "https://accounts.google.com",
            "aud": CLIENT_ID,
            "exp": 2_000_000_000_i64,
            "nonce": "n0nce",
            "sub": "1234567890",
            "email": "Someone@Gmail.com",
            "email_verified": true,
        })
    }

    fn verify(c: &serde_json::Value) -> Result<GoogleIdentity, String> {
        verify_claims(c, CLIENT_ID, "n0nce", 1_900_000_000)
    }

    #[test]
    fn accepts_valid_claims_and_lowercases_email() {
        let identity = verify(&claims()).unwrap();
        assert_eq!(identity.subject, "1234567890");
        assert_eq!(identity.email, "someone@gmail.com");
    }

    #[test]
    fn accepts_string_email_verified() {
        let mut c = claims();
        c["email_verified"] = json!("true");
        assert!(verify(&c).is_ok());
    }

    #[test]
    fn rejects_unverified_email() {
        let mut c = claims();
        c["email_verified"] = json!(false);
        assert_eq!(verify(&c).err().unwrap(), "GOOGLE_EMAIL_NOT_VERIFIED");
        c["email_verified"] = json!(null);
        assert_eq!(verify(&c).err().unwrap(), "GOOGLE_EMAIL_NOT_VERIFIED");
    }

    #[test]
    fn rejects_wrong_issuer_audience_nonce_or_expired() {
        for (key, value) in [
            ("iss", json!("https://evil.example")),
            ("aud", json!("other-client")),
            ("nonce", json!("other")),
            ("exp", json!(1_800_000_000_i64)),
        ] {
            let mut c = claims();
            c[key] = value;
            assert_eq!(verify(&c).err().unwrap(), "GOOGLE_AUTH_FAILED", "{key}");
        }
    }

    #[test]
    fn rejects_missing_subject_or_email() {
        for key in ["sub", "email"] {
            let mut c = claims();
            c.as_object_mut().unwrap().remove(key);
            assert_eq!(verify(&c).err().unwrap(), "GOOGLE_AUTH_FAILED", "{key}");
        }
    }
}
