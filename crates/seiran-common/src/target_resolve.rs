//! フォロー対象文字列（ローカルユーザー名 / `@user@domain` / `https://...` / `did:...` /
//! ATPハンドル）を解決し、必要ならリモートアクターをDBへupsertして返す共通ロジック。
//!
//! 元は`seiran-api`のハンドラ層（`handlers::target_resolve`）にあったが、フォロー・リスト
//! メンバー追加等の既存呼び出し元に加え、`link_target`（bio/profile_fields内リンクの解決、
//! SPA内「開く」機能とも共有）からも同じ解決処理が必要になったため、URL分類のみを扱う
//! `follow_target`と同様に`seiran-common`へ移動した（挙動不変のリファクタ）。

use crate::ap::ApClient;
use crate::atp::fetch_bsky_profile;
use crate::follow_target::{classify_follow_target, FollowTargetKind};
use crate::repository::{Actor, ActorRepository};
use crate::ApError;

/// `resolve_and_upsert_target`が必要とする依存の束。`seiran-api`の`AppState`・
/// `seiran-common`のジョブ（`JobContext`/`InboxContext`）のどちらからも組み立てられるよう、
/// 具象の`AppState`型には依存しない最小限のフィールドだけを持つ。
pub struct TargetResolveContext<'a> {
    pub actors: &'a dyn ActorRepository,
    pub db_pool: &'a sqlx::PgPool,
    pub job_queue: &'a dyn crate::traits::JobQueue,
    pub ap_client: &'a ApClient,
    pub local_domain: &'a str,
    /// 署名付きGETに使う鍵（`(key_id, private_key_pem)`）。未設定なら未署名GETにフォールバック。
    pub system_signing_key: Option<(String, String)>,
}

pub async fn resolve_and_upsert_target(
    ctx: &TargetResolveContext<'_>,
    target: &str,
) -> Result<Actor, ApError> {
    match classify_follow_target(target, ctx.local_domain) {
        FollowTargetKind::Local(username) => resolve_local(ctx, &username).await,
        FollowTargetKind::Bsky(handle_or_did) => resolve_bsky(ctx, &handle_or_did).await,
        FollowTargetKind::Fedi(t) => resolve_fedi(ctx, &t).await,
    }
}

async fn resolve_local(ctx: &TargetResolveContext<'_>, username: &str) -> Result<Actor, ApError> {
    ctx.actors
        .find_by_username_domain(username, ctx.local_domain)
        .await
        .map_err(|e| ApError::Other(format!("DBエラー: {}", e)))?
        .ok_or_else(|| ApError::Other("ローカルユーザーが見つかりません".to_string()))
}

async fn resolve_bsky(
    ctx: &TargetResolveContext<'_>,
    actor_id_or_handle: &str,
) -> Result<Actor, ApError> {
    let bsky_resp = fetch_bsky_profile(&ctx.ap_client.http, actor_id_or_handle)
        .await
        .map_err(|e| ApError::Other(format!("Bskyプロフィール取得失敗: {}", e)))?;
    let did = bsky_resp.did.clone();

    // 自インスタンスのローカルアクター本人が DID 経由で見つかった場合は、AppView 側の
    // ハンドル表記（`user.domain` 形式）で username 列を上書きしてしまわないよう upsert を
    // スキップする（ローカルユーザーの完全な Bsky ハンドルを target に指定した場合にここへ来うる）。
    if let Ok(Some(existing)) = ctx.actors.find_by_did(&did).await {
        if existing.actor_type == "local" {
            return Ok(existing);
        }
    }

    let actor_id = crate::seiran_actor_merge::discover_bsky_profile(
        ctx.db_pool,
        ctx.job_queue,
        &(&bsky_resp).into(),
        crate::seiran_actor_merge::DeclarationLookup::Always,
        true,
    )
    .await
    .map_err(|e| ApError::Other(format!("DBエラー: {}", e)))?
    .actor_id;

    ctx.actors
        .find_by_id(actor_id)
        .await
        .map_err(|e| ApError::Other(format!("DBエラー: {}", e)))?
        .ok_or_else(|| ApError::Other("アクター取得に失敗しました".to_string()))
}

async fn resolve_fedi(ctx: &TargetResolveContext<'_>, target: &str) -> Result<Actor, ApError> {
    let target_uri = if target.starts_with("https://") || target.starts_with("http://") {
        target.to_string()
    } else {
        let parts: Vec<&str> = target.splitn(2, '@').collect();
        if parts.len() != 2 {
            return Err(ApError::Other(format!(
                "ターゲット形式が不正です: {}",
                target
            )));
        }
        match ctx.ap_client.resolve_webfinger(parts[0], parts[1]).await {
            Ok(uri) => uri,
            // 相手サーバーが一時的に WebFinger に応じなくても、取り込み済みのリモートユーザーなら
            // 保存済みの行をそのまま使う（開く・リスト追加を止めないため）。
            Err(e) => {
                return ctx
                    .actors
                    .find_by_username_domain(parts[0], parts[1])
                    .await
                    .map_err(|e| ApError::Other(format!("DBエラー: {}", e)))?
                    .filter(|a| a.actor_type != "local")
                    .ok_or(e);
            }
        }
    };

    // target_uri が自ドメイン（`https://{local_domain}/users/{username}`）を指す場合、
    // 新規 fedi 行を作らずローカル行を返す（ローカル行は ap_uri で照合できないため、ここで
    // ガードしないとURL指定フォロー等で影の重複 fedi 行が生成される）。
    if let Some(local_username) = crate::ap::extract_local_username(&target_uri, ctx.local_domain) {
        return ctx
            .actors
            .find_by_username_domain(local_username, ctx.local_domain)
            .await
            .map_err(|e| ApError::Other(format!("DBエラー: {}", e)))?
            .ok_or_else(|| ApError::Other("ローカルユーザーが見つかりません".to_string()));
    }

    if let Some(existing) = ctx
        .actors
        .find_by_ap_uri(&target_uri)
        .await
        .map_err(|e| ApError::Other(format!("DBエラー: {}", e)))?
    {
        return Ok(existing);
    }

    let remote_ap = ctx
        .ap_client
        .fetch_actor_with_key(
            &target_uri,
            crate::ap::client::signing_key_refs(&ctx.system_signing_key),
        )
        .await?;
    let profile = crate::repository::FediActorProfile::from_ap_actor(&remote_ap, &target_uri, None)
        .map_err(|e| ApError::Other(e.to_string()))?;
    let remote_actor_id = crate::seiran_actor_merge::discover_fedi_profile(
        ctx.db_pool,
        ctx.job_queue,
        &profile,
        true,
    )
    .await
    .map_err(|e| ApError::Other(format!("DBエラー: {}", e)))?
    .actor_id;

    ctx.actors
        .find_by_id(remote_actor_id)
        .await
        .map_err(|e| ApError::Other(format!("DBエラー: {}", e)))?
        .ok_or_else(|| ApError::Other("アクター取得に失敗しました".to_string()))
}
