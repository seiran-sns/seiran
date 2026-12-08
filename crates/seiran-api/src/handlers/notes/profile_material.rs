use super::*;

/// 現在のピン留め状態から、Bsky プロフィールへ反映すべき最新1件の strongRef（uri, cid）を解決する。
pub async fn resolve_bsky_pinned_post(state: &AppState, actor_id: i64) -> Option<(String, String)> {
    seiran_common::atp::profile_recommit::resolve_bsky_pinned_post(
        state.pinned_posts.as_ref(),
        state.posts.as_ref(),
        actor_id,
    )
    .await
}

/// Bsky プロフィール（`app.bsky.actor.profile`）を今の値で再コミットする（pin/unpin 後の
/// `pinnedPost`、設定画面での「ログアウトしたユーザーに表示しない」の切り替え後）。
/// 失敗してもログのみ（呼び出し元の変更自体は成功済みのため伝播しない）。
pub(crate) async fn recommit_bsky_profile(state: &AppState, actor_id: i64) {
    seiran_common::atp::profile_recommit::recommit_bsky_profile(
        &state.db,
        &state.atp_service,
        state.pinned_posts.as_ref(),
        state.posts.as_ref(),
        actor_id,
    )
    .await
}

/// ATP プロフィール再コミットに必要な現在の display_name/bio/avatar・banner blob 情報を取得する。
pub(crate) async fn fetch_atp_profile_material(
    state: &AppState,
    actor_id: i64,
) -> Result<seiran_common::atp::profile_recommit::AtpProfileMaterial, sqlx::Error> {
    seiran_common::atp::profile_recommit::fetch_atp_profile_material(&state.db, actor_id).await
}
