use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use seiran_common::repository::{account_claims, NewLocalActor};
use serde::{Deserialize, Serialize};

use seiran_common::did_provision::PreparedDid;
use seiran_common::{generate_snowflake_id, LocalAuthProvider};

use crate::error::ApiError;
use crate::mailer::send_password_reset_email;
use crate::middleware::{extract_auth_allow_suspended, ClientIp};
use crate::rate_limit::{self, AttemptKind};
use crate::AppState;

#[derive(Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    /// POST /api/auth/verify-email → GET /auth/verify?token=... で得られるトークン。
    /// require_email_verification=false のときは省略可。
    pub registration_token: Option<String>,
    /// registration_token を省略する場合（メール確認不要フロー）に直接指定するメールアドレス。
    pub email: Option<String>,
    /// Cloudflare Turnstile widgetが返すトークン。サイト鍵/秘密鍵が設定済みの場合は必須。
    pub turnstile_token: Option<String>,
    /// 生年月日（`YYYY-MM-DD`、任意入力）。Fediverseへの公開はデフォルトOFFで登録され、
    /// 設定画面から後で有効化できる。
    pub birthday: Option<String>,
    /// 利用規約同意チェックボックス。`site_settings.terms_of_service_text`が空でない場合のみ
    /// 画面上にチェックボックスが表示され、`true`でなければ登録できない
    /// （`resolve_tos_agreement`参照）。
    pub agree_tos: Option<bool>,
}

/// Siteverify の応答。`error-codes` と `hostname` は管理画面の動作確認で原因を示すのに使う。
#[derive(Deserialize)]
pub(crate) struct SiteverifyResponse {
    pub success: bool,
    #[serde(rename = "error-codes", default)]
    pub error_codes: Vec<String>,
    #[serde(default)]
    pub hostname: Option<String>,
}

/// Cloudflare の Siteverify にトークンを問い合わせる。通信・応答解釈の失敗だけを `Err` にし、
/// 検証の可否は `success` で返す。
pub(crate) async fn siteverify(
    state: &AppState,
    secret: &str,
    token: &str,
    remote_ip: Option<&str>,
) -> Result<SiteverifyResponse, String> {
    let mut form = vec![("secret", secret), ("response", token)];
    if let Some(remote_ip) = remote_ip {
        form.push(("remoteip", remote_ip));
    }
    // 公開エンドポイント固定のため連合用の共有クライアント（タイムアウト設定済み）を使う
    // （`reqwest::Client::new()`はタイムアウト無しで、Cloudflare側の遅延で登録リクエストが滞留する）。
    state
        .http_client
        .post("https://challenges.cloudflare.com/turnstile/v0/siteverify")
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Turnstile verification failed: {e}"))?
        .json::<SiteverifyResponse>()
        .await
        .map_err(|e| format!("Invalid Turnstile response: {e}"))
}

pub(crate) async fn verify_turnstile(
    state: &AppState,
    token: Option<&str>,
    ip: &ClientIp,
) -> Result<(), ApiError> {
    let secret = state
        .site_settings
        .get("turnstile_secret_key")
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .unwrap_or_default();
    let site_key = state
        .site_settings
        .get("turnstile_site_key")
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .unwrap_or_default();
    if secret.trim().is_empty() || site_key.trim().is_empty() {
        return Ok(());
    }
    let token = token
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| ApiError::BadRequest("TURNSTILE_REQUIRED".into()))?;
    let response = siteverify(state, &secret, token, ip.0.as_deref())
        .await
        .map_err(ApiError::Internal)?;
    if !response.success {
        return Err(ApiError::BadRequest("TURNSTILE_FAILED".into()));
    }
    Ok(())
}

#[derive(Serialize)]
pub struct AuthResponse {
    pub token: String,
    pub user: UserInfo,
}

