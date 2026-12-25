use super::note_input::normalize_ap_poll;
use super::note_save::{
    article_url_of, build_note_extras, note_updated_at, queue_link_cards_for_post,
    resolve_note_content,
};
use super::reference::ReferenceResolutionMode;
use super::*;
use crate::repository::post_edit::{
    self, EditScope, EditedText, FediEdit, PostEdit, PostEditOutcome,
};

/// `Update`アクティビティ（`Note`/`Question`/`Article`）を処理する。
///
/// - 編集: `object.updated` がこちらの持つ版より新しければ、本文・CW・添付・アンケート・引用を
///   反映し、それまでの内容を過去の版として残す（`apply_note_edit`）。`updated` の無い
///   `Update` は、票数や後述の対応付けだけを伝えるもので、編集ではない。
/// - アンケートの票数: `updated` の有無によらず反映し、`posts.poll_update_received`をtrueにして
///   以後`Job::PollFetch`（生存監視フォールバック）の対象から外す（送信元がpush型実装と
///   分かったため）。
/// - `seiranPost.counterpartPostId`: `handle_update_seiranpost`参照。
///
/// 対応する投稿が無ければ（`Create`が届いていない・処理中）無視する。
pub(super) async fn handle_update(
    activity: serde_json::Value,
    inbox: &InboxContext,
    ap_client: &ApClient,
) -> Result<(), String> {
    let object = &activity["object"];
    if !matches!(
        object["type"].as_str(),
        Some("Note") | Some("Question") | Some("Article")
    ) {
        return Ok(());
    }
    let Some(object_id) = object["id"].as_str() else {
        return Ok(());
    };
    let Some((post_id, post_author_id, current_at_uri)) =
        crate::repository::post::id_author_at_uri_by_ap_object_id(&inbox.db_pool, object_id)
            .await
            .map_err(|e| format!("Update: 投稿検索失敗: {}", e))?
    else {
        return Ok(());
    };

    // なりすまし対策: Update の送信元（HTTP Signature 検証済みの actor）が投稿者本人か確認する
    // （`delete.rs::handle_delete`と同じパターン）。
    let actor_uri = activity["actor"].as_str().unwrap_or("");
    let sender = inbox
        .actor_repo
        .find_by_ap_uri(actor_uri)
        .await
        .map_err(|e| format!("送信元アクター検索エラー: {}", e))?;
    let Some(sender) = sender.filter(|a| a.id == post_author_id) else {
        tracing::warn!(
            "[Update] {} の送信元アクター({})が投稿の所有者と一致しないため無視します",
            object_id,
            actor_uri
        );
        return Ok(());
    };

    // 凍結中のアクターの編集は反映しない（新しい内容を持ち込めるため、新規投稿と同じ扱い）。
    if sender.suspended_at.is_none() {
        apply_note_edit(object, object_id, post_id, &sender, inbox, ap_client).await?;
    }

    if let Some(poll) = normalize_ap_poll(object) {
        crate::repository::poll::save_pushed_poll(&inbox.db_pool, post_id, &poll)
            .await
            .map_err(|e| format!("Update: poll更新失敗: {}", e))?;
        broadcast_poll_update(
            &inbox.stream_hub,
            inbox.follow_repo.as_ref(),
            &inbox.db_pool,
            post_id,
            post_author_id,
            &poll,
        )
        .await;
    }

    if current_at_uri.is_none() {
        handle_update_seiranpost(object, object_id, post_id, post_author_id, inbox).await?;
    }
    Ok(())
}

/// Note の編集を反映する。`updated` が無い・こちらの版より新しくなければ何もしない。
/// 公開範囲・返信先・宛先は編集では変えない。
async fn apply_note_edit(
    note: &serde_json::Value,
    note_id: &str,
    post_id: i64,
    author: &crate::repository::Actor,
    inbox: &InboxContext,
    ap_client: &ApClient,
) -> Result<(), String> {
    let Some(updated) = note_updated_at(note) else {
        return Ok(());
    };
    // 引用元の取得などの外部呼び出しを始める前に、古い `Update`（票数の更新は毎回同じ `updated` を
    // 載せてくる）を除く。並行する編集との前後は `apply_post_edit` が行ロックの中で改めて比べる。
    let current = post_edit::current_version_at(&inbox.db_pool, post_id)
        .await
        .map_err(|e| format!("Update: 版の確認失敗: {}", e))?;
    if current.is_none_or(|at| updated <= at) {
        return Ok(());
    }

    if let Some(seiran_post) = crate::seiran_post::SeiranPost::extract(note) {
        return apply_seiran_note_edit(note, &seiran_post, post_id, inbox).await;
    }

    let actor_uri = author.ap_uri.as_deref().unwrap_or("");
    let content = resolve_note_content(
        note,
        note_id,
        actor_uri,
        &author.domain,
        ReferenceResolutionMode::OneHopFetch,
        inbox,
        ap_client,
    )
    .await;
    let extras = build_note_extras(note, &content.body, content.seiran_post_ext.as_ref());
    let metadata = extras.content_metadata.unwrap_or_default();
    let no_facets = serde_json::json!([]);
    let outcome = post_edit::apply_post_edit(
        &inbox.db_pool,
        post_id,
        &PostEdit {
            edited_at: updated,
            text: EditedText {
                body: &content.body,
                content_html: content.content_html.as_deref(),
                emoji_map: &content.emoji_map,
                mention_facets: Some(&no_facets),
            },
            scope: EditScope::Fedi(FediEdit {
                content_warning: metadata.content_warning.as_deref(),
                poll: metadata.poll.as_ref(),
                quote_uri: content.quote_uri.as_deref(),
                quote_of_post_id: content.quote_of_post_id,
                quote_of_ap_uri: content.quote_of_ap_uri.as_deref(),
                quote_of_ref_status: content.quote_of_ref_status.map(RefStatus::as_db_str),
                attachments: &extras.attachments,
                link_cards: &extras.link_cards,
            }),
        },
    )
    .await
    .map_err(|e| format!("Update: 編集の保存失敗: {}", e))?;

    let PostEditOutcome::Applied { body_changed } = outcome else {
        return Ok(());
    };
    // 新しい本文のカードより先に知らせる（受け手は編集の知らせで編集前のカードを捨てる）。
    crate::streaming::broadcast_note_edited(
        &inbox.stream_hub,
        inbox.follow_repo.as_ref(),
        &inbox.db_pool,
        post_id,
    )
    .await;
    if body_changed && extras.link_cards.is_empty() {
        queue_link_cards_for_post(&inbox.queue, post_id, &content.body, article_url_of(note)).await;
    }
    tracing::info!("[Update] 投稿の編集を反映: {}", note_id);
    Ok(())
}

