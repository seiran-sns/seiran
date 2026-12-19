use axum::{extract::State, response::IntoResponse, Json};
use serde_json::json;

use crate::handlers::emojis::fetch_public_emojis;
use crate::handlers::notes::validation::strip_html_tags;
use crate::handlers::notes::BSKY_MAX_TEXT_GRAPHEMES;
use crate::AppState;
use seiran_common::version::SERVER_VERSION;

/// Misskey 互換クライアントがサーバー種別判定に使用するエンドポイント。
/// `features.miauth: true` がなければ Aria 等が MiAuth フローに進まない。
pub async fn api_meta(State(state): State<AppState>) -> impl IntoResponse {
    let settings = state.site_settings.get_all().await.unwrap_or_default();
    let get = |k: &str| settings.get(k).cloned().unwrap_or_default();

    // 自インスタンスのストレージ（R2等、`window.location.origin`とは別サブドメインで
    // 運用されることが多い）はフロントの`/proxy`（SSRF対策・容量上限付き）を経由せず
    // 直接参照させるため、有効なプロバイダーの公開URLをそのまま返す。
    let internal_media_origins: Vec<String> = state
        .storage_providers
        .list_active()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.public_url)
        .collect();

    let require_email_verification = get("require_email_verification") == "true";

    // サイト外観（#30）。未設定時はデフォルト（name=seiran）。
    // site_name はHTML可（#243、ログイン画面のサイトタイトル表示に使う）。Misskey互換の
    // `name`やnodeinfo/PWAマニフェスト等、HTML想定でない場所へはタグ除去したプレーンテキストを渡す。
    let site_title_html = {
        let n = get("site_name");
        if n.is_empty() {
            "seiran".to_string()
        } else {
            n
        }
    };
    let site_name = strip_html_tags(&site_title_html);

    // Misskey クライアントの絵文字ピッカー・投稿フォームが参照する標準フィールド。
    // 値は `/api/emojis` および `notes/create` の実際のバリデーションと同じソースを使う。
    let emojis = fetch_public_emojis(&state.db).await;

    // 外部プロキシ未設定時は自インスタンスの `/proxy`（SSRF対策済み、`GET /proxy?url=...`）に
    // フォールバックする（本家Misskeyの慣行）。空文字列のまま返すと、Aria等のクライアントが
    // `{mediaProxyUrl}/image.webp?url=...` という形式でURLを組み立てる際に不正なURLになり、
    // リモートインスタンスアイコン等の画像取得が軒並み失敗する。
    let media_proxy_url = {
        let v = get("media_proxy_url");
        if v.is_empty() {
            format!("https://{}/proxy", state.local_domain)
        } else {
            v
        }
    };

    let account_limit_reached = crate::handlers::auth::account_limit_reached(&state)
        .await
        .unwrap_or(false);
    let registration_closed = get("registration_closed") == "true";
    let registration_disabled = registration_closed || account_limit_reached;

    Json(json!({
        "uri": format!("https://{}", state.local_domain),
        "name": site_name,
        "version": SERVER_VERSION,
        "features": {
            "registration": !registration_disabled,
            "miauth": true
        },
        "requireEmailVerification": require_email_verification,
        "turnstileSiteKey": get("turnstile_site_key"),
        // Google 認証の client id / secret が揃っているか（ログイン・登録画面のボタン表示用）。
        "googleLoginEnabled": !get("google_client_id").trim().is_empty()
            && !get("google_client_secret").trim().is_empty(),
        "siteColor": get("site_color"),
        "siteIconUrl": get("site_icon_url"),
        "mediaProxyUrl": media_proxy_url,
        // ログイン画面デザイン（#243）。siteTitleHtml/siteDescriptionHtmlは管理者のみが
        // 書き込める設定値なのでサニタイズせず生HTMLのまま返す（フロント側もそのまま描画する）。
        "siteTitleHtml": site_title_html,
        "siteDescriptionHtml": get("site_description"),
        // 利用規約。空文字列なら登録画面は同意チェックボックス自体を表示しない。
        // site_description等と同じくHTML可・サニタイズしない管理者専用入力。
        "termsOfServiceHtml": get("terms_of_service_text"),
        // Misskey 互換の運営者情報（「このサイトについて」の運営者名・問い合わせ先と同じ値）。
        "maintainerName": Some(get("operator_name")).filter(|v| !v.trim().is_empty()),
        "maintainerEmail": Some(get("contact_email")).filter(|v| !v.trim().is_empty()),
        "loginBackgroundUrl": get("login_bg_url"),
        "loginBackgroundType": get("login_bg_type"),
        "internalMediaOrigins": internal_media_origins,
        "emojis": emojis,
        // Bsky 配信時の書記素クラスタ上限（validate_text_length と同じ値）。
        // Fedi のみ配信時は上限が緩む（10,000バイト/3,000書記素）が、Misskey クライアントの
        // 投稿フォームは単一の数値しか扱えないため、より厳しい方（既定の配信先である Bsky 側）を返す。
        "maxNoteTextLength": BSKY_MAX_TEXT_GRAPHEMES,
        "disableRegistration": registration_disabled,
        // ユーザー数上限（`site_settings.max_user_accounts`）に達していて新規登録・転入できない。
        // フロントの登録・転入フォームが先に案内を出すために使う。
        "accountLimitReached": account_limit_reached,
        // 管理者が受付を停止している（`site_settings.registration_closed`）。
        "registrationClosed": registration_closed
    }))
}