#[derive(Serialize)]
pub struct UserInfo {
    pub id: i64,
    pub username: String,
    pub email: String,
    /// `user` / `emoji-editor` / `moderator` / `admin`。管理画面の表示制御にフロントが使用する（#179）。
    pub role: String,
    /// 対応するローカル actors.id。フロントがストリーミングイベントの `reactorActorId` 等と
    /// 突き合わせて「自分自身の操作か」を判定するために使う。Snowflake ID なので
    /// JavaScript の53bit整数精度を超えるため文字列で返す（`NoteUserInfo.id` と同じ理由）。
    pub actor_id: String,
    /// 左下ナビ等の自分のアイコン表示用。avatar_media_id 経由のアップロード画像を優先する
    /// （`handlers::users::build_profile_response` と同じクエリパターン）。
    pub avatar_url: Option<String>,
    /// 表示言語設定（`ja` / `en`）。`None` は「自動」（ブラウザ設定に従う）。
    pub language_preference: Option<String>,
    /// 「今後は表示しない」にしたガイドのキー（`seiran_common::guides::HIDEABLE_GUIDES`）。
    pub hidden_guides: Vec<String>,
    /// 投稿のボタンバーの下にワンタッチリアクションバー（よく使う絵文字）を出すか
    /// （設定画面「表示」）。
    pub show_quick_reactions: bool,
    /// 絵文字リアクションを使うか（設定画面「表示」）。オフなら投稿のボタンバーは❤️だけになり、
    /// 付いたリアクション・ワンタッチリアクションバーも出さない。
    pub use_emoji_reactions: bool,
    /// ログイントークンは無期限のため、新しいフロントエンドはこの値を使わない
    /// （#222関連）。旧バージョンのフロントエンド（トークン有効期限があった当時の
    /// スライディング延命実装）が引き続き動作できるよう、後方互換のためだけに
    /// 新しいトークンを発行し直して返す。
    pub token: String,
    /// 凍結中かどうか。`true` の間、フロントは他の全画面をバイパスして本人ユーザー名＋
    /// 「あなたは凍結されています」＋ログアウトボタンのみの専用画面を表示する
    /// （他のAPIは `extract_auth` が `ACCOUNT_SUSPENDED` で拒否するため、この `me` だけが
    /// 凍結中でも呼べる例外）。
    pub is_suspended: bool,
    /// 既存DID転入フロー（`docs/account_migration.md`）由来のアカウントで、かつ
    /// データ取り込みが未完了（`completed`以外）の場合のみ`Some`。通常アカウントは`None`。
    /// 取り込みは裏で進み、アカウントはそのまま使える。フロントはこれを見て、メニューに
    /// 取り込み中の印を出す（状況は設定 > インポート）。
    pub migration_status: Option<String>,
    /// DID転出済み（`docs/account_migration.md`「転出元API対応」参照）。`is_suspended`と
    /// 異なり、`true`の間もフロントは通常のタイムライン等の読み取り画面をそのまま表示する。投稿・リアクション・リポスト・フォロー・
    /// リスト操作・DM送信等の書き込みUIのみを無効化する。
    pub did_moved_out: bool,
}

impl UserInfo {
    /// 作成直後のアカウント（登録・初期セットアップ・DID転入）の応答。作成直後は表示言語
    /// 「自動」・ガイド非表示なし・ワンタッチリアクションバー表示・絵文字リアクションを使う・凍結なし・転入未了なし・DID転出済みなし。転入経由の
    /// 呼び出し元だけが `migration_status` を上書きする。
    pub(crate) fn new_account(
        id: i64,
        username: String,
        email: String,
        role: &str,
        actor_id: i64,
        avatar_url: Option<String>,
        token: String,
    ) -> Self {
        Self {
            id,
            username,
            email,
            role: role.to_owned(),
            actor_id: actor_id.to_string(),
            avatar_url,
            language_preference: None,
            hidden_guides: Vec::new(),
            show_quick_reactions: true,
            use_emoji_reactions: true,
            token,
            is_suspended: false,
            migration_status: None,
            did_moved_out: false,
        }
    }
}

/// `at_migration_requests`に本ユーザーの行があり、かつ`completed`未満なら
/// そのステータス文字列を返す（`UserInfo.migration_status`用）。
/// 通常アカウント（転入経由でない）では常に`None`。
async fn fetch_incomplete_migration_status(state: &AppState, user_id: i64) -> Option<String> {
    seiran_common::repository::at_migration::incomplete_status_for_user(&state.db, user_id)
        .await
        .ok()
        .flatten()
}

/// actors.avatar_media_id がある場合は storage_providers から公開 URL を解決し、
/// なければ actors.avatar_url（リモート由来）をそのまま使う。
async fn fetch_avatar_url(state: &AppState, actor_id: i64) -> Option<String> {
    state
        .actors
        .find_avatar_url(actor_id)
        .await
        .ok()
        .flatten()
        .or_else(|| {
            Some(seiran_common::avatar::fallback_avatar_url(
                &state.local_domain,
                actor_id,
            ))
        })
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub identifier: String, // メールアドレス OR ユーザーネーム
    pub password: String,
    /// 画面に出ている表示言語。途中の転入へ戻ったとき、以後の案内メールをこの言語で送る
    /// （`at_migration_requests.language`）。無い・非対応なら `Accept-Language` から決める。
    pub language: Option<String>,
    /// 「このデバイスを記憶する」で受け取った信頼済みデバイスのトークン。有効なら二段階認証を省く。
    pub device_token: Option<String>,
}

/// 登録リクエストの形式検証（パスワード長・ユーザー名の書式・予約語）。
fn validate_registration_input(req: &RegisterRequest) -> Result<(), ApiError> {
    if req.username.is_empty() || req.password.len() < 8 {
        return Err(ApiError::BadRequest("INVALID_INPUT".into()));
    }
    validate_username(&req.username)
}