/// 他 seiran の Note の編集を反映する。`seiran_post`は`note`が持つもの。
///
/// AP の`Update`・ATP の編集を契機とした取得・編集済みの Note の初回の取り込みが、すべてここを通る。
/// どの経路が先でも、本文と過去の版は元サーバーの Note の内容で揃う。
pub(crate) async fn apply_seiran_note_edit(
    note: &serde_json::Value,
    seiran_post: &crate::seiran_post::SeiranPost,
    post_id: i64,
    inbox: &InboxContext,
) -> Result<(), String> {
    let Some(edited_at) = note_updated_at(note) else {
        return Ok(());
    };
    let outcome = post_edit::apply_post_edit(
        &inbox.db_pool,
        post_id,
        &PostEdit {
            edited_at,
            text: EditedText {
                body: &seiran_post.body,
                content_html: None,
                emoji_map: &seiran_post.emoji_map,
                // seiran の編集ではメンションは変わらない。
                mention_facets: None,
            },
            scope: EditScope::Seiran {
                history: &seiran_post.history,
            },
        },
    )
    .await
    .map_err(|e| format!("seiranPostの編集の保存失敗: {}", e))?;
    if matches!(outcome, PostEditOutcome::Applied { .. }) {
        crate::streaming::broadcast_note_edited(
            &inbox.stream_hub,
            inbox.follow_repo.as_ref(),
            &inbox.db_pool,
            post_id,
        )
        .await;
        tracing::info!("[SeiranEdit] 編集を反映: post_id={}", post_id);
    }
    Ok(())
}

/// `seiranPost.counterpartPostId`（#237）の反映とマージ再判定。まだ `at_uri` の無い、投稿者本人を
/// 確認済みの投稿について呼ぶこと。
/// `docs/protocols.md` 5節「配送側の制約（非対称、後からUpdateで補完）」参照。
async fn handle_update_seiranpost(
    object: &serde_json::Value,
    ap_object_id: &str,
    post_id: i64,
    post_author_id: i64,
    inbox: &InboxContext,
) -> Result<(), String> {
    let Some(seiran_post) = crate::seiran_post::SeiranPost::extract(object) else {
        return Ok(());
    };
    let Some(at_uri) = seiran_post.counterpart_post_id.as_deref() else {
        return Ok(());
    };

    // #237 相互一致マージ判定。直列化はadvisory lockではなく`posts`の複合UNIQUE制約
    // （`posts_mutual_claim_key`）に委ね、違反時は`retry_on_unique_violation`が
    // トランザクションの頭からやり直す（`insert_remote_with_dedup`/Jetstream
    // `save_bsky_post`と同型、`docs/protocols.md` 5節参照）。
    let merge_target = crate::unique_retry::retry_on_unique_violation(|| {
        crate::repository::post::claim_or_find_seiranpost_merge_target(
            &inbox.db_pool,
            post_id,
            post_author_id,
            ap_object_id,
            at_uri,
        )
    })
    .await
    .map_err(|e| format!("相互一致マージ判定失敗: {}", e))?;

    let Some(doomed_id) = merge_target else {
        return Ok(());
    };

    inbox
        .post_repo
        .finalize_post_merge(post_id, doomed_id, ap_object_id, at_uri)
        .await
        .map_err(|e| format!("finalize_post_merge失敗: {}", e))?;

    if let Err(e) = inbox
        .queue
        .enqueue(
            Job::PostMergeCleanup {
                survivor_post_id: post_id,
                doomed_post_id: doomed_id,
            },
            priority::LOW,
        )
        .await
    {
        tracing::error!("[Update(Note)] PostMergeCleanup enqueue失敗（続行）: {}", e);
    }

    tracing::info!(
        "[Update(Note)] seiranPostマージ成立: survivor={} doomed={}",
        post_id,
        doomed_id
    );
    Ok(())
}
