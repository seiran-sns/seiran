use super::note_input::extract_mentioned_local_usernames;
use super::note_save::{save_ap_note_core, SaveApNoteOutcome};
use super::reference::ReferenceResolutionMode;
use super::*;

impl RemoteActorInfo {
    /// 通知・リアルタイム配信（`crate::remote_inbound`）に渡す表示用情報。
    pub(super) fn as_remote_actor(&self) -> crate::remote_inbound::RemoteActor<'_> {
        crate::remote_inbound::RemoteActor {
            actor_id: self.actor_id,
            actor_type: "fedi",
            username: &self.username,
            domain: Some(&self.domain),
            display_name: Some(&self.display_name),
            avatar_url: self.avatar_url.as_deref(),
        }
    }
}

// Create(Note) を受け取り posts テーブルに保存する。DB保存の中核処理は`save_ap_note_core`
// （参照解決経由の`save_fetched_remote_note`と共通）に委譲し、保存後の通知・WebSocket配信は
// ATP の受信と共通の`crate::remote_inbound::on_post_received`に任せる。ここではAP固有の
// メンション先の解決だけを行う。
pub(super) async fn handle_create_note(
    activity: serde_json::Value,
    inbox: &InboxContext,
    ap_client: &ApClient,
) -> Result<(), String> {
    let note = &activity["object"];
    let actor_uri = activity["actor"]
        .as_str()
        .ok_or("Create: actor がありません")?;

    let outcome = save_ap_note_core(
        note,
        actor_uri,
        inbox,
        ap_client,
        ReferenceResolutionMode::OneHopFetch,
    )
    .await?;

    let saved = match outcome {
        SaveApNoteOutcome::AlreadyExists { .. } => return Ok(()),
        SaveApNoteOutcome::Inserted(saved) => saved,
    };

    // メンション通知の宛先: `tag[]` の `Mention` がローカルユーザーの AP actor URI
    // （`https://{local_domain}/users/{username}`）を指すもの。ローカルユーザーの `ap_uri` は
    // 動的組み立てのため、DM宛先解決と同じ `extract_local_username` でホスト名まで検証して
    // から解決する（他インスタンスの同名ユーザーを誤って拾わないため。
    // `extract_mentioned_local_usernames` のテスト参照）。
    let mut mentioned_local_actor_ids: Vec<i64> = Vec::new();
    for local_username in extract_mentioned_local_usernames(&saved.tags, &inbox.local_domain) {
        if let Ok(Some(actor)) = inbox
            .actor_repo
            .find_by_username_domain(local_username, &inbox.local_domain)
            .await
        {
            if actor.actor_type == "local" {
                mentioned_local_actor_ids.push(actor.id);
            }
        }
    }

    crate::remote_inbound::on_post_received(
        &inbox.db_pool,
        &inbox.stream_hub,
        &crate::remote_inbound::ReceivedPost {
            post_id: saved.post_id,
            author: saved.remote.as_remote_actor(),
            source_uri: &saved.note_id,
            body: &saved.body,
            created_at: saved.created_at,
            visibility: saved.visibility,
            reply_to_post_id: saved.reply_to_post_id,
            quote_of_post_id: saved.quote_of_post_id,
            mentioned_local_actor_ids: &mentioned_local_actor_ids,
            recipient_actor_ids: &saved.recipient_actor_ids,
            attachments: &[],
            emojis: &saved.emoji_map,
        },
    )
    .await;

    let dup_info = saved
        .parent_original_post_id
        .map_or(String::new(), |id| format!(" (parent_original={})", id));
    tracing::info!(
        "[Create/Note] {} から投稿を受信・保存: {}{}",
        actor_uri,
        saved.note_id,
        dup_info
    );
    Ok(())
}