/// ユーザー名の形式・予約語を検証する（パスワード登録と外部プロバイダ経由の登録で共通）。
pub(crate) fn validate_username(username: &str) -> Result<(), ApiError> {
    if username.is_empty() {
        return Err(ApiError::BadRequest("INVALID_INPUT".into()));
    }
    // ユーザー名はドメイン名の1ラベルとして成立する文字列に限る（ATPハンドルの
    // `{username}.{domain}` 組み立てに必要、かつ `.` の有無でローカルIDとATPハンドルを
    // 判別可能にするため）。`seiran_common::username` 参照。
    if !seiran_common::is_valid_local_username(username) {
        return Err(ApiError::BadRequest("USERNAME_INVALID_FORMAT".into()));
    }
    if seiran_common::is_reserved_username(username) {
        return Err(ApiError::BadRequest("USERNAME_RESERVED".into()));
    }
    Ok(())
}

/// 登録に使うメールアドレスを解決する:
/// - registration_token が指定されている場合は email_verifications から取得（消費する）
/// - 省略されている場合は require_email_verification=false を確認して email フィールドを使用
async fn resolve_registration_email(
    state: &AppState,
    req: &RegisterRequest,
) -> Result<String, ApiError> {
    if let Some(token_str) = &req.registration_token {
        let token: uuid::Uuid = token_str
            .trim()
            .parse()
            .map_err(|_| ApiError::BadRequest("REGISTRATION_TOKEN_INVALID".into()))?;
        return state
            .email_verifications
            .consume(token)
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?
            .ok_or(ApiError::BadRequest("REGISTRATION_TOKEN_INVALID".into()));
    }
    let require_ev = state
        .site_settings
        .get("require_email_verification")
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .is_some_and(|v| v == "true");
    if require_ev {
        return Err(ApiError::BadRequest("REGISTRATION_TOKEN_INVALID".into()));
    }
    Ok(req
        .email
        .as_deref()
        .filter(|e| !e.is_empty() && e.contains('@'))
        .ok_or_else(|| ApiError::BadRequest("INVALID_INPUT".into()))?
        .trim()
        .to_lowercase())
}

/// ユーザー数上限のデフォルト。Bluesky公式が制限解除前のPDSに課すDID数上限に合わせる。
const DEFAULT_MAX_USER_ACCOUNTS: i64 = 100;

/// 新規登録・転入を受け付けられないほどアカウント数が上限に達しているか。
/// 上限は`site_settings.max_user_accounts`（0なら無制限）。数えるのは退会済み・凍結済み・
/// DID転出済みを含む全ローカルアカウント（`actor::count_local_accounts`）。
pub(crate) async fn account_limit_reached(state: &AppState) -> Result<bool, ApiError> {
    let max = seiran_common::rate_limit::setting_i64(
        state.site_settings.as_ref(),
        "max_user_accounts",
        DEFAULT_MAX_USER_ACCOUNTS,
    )
    .await;
    if max <= 0 {
        return Ok(false);
    }
    let count = seiran_common::repository::actor::count_local_accounts(&state.db)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(count >= max)
}

/// 管理者が新規登録・転入の受付を停止しているか（`site_settings.registration_closed`）。
pub(crate) async fn registration_closed(state: &AppState) -> Result<bool, ApiError> {
    Ok(state
        .site_settings
        .get("registration_closed")
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .is_some_and(|v| v == "true"))
}

/// 受付停止中なら`REGISTRATION_CLOSED`、上限到達中なら`ACCOUNT_LIMIT_REACHED`で拒否する。
/// 登録・メール確認・転入の各段階で呼ぶ。
pub(crate) async fn ensure_registration_open(state: &AppState) -> Result<(), ApiError> {
    if registration_closed(state).await? {
        return Err(ApiError::Forbidden("REGISTRATION_CLOSED"));
    }
    if account_limit_reached(state).await? {
        return Err(ApiError::Forbidden("ACCOUNT_LIMIT_REACHED"));
    }
    Ok(())
}

/// 利用規約同意を検証し、同意した文面（`agreed_tos_text`としてDBへ保存する値）を返す。
/// `terms_of_service_text`が空の場合はチェックボックス自体が画面に表示されないため、
/// `agree_tos`の値に関わらず常に`Ok(None)`（同意記録なし）。テキストが空でないのに
/// `agree_tos`が`true`でなければ登録を拒否する。`register`・既存DID転入フローの`start`共通。
pub(crate) async fn resolve_tos_agreement(
    state: &AppState,
    agree_tos: bool,
) -> Result<Option<String>, ApiError> {
    let text = state
        .site_settings
        .get("terms_of_service_text")
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(None);
    }
    if !agree_tos {
        return Err(ApiError::BadRequest("TOS_AGREEMENT_REQUIRED".into()));
    }
    Ok(Some(text))
}

