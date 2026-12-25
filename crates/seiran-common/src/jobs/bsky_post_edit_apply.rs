//! Bsky投稿の編集の反映（`Job::BskyPostEditApply`）。
//!
//! PDSは投稿レコードの更新を何でも受理するが、AppViewは期限・回数・変更箇所の条件を満たす
//! ものだけを採用する。条件をこちらに複製すると本家の変更でずれるので、AppViewに問い合わせて
//! 採用された版だけを反映する。

use std::sync::Arc;

use crate::queue::worker::JobContext;
use crate::repository::post_edit::PostEditOutcome;

pub async fn handle(at_uri: String, cid: String, ctx: Arc<JobContext>) -> Result<(), String> {
    let Some(inbox) = &ctx.inbox else {
        tracing::warn!("[BskyPostEditApply] InboxContext未設定のためスキップ: {at_uri}");
        return Ok(());
    };
    let pool = &inbox.db_pool;
    let Some((post_id, actor_id)) = inbox
        .post_repo
        .find_id_and_actor_by_at_uri(&at_uri)
        .await
        .map_err(|e| format!("投稿検索失敗: {e}"))?
    else {
        return Ok(());
    };
    let http = ctx.ap_client.http.as_ref();
    let post = crate::atp::fetch_single_bsky_post(http, &at_uri)
        .await?
        .ok_or_else(|| format!("AppViewから投稿を取得できません: {at_uri}"))?;
    if post.edited_at.is_none() {
        return Err(format!(
            "AppViewがまだ編集を反映していないか、却下しました: {at_uri} cid={cid}"
        ));
    }
    let incoming = crate::atp::client::prepare_appview_post(pool, actor_id, &post).await?;
    let outcome = crate::atp::ingest::apply_bsky_edit(pool, post_id, &incoming)
        .await
        .map_err(|e| format!("編集の保存失敗: {e}"))?;
    if matches!(outcome, PostEditOutcome::Applied { .. }) {
        crate::streaming::broadcast_note_edited(
            &inbox.stream_hub,
            inbox.follow_repo.as_ref(),
            pool,
            post_id,
        )
        .await;
        tracing::info!("[BskyPostEditApply] 編集を反映: {at_uri}");
    }
    Ok(())
}
