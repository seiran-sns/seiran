//! リモートFediアクターのfeatured collection（ピン留め投稿, #61）同期ジョブ。
//!
//! DB登録済みアクターのプロフィール表示のたびに積まれ、表示自体は常にDB上の既存
//! `pinned_posts`をそのまま返す（`jobs::also_known_as_verify`と同じ「表示時再検証」
//! パターン）。Authorized Fetch（secure mode）を要求するリモートだと同期フェッチが
//! 数秒かかることがあり、プロフィール表示のたびにブロッキングで待つのは体感速度を
//! 損なうため、`handlers::users::sync_remote_fedi_pinned`（旧同期実装）から切り出した。

use std::sync::Arc;

use crate::ap::ApClient;
use crate::jobs::inbound_activity_process::save_fetched_notes;
use crate::queue::worker::{InboxContext, JobContext};
use crate::repository::{
    ActorRepository, PgActorRepository, PgPinnedPostsRepository, PinnedPostsRepository,
};

pub async fn handle(actor_id: i64, ctx: Arc<JobContext>) -> Result<(), String> {
    let Some(pool) = &ctx.db_pool else {
        tracing::warn!("[RemoteFeaturedSync] DB pool 未設定のためスキップ");
        return Ok(());
    };
    let Some(inbox) = ctx.inbox.as_ref() else {
        tracing::warn!("[RemoteFeaturedSync] InboxContext 未設定のためスキップ");
        return Ok(());
    };
    let actors = PgActorRepository::new(pool.clone());

    let Some(actor) = actors
        .find_by_id(actor_id)
        .await
        .map_err(|e| format!("アクター取得失敗: {}", e))?
    else {
        return Ok(());
    };
    let Some(ap_uri) = actor.ap_uri.clone() else {
        return Ok(());
    };

    sync_remote_featured(
        inbox,
        &ctx.ap_client,
        actor_id,
        &ap_uri,
        ctx.system_signing_key().as_ref(),
    )
    .await
}

/// リモートアクターの featured collection を取得し、投稿を Create 受信と同じ保存経路
/// （`save_fetched_notes`）で保存して `pinned_posts` へ同期する。ジョブ（`handle`）と、
/// 初回表示でその場同期するプロフィール API の両方が使う。取得に失敗したらピン留めは
/// 変更せず `Ok` で返す（プロフィール表示自体は失敗させない）。
pub async fn sync_remote_featured(
    inbox: &InboxContext,
    ap_client: &ApClient,
    actor_id: i64,
    ap_uri: &str,
    signing_key: Option<&(String, String)>,
) -> Result<(), String> {
    let notes = match crate::ap::fetch_ap_featured(
        ap_client,
        ap_uri,
        signing_key.map(|(k, p)| (k.as_str(), p.as_str())),
    )
    .await
    {
        Ok(notes) => notes,
        Err(e) => {
            tracing::info!(
                "[RemoteFeaturedSync] featured collection 取得失敗（スキップ）: actor_id={} {}",
                actor_id,
                e
            );
            return Ok(());
        }
    };

    let post_ids = save_fetched_notes(&notes, ap_uri, inbox, ap_client).await;

    PgPinnedPostsRepository::new(inbox.db_pool.clone())
        .sync_from_remote(actor_id, &post_ids, chrono::Utc::now())
        .await
        .map_err(|e| format!("pinned_posts 同期失敗: {}", e))
}