/// メールアドレス・ユーザー名が未使用（転入中の確保を含む）であることを確認する
/// （利用者向けの早期エラー用。同時登録の最終的な排他は`create_local_account`が名簿へ
/// 入れるときの主キー制約が担う）。
pub(crate) async fn ensure_account_available(
    state: &AppState,
    email: &str,
    username: &str,
) -> Result<(), ApiError> {
    let internal = |e: sqlx::Error| ApiError::Internal(e.to_string());
    if state.users.email_exists(email).await.map_err(internal)?
        || account_claims::email_claimed(&state.db, email)
            .await
            .map_err(internal)?
        || seiran_common::repository::oidc::email_linked_to_other_user(&state.db, email, None)
            .await
            .map_err(internal)?
    {
        return Err(ApiError::Conflict("EMAIL_ALREADY_REGISTERED"));
    }
    if state
        .actors
        .find_including_withdrawn_by_username_domain(username, &state.local_domain)
        .await
        .map_err(internal)?
        .is_some()
        || account_claims::username_claimed(&state.db, username)
            .await
            .map_err(internal)?
    {
        return Err(ApiError::Conflict("USERNAME_TAKEN"));
    }
    Ok(())
}

pub(crate) fn parse_birthday(
    birthday: Option<&str>,
) -> Result<Option<chrono::NaiveDate>, ApiError> {
    birthday
        .filter(|s| !s.is_empty())
        .map(|s| {
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .map_err(|_| ApiError::BadRequest("BIRTHDAY_INVALID_FORMAT".into()))
        })
        .transpose()
}

/// 新規ローカルアカウントの DID をローカル計算で確定する（`register`・`setup`共通）。
/// アカウントは「DNS TXT 登録完了待ち」として作り、TXT 作成・PLC 送信・初期レコードは
/// `seiran_common::did_provision` が進める。シングルホストモードでは`None`。
pub(crate) fn prepare_did(
    state: &AppState,
    username: &str,
    log_tag: &str,
) -> Result<Option<PreparedDid>, ApiError> {
    state.did_provisioner.prepare(username).map_err(|e| {
        tracing::error!("[{}] did:plc genesis 準備失敗: {}", log_tag, e);
        ApiError::Internal("did:plc genesis 準備エラー".to_string())
    })
}

pub async fn register(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    ensure_registration_open(&state).await?;
    rate_limit::check_ip_not_blocked(&state, &ip).await?;
    // 作成数制限の枠は冒頭で予約し、登録が失敗したら取り消す（成功した登録だけを数える）。
    let reservation = rate_limit::reserve_account_creation(&state, &ip).await?;
    let result = register_account(&state, &ip, req).await;
    if result.is_err() {
        rate_limit::cancel_account_creation(&state, reservation).await;
    }
    result.map(Json)
}

async fn register_account(
    state: &AppState,
    ip: &ClientIp,
    req: RegisterRequest,
) -> Result<AuthResponse, ApiError> {
    verify_turnstile(state, req.turnstile_token.as_deref(), ip).await?;
    validate_registration_input(&req)?;
    let email = resolve_registration_email(state, &req).await?;
    ensure_account_available(state, &email, &req.username).await?;
    let agreed_tos_text = resolve_tos_agreement(state, req.agree_tos.unwrap_or(false)).await?;
    let password_hash = LocalAuthProvider::hash_password(&req.password).map_err(|e| {
        tracing::error!("[register] ハッシュ失敗: {}", e);
        ApiError::Internal("パスワード処理エラー".to_string())
    })?;
    let birth_date = parse_birthday(req.birthday.as_deref())?;
    create_account_and_login(
        state,
        NewAccountRequest {
            email: &email,
            password_hash: Some(&password_hash),
            username: &req.username,
            birth_date,
            agreed_tos_text: agreed_tos_text.as_deref(),
            oidc: None,
            log_tag: "register",
        },
    )
    .await
}

/// `create_account_and_login` の入力。
pub(crate) struct NewAccountRequest<'a> {
    pub email: &'a str,
    /// 外部プロバイダ経由の登録ではパスワードを持たない（`None`）。
    pub password_hash: Option<&'a str>,
    pub username: &'a str,
    pub birth_date: Option<chrono::NaiveDate>,
    pub agreed_tos_text: Option<&'a str>,
    /// 外部プロバイダのアカウントを紐付けて作る場合の `(provider, subject)`。
    pub oidc: Option<(&'a str, &'a str)>,
    pub log_tag: &'a str,
}

/// 入力の検証を終えたローカルアカウントを作り、ログイン済みの応答を返す
/// （パスワード登録と外部プロバイダ経由の登録で共通）。
pub(crate) async fn create_account_and_login(
    state: &AppState,
    req: NewAccountRequest<'_>,
) -> Result<AuthResponse, ApiError> {
    let did = prepare_did(state, req.username, req.log_tag)?;
    let pending_did = did.as_ref().map(PreparedDid::as_new_pending);

    // users・actors・DNS TXT 登録完了待ちの行は1トランザクションで作る。
    let actor_id = generate_snowflake_id(chrono::Utc::now());
    let user_id = seiran_common::repository::create_account(
        &state.db,
        &seiran_common::repository::NewAccount {
            email: req.email,
            password_hash: req.password_hash,
            role: "user",
            actor: &NewLocalActor {
                id: actor_id,
                username: req.username,
                domain: &state.local_domain,
                at_did: None,
                at_signing_key_pem: None,
                at_rotation_key_pem: None,
                birth_date: req.birth_date,
            },
            pending_did: pending_did.as_ref(),
            agreed_tos_text: req.agreed_tos_text,
            oidc: req.oidc,
        },
    )
    .await
    .map_err(|e| account_creation_error(e, req.log_tag))?;

    // 1段進め（Cloudflare 未設定ならここで DID 確定まで終わる）、残りはバックグラウンドで進める。
    if did.is_some() && state.did_provisioner.advance(actor_id).await {
        state.did_provisioner.kick(actor_id);
    }

    let (token, _jti) = state
        .local_auth
        .generate_token(user_id, req.email)
        .map_err(|e| {
            tracing::error!("[{}] JWT 生成失敗: {}", req.log_tag, e);
            ApiError::Internal("トークン生成エラー".to_string())
        })?;

    Ok(AuthResponse {
        token: token.clone(),
        user: UserInfo::new_account(
            user_id,
            req.username.to_string(),
            req.email.to_string(),
            "user",
            actor_id,
            Some(seiran_common::avatar::fallback_avatar_url(
                &state.local_domain,
                actor_id,
            )),
            token,
        ),
    })
}

/// `create_local_account`の失敗を API エラーへ変換する（`register`・`setup`共通）。事前の
/// 重複チェックをすり抜けた同時登録は一意制約違反として届くため、409 に変換する。
pub(crate) fn account_creation_error(
    e: impl Into<seiran_common::repository::AccountCreateError>,
    tag: &str,
) -> ApiError {
    use seiran_common::repository::AccountCreateError;
    let e = match e.into() {
        AccountCreateError::EmailLinkedToOidc => {
            return ApiError::Conflict("EMAIL_ALREADY_REGISTERED")
        }
        AccountCreateError::Db(e) => e,
    };
    if let sqlx::Error::Database(db) = &e {
        match db.constraint() {
            Some("users_email_key") | Some(account_claims::EMAIL_CLAIM_CONSTRAINT) => {
                return ApiError::Conflict("EMAIL_ALREADY_REGISTERED")
            }
            Some("actors_ap_uri_key") | Some(account_claims::USERNAME_CLAIM_CONSTRAINT) => {
                return ApiError::Conflict("USERNAME_TAKEN")
            }
            _ => {}
        }
    }
    tracing::error!("[{}] アカウント作成失敗: {}", tag, e);
    ApiError::Internal("アカウント作成エラー".to_string())
}

/// ログイン成功後（パスワード検証・TOTP検証いずれも完了済み）の共通処理:
/// 本トークン発行 + プロフィール情報の組み立て。`login`・`totp_verify`の両方から呼ぶ。
pub(crate) async fn finish_login(
    state: &AppState,
    user_id: i64,
    email: String,
) -> Result<AuthResponse, ApiError> {
    // ログイン成功でブルートフォース判定ウィンドウをリセットする（#223フォローアップ）。
    // 失敗しても致命的ではないためログのみ（ログイン自体は継続する）。
    if let Err(e) = state.users.touch_last_login_success(user_id).await {
        tracing::warn!("[login] last_login_success_at 更新失敗: {}", e);
    }

    let (token, _jti) = state
        .local_auth
        .generate_token(user_id, &email)
        .map_err(|e| {
            tracing::error!("[login] JWT 生成失敗: {}", e);
            ApiError::Internal("トークン生成エラー".to_string())
        })?;

    let user = load_user_info(state, user_id, email, token.clone()).await?;
    Ok(AuthResponse { token, user })
}

/// 既存アカウントの `UserInfo` を DB から組み立てる（ログイン応答と `GET /api/auth/me` で共有）。
async fn load_user_info(
    state: &AppState,
    user_id: i64,
    email: String,
    token: String,
) -> Result<UserInfo, ApiError> {
    let role = state
        .users
        .find_role_by_user_id(user_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "user".to_string());

    let actor = state
        .actors
        .find_local_by_user_id(user_id)
        .await
        .map_err(|e| {
            tracing::error!("[user-info] アクター取得失敗: {}", e);
            ApiError::Internal(e.to_string())
        })?
        .ok_or(ApiError::NotFound("NOT_FOUND"))?;

    let language_preference = state
        .users
        .find_language_preference_by_user_id(user_id)
        .await
        .ok()
        .flatten();
    let hidden_guides = state
        .users
        .find_hidden_guides(user_id)
        .await
        .unwrap_or_default();
    let show_quick_reactions = state
        .users
        .find_show_quick_reactions(user_id)
        .await
        .unwrap_or(true);
    let use_emoji_reactions = state
        .users
        .find_use_emoji_reactions(user_id)
        .await
        .unwrap_or(true);

    Ok(UserInfo {
        id: user_id,
        username: actor.username,
        email,
        role,
        actor_id: actor.id.to_string(),
        avatar_url: fetch_avatar_url(state, actor.id).await,
        language_preference,
        hidden_guides,
        show_quick_reactions,
        use_emoji_reactions,
        token,
        is_suspended: actor.suspended_at.is_some(),
        migration_status: fetch_incomplete_migration_status(state, user_id).await,
        did_moved_out: actor.did_moved_out_at.is_some(),
    })
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum LoginResponse {
    Success(Box<AuthResponse>),
    TotpRequired(TotpRequiredResponse),
    MigrationResume(MigrationResumeResponse),
}

/// ログインの識別子とパスワードが、アカウントのまだできていない DID 転入（希望したユーザー名・
/// 新しいパスワード）と一致したときの応答。フロントは転入画面へ移って続きから進める。
#[derive(Serialize)]
pub struct MigrationResumeResponse {
    pub migration_resume: crate::handlers::migration::MigrationSession,
}

#[derive(Serialize)]
pub struct TotpRequiredResponse {
    /// 二段階目が必要なことを表す。名前は旧版のフロントエンドとの互換のために残している
    /// （認証アプリ以外の方式でも `true`）。
    pub totp_required: bool,
    pub pending_token: String,
    /// 認証アプリのコードを受け付けるか。
    pub totp: bool,
    /// メールのコードを受け付けるか。
    pub email: bool,
    /// このログインでメールのコードを送ったか（直前に送ったばかりで送り直さなかった場合も `true`）。
    pub email_code_sent: bool,
}

/// アカウントが見つからなかったログイン。識別子が DID 転入中の名前（またはメール）で、
/// パスワードが転入の開始時に決めたものと一致すれば、転入画面へ戻すトークンを返す。
/// 期限切れで打ち切られた転入と一致すれば `MIGRATION_EXPIRED`。どの経路も Argon2 の照合を
/// ちょうど1回行い、パスワードが違えば同じ `INVALID_CREDENTIALS` を返すので、転入中の名前が
/// あるかどうかは応答からも時間からも分からない。
async fn login_to_migration(
    state: &AppState,
    req: &LoginRequest,
    headers: &HeaderMap,
) -> Result<Json<LoginResponse>, ApiError> {
    use seiran_common::repository::at_migration as migration_repo;
    let internal = |e: sqlx::Error| ApiError::Internal(e.to_string());
    let password_matches = |hash: &str| {
        matches!(
            LocalAuthProvider::verify_password(&req.password, hash),
            Ok(true)
        )
    };

    if let Some(m) = migration_repo::find_resumable_by_identifier(&state.db, &req.identifier)
        .await
        .map_err(internal)?
    {
        if !password_matches(&m.password_hash) {
            return Err(ApiError::Unauthorized("INVALID_CREDENTIALS"));
        }
        // 照合の間に完了・打ち切りされていたら、通常のログイン失敗と同じに扱う。
        let language = crate::i18n::request_language(req.language.as_deref(), headers);
        return match crate::handlers::migration::reissue_session(state, m.id, language).await? {
            Some(session) => Ok(Json(LoginResponse::MigrationResume(
                MigrationResumeResponse {
                    migration_resume: session,
                },
            ))),
            None => Err(ApiError::Unauthorized("INVALID_CREDENTIALS")),
        };
    }
    if let Some(hash) = migration_repo::find_expired_password_hash(&state.db, &req.identifier)
        .await
        .map_err(internal)?
    {
        if password_matches(&hash) {
            return Err(ApiError::Unauthorized("MIGRATION_EXPIRED"));
        }
        return Err(ApiError::Unauthorized("INVALID_CREDENTIALS"));
    }
    let _ = LocalAuthProvider::verify_password(&req.password, LocalAuthProvider::dummy_hash());
    Err(ApiError::Unauthorized("INVALID_CREDENTIALS"))
}

pub async fn login(
    State(state): State<AppState>,
    ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    // Turnstile は課さない。同じ ID/PW を受け付ける ATP の createSession には Turnstile を
    // 付けられず、総当たり対策としてはこの回数制限（両経路共通）が実体になるため。
    rate_limit::check_ip_not_blocked(&state, &ip).await?;

    let row = if req.identifier.contains('@') {
        state.users.find_login_by_email(&req.identifier).await
    } else {
        state.users.find_login_by_username(&req.identifier).await
    }
    .map_err(|e| {
        tracing::error!("[login] DB エラー: {}", e);
        ApiError::Internal(e.to_string())
    })?;

    // ユーザー不在・パスワード未設定の場合もダミーハッシュに対してArgon2検証を実行し、
    // Argon2の計算時間の有無で応答時間に差が出てユーザー列挙につながるのを防ぐ
    // （タイミング攻撃対策）。
    let row = match row {
        Some(r) if r.password_hash.is_some() => r,
        _ => {
            // ユーザーが実在しない場合も試行として記録する（存在しないユーザー名を
            // 騙ったブルートフォースも同じ種類数制限で捕捉するため）。
            rate_limit::check_and_record_credential_attempt(
                &state,
                AttemptKind::Login,
                &ip,
                &req.identifier,
                &req.password,
                None,
            )
            .await?;
            return login_to_migration(&state, &req, &headers).await;
        }
    };
    let user_id = row.id;
    let email = row.email;
    let hash = row.password_hash.expect("直前のガードでSomeを確認済み");

    let window_reset_at = rate_limit::window_reset_at(&state, user_id).await;
    rate_limit::check_and_record_credential_attempt(
        &state,
        AttemptKind::Login,
        &ip,
        &req.identifier,
        &req.password,
        window_reset_at,
    )
    .await?;

    match LocalAuthProvider::verify_password(&req.password, &hash) {
        Ok(true) => {}
        _ => return Err(ApiError::Unauthorized("INVALID_CREDENTIALS")),
    }

    // 二段階認証（認証アプリ・メール）が有効なら本トークンではなく、コード検証待ちの
    // 短命トークンだけを返す（本トークンは totp_verify で発行する）。記憶済みデバイスなら省く。
    let methods = crate::two_factor::methods(&state, user_id).await?;
    if methods.required()
        && !crate::two_factor::is_trusted_device(&state, user_id, req.device_token.as_deref())
            .await?
    {
        let pending_token = state
            .local_auth
            .generate_pending_totp_token(user_id)
            .map_err(|e| {
                tracing::error!("[login] pending totp token 生成失敗: {}", e);
                ApiError::Internal("トークン生成エラー".to_string())
            })?;
        let mut email_code_sent = false;
        if methods.email {
            let subject = crate::two_factor::find_subject(&state, user_id).await?;
            let language = crate::i18n::request_language(req.language.as_deref(), &headers);
            // 認証アプリでも入れるので、メールが送れなくてもコード入力画面へは進める。
            match crate::two_factor::send_email_code(&state, &subject, language).await {
                Ok(_) => email_code_sent = true,
                Err(e) => tracing::error!("[login] 確認コード送信失敗: {:?}", e),
            }
        }
        return Ok(Json(LoginResponse::TotpRequired(TotpRequiredResponse {
            totp_required: true,
            pending_token,
            totp: methods.totp,
            email: methods.email,
            email_code_sent,
        })));
    }

    let auth = finish_login(&state, user_id, email).await?;
    Ok(Json(LoginResponse::Success(Box::new(auth))))
}

pub async fn me(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<UserInfo>, ApiError> {
    // 凍結中でも自分のユーザー名を見てログアウトできる必要があるため、`extract_auth` の
    // suspendedチェックは経由しない（`middleware::auth` のコメント参照）。
    let auth_user = extract_auth_allow_suspended(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await
    .map_err(|_| ApiError::Unauthorized("UNAUTHORIZED"))?;

    // ログイントークンは無期限化済み（#222関連）で、新しいフロントエンドはこの`token`を
    // 使ったトークン差し替えを行わない。旧バージョンのフロントエンド（スライディング延命
    // 実装済み）が引き続き動作できるよう、レスポンス形状の後方互換のためだけに発行する。
    let (token, _jti) = state
        .local_auth
        .generate_token(auth_user.user_id, &auth_user.email)
        .map_err(|e| ApiError::Internal(format!("[me] トークン再発行失敗: {}", e)))?;

    Ok(Json(
        load_user_info(&state, auth_user.user_id, auth_user.email, token).await?,
    ))
}

// =====================================================================
// パスワードリセット
// =====================================================================

#[derive(Deserialize)]
pub struct RequestPasswordResetRequest {
    pub email: String,
    /// メールを送る言語（フロントが画面に出している表示言語）。無い・非対応なら
    /// `Accept-Language` から決める（`i18n::request_language`）。
    pub language: Option<String>,
}

#[derive(Serialize)]
pub struct MessageResponse {
    pub message: String,
}

#[derive(Deserialize)]
pub struct VerifyResetTokenQuery {
    pub token: String,
}

#[derive(Serialize)]
pub struct ValidResponse {
    pub valid: bool,
}

#[derive(Deserialize)]
pub struct ResetPasswordRequest {
    pub token: String,
    pub new_password: String,
}

/// POST /api/auth/request-password-reset
/// メールアドレスを受け取りリセットリンクを送信する。
/// ユーザーが存在しない場合も同一レスポンスを返す（ユーザー存在確認攻撃を防ぐ）。
pub async fn request_password_reset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RequestPasswordResetRequest>,
) -> Result<Json<MessageResponse>, ApiError> {
    let email = req.email.trim().to_lowercase();

    // ユーザーを検索（存在しなくても同一レスポンス）
    let user_id = state
        .users
        .find_id_by_email(&email)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    if let Some(user_id) = user_id {
        let max_active = state
            .site_settings
            .get("password_reset_max_active")
            .await
            .ok()
            .flatten()
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(10)
            .max(1);
        let active = state
            .password_resets
            .count_active_by_user(user_id)
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        // アドレスの存在や制限到達を外部へ漏らさないため、同じ成功レスポンスで終了する。
        if active >= max_active {
            return Ok(Json(MessageResponse {
                message: "リセットリンクを送信しました（メールが存在する場合）".to_owned(),
            }));
        }
        let reset_id = generate_snowflake_id(chrono::Utc::now());

        // password_resets に INSERT。token は DB の DEFAULT gen_random_uuid() で生成。
        let token = state
            .password_resets
            .insert(reset_id, user_id)
            .await
            .map_err(|e| {
                ApiError::Internal(format!("[request-password-reset] DB エラー: {}", e))
            })?;

        if let Some(token) = token {
            let reset_url = format!(
                "https://{}/reset-password?token={}",
                state.local_domain, token
            );
            let smtp_settings = state.site_settings.get_all().await.unwrap_or_default();
            let language = crate::i18n::request_language(req.language.as_deref(), &headers);
            if let Err(e) =
                send_password_reset_email(&smtp_settings, language, &email, &reset_url).await
            {
                tracing::error!(
                    "[request-password-reset] メール送信失敗（処理は継続）: {}",
                    e
                );
            }
        }
    }

    Ok(Json(MessageResponse {
        message: "リセットリンクを送信しました（メールが存在する場合）".to_owned(),
    }))
}

/// GET /api/auth/verify-reset-token?token={uuid}
/// トークンの有効性を検証する（副作用なし）。
pub async fn verify_reset_token(
    Query(params): Query<VerifyResetTokenQuery>,
    State(state): State<AppState>,
) -> Result<Json<ValidResponse>, ApiError> {
    // UUID 形式の検証
    uuid::Uuid::parse_str(&params.token).map_err(|_| ApiError::NotFound("RESET_TOKEN_INVALID"))?;

    let user_id = state
        .password_resets
        .find_valid_user_id(&params.token)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    if user_id.is_none() {
        return Err(ApiError::NotFound("RESET_TOKEN_INVALID"));
    }

    Ok(Json(ValidResponse { valid: true }))
}

/// POST /api/auth/reset-password
/// トークンを消費してパスワードを更新する。
pub async fn reset_password(
    State(state): State<AppState>,
    Json(req): Json<ResetPasswordRequest>,
) -> Result<Json<MessageResponse>, ApiError> {
    // UUID 形式の検証
    uuid::Uuid::parse_str(&req.token)
        .map_err(|_| ApiError::BadRequest("RESET_TOKEN_INVALID".to_owned()))?;

    // パスワード長チェック
    if req.new_password.len() < 8 {
        return Err(ApiError::BadRequest("PASSWORD_TOO_SHORT".to_owned()));
    }

    // Argon2 でハッシュ化
    let password_hash = LocalAuthProvider::hash_password(&req.new_password).map_err(|e| {
        tracing::error!("[reset-password] ハッシュ失敗: {}", e);
        ApiError::Internal("パスワード処理エラー".to_string())
    })?;

    // トークン消費とパスワード更新を同一トランザクションで行う。
    // UPDATE ... RETURNING により、並行リクエストの片方だけが成功する。
    let updated = state
        .password_resets
        .consume_and_update_password(&req.token, &password_hash)
        .await
        .map_err(|e| ApiError::Internal(format!("[reset-password] atomic UPDATE 失敗: {}", e)))?;
    if !updated {
        return Err(ApiError::BadRequest("RESET_TOKEN_INVALID".to_owned()));
    }

    Ok(Json(MessageResponse {
        message: "パスワードを更新しました".to_owned(),
    }))
}
