//! リモートから届いた投稿・リポスト・リアクションを保存した後の処理（通知とリアルタイム配信）。
//!
//! AP の受信（`jobs::inbound_activity_process`）と ATP の受信（`seiran-atp-repo` の Jetstream
//! 受信）で共通にする。届いたものの解析・保存と、拒否サーバー・凍結による受け取り拒否は
//! プロトコルごとに行い、ここには「保存できた後に何をするか」の規則だけを置く。規則を
//! 片方だけ直す漏れを防ぐため、両プロトコルとも必ずここを通す。

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::Value as JsonValue;
use sqlx::PgPool;

use crate::generate_snowflake_id;
use crate::repository::{
    normalize_reaction_content, DeletedReaction, FollowRepository, ListRepository, NewNotification,
    NewReaction, NotificationKind, NotificationRepository, PgDmRepository, PgFollowRepository,
    PgListRepository, PgNotificationRepository, PgPostRepository, PgReactionRepository,
    PostRepository, ReactionRepository, ReactionUpsert,
};
use crate::streaming::{
    broadcast_reaction_change, ChannelScope, ReactionBroadcastRepos, ReactorChange, StreamHub,
};

/// 働きかけた側（投稿者・リポストした人・リアクションした人）の表示用情報。
#[derive(Debug, Clone, Copy)]
pub struct RemoteActor<'a> {
    pub actor_id: i64,
    /// `"fedi"` / `"bsky"`。
    pub actor_type: &'static str,
    pub username: &'a str,
    /// Fedi のドメイン。Bsky のアクターはドメインを持たないので `None`。
    pub domain: Option<&'a str>,
    pub display_name: Option<&'a str>,
    pub avatar_url: Option<&'a str>,
}

impl RemoteActor<'_> {
    /// 通知イベントの `actor`。
    fn event_json(&self) -> JsonValue {
        serde_json::json!({
            "username": self.username,
            "domain": self.domain,
            "displayName": self.display_name,
        })
    }
}

/// 通知を1件作り、作れたときだけ宛先へストリーミングのイベントも送る。ブロック・ミュート・
/// 重複・連打抑制で通知を作らなかったときに送ると、作られていない通知がトーストとして
/// 届いてしまう（`NotificationRepository::insert`）。
async fn notify(
    pool: &PgPool,
    stream_hub: &StreamHub,
    notification: &NewNotification<'_>,
    event: &str,
    body: JsonValue,
) {
    match PgNotificationRepository::new(pool.clone())
        .insert(notification)
        .await
    {
        Ok(true) => stream_hub.publish_event(
            HashSet::from([notification.recipient_actor_id]),
            event,
            body,
        ),
        Ok(false) => {}
        Err(e) => tracing::error!("[RemoteInbound] {} 通知の INSERT に失敗: {}", event, e),
    }
}

fn new_notification_id() -> i64 {
    generate_snowflake_id(chrono::Utc::now())
}

// ─── 投稿 ───────────────────────────────────────────────────────────────

/// 新しく保存したリモート投稿。
pub struct ReceivedPost<'a> {
    pub post_id: i64,
    pub author: RemoteActor<'a>,
    /// 投稿の発生源の URI（AP の Note の id・ATP の AT URI）。
    pub source_uri: &'a str,
    pub body: &'a str,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub visibility: &'a str,
    pub reply_to_post_id: Option<i64>,
    pub quote_of_post_id: Option<i64>,
    /// 本文でメンションされたローカルユーザー（プロトコルごとに解決済みのもの）。
    pub mentioned_local_actor_ids: &'a [i64],
    /// `direct` の宛先。
    pub recipient_actor_ids: &'a [i64],
    /// 配信用の添付（`url`・`mimeType`・`width`・`height`・`thumbnailUrl`）。
    pub attachments: &'a [JsonValue],
    pub emojis: &'a JsonValue,
}

/// 新しく保存したリモート投稿について、返信先・引用元・メンション先のローカルユーザーへ
/// 通知し、タイムラインへリアルタイム配信する。
pub async fn on_post_received(pool: &PgPool, stream_hub: &StreamHub, post: &ReceivedPost<'_>) {
    notify_post_targets(pool, stream_hub, post).await;
    broadcast_post(pool, stream_hub, post).await;
}

/// 返信・引用・メンションの通知の宛先。返信先・引用元はローカルユーザーの投稿のときだけ、
/// 投稿者自身は除く。返信先の本人へのメンションは返信の通知と重なるので送らない。
#[derive(Debug, PartialEq, Eq)]
struct PostNoticeTargets {
    reply: Option<i64>,
    quote: Option<i64>,
    mentions: Vec<i64>,
}

fn post_notice_targets(
    author_id: i64,
    reply_parent_local_author: Option<i64>,
    quoted_local_author: Option<i64>,
    mentioned_local_actor_ids: &[i64],
) -> PostNoticeTargets {
    let reply = reply_parent_local_author.filter(|id| *id != author_id);
    let quote = quoted_local_author.filter(|id| *id != author_id);
    let mut seen: HashSet<i64> = HashSet::from([author_id]);
    seen.extend(reply);
    let mentions = mentioned_local_actor_ids
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .collect();
    PostNoticeTargets {
        reply,
        quote,
        mentions,
    }
}

async fn local_author_of(pool: &PgPool, post_id: Option<i64>) -> Option<i64> {
    match crate::repository::post::local_author_id(pool, post_id?).await {
        Ok(author) => author,
        Err(e) => {
            tracing::error!(
                "[RemoteInbound] 投稿者の取得に失敗 (post_id={:?}): {}",
                post_id,
                e
            );
            None
        }
    }
}

/// 返信・引用・メンションの通知だけを作る。同じ投稿の同じ宛先への同じ種別の通知が既にあれば
/// 何も起きないので、保存済みの投稿に重ねて呼んでよい。
pub async fn notify_post_targets(pool: &PgPool, stream_hub: &StreamHub, post: &ReceivedPost<'_>) {
    let targets = post_notice_targets(
        post.author.actor_id,
        local_author_of(pool, post.reply_to_post_id).await,
        local_author_of(pool, post.quote_of_post_id).await,
        post.mentioned_local_actor_ids,
    );
    // `source_uri` は通知全体で一意（部分ユニークインデックス）なので、1投稿に宛先が1人の
    // 引用通知にだけ渡す。返信・メンションにも渡すと、同じ投稿が引用でもあるときや
    // メンションが複数あるときに2件目以降が作られない。
    let notices = targets
        .reply
        .map(|id| (id, NotificationKind::Reply, "reply", None))
        .into_iter()
        .chain(
            targets
                .quote
                .map(|id| (id, NotificationKind::Quote, "quote", Some(post.source_uri))),
        )
        .chain(
            targets
                .mentions
                .into_iter()
                .map(|id| (id, NotificationKind::Mention, "mention", None)),
        );
    for (recipient, kind, event, source_uri) in notices {
        notify(
            pool,
            stream_hub,
            &NewNotification {
                notifier_actor_id: Some(post.author.actor_id),
                note_id: Some(post.post_id),
                source_uri,
                ..NewNotification::new(new_notification_id(), recipient, kind)
            },
            event,
            serde_json::json!({
                "postId": post.post_id.to_string(),
                "actor": post.author.event_json(),
            }),
        )
        .await;
    }
}

/// 可視性に応じてリアルタイム配信する。`direct` は宛先だけ（フォロワーに本文を漏らさない）、
/// それ以外はタイムライン系チャンネル（home/hybrid/userList/hashtag。リモート投稿なので
/// local には載らない）の購読者へ流す。
async fn broadcast_post(pool: &PgPool, stream_hub: &StreamHub, post: &ReceivedPost<'_>) {
    let author = &post.author;
    let note_json = serde_json::json!({
        "id": post.post_id.to_string(),
        "text": post.body,
        "createdAt": post.created_at.to_rfc3339(),
        "user": {
            "id": author.actor_id,
            "username": author.username,
            "domain": author.domain,
            "displayName": author.display_name,
            "actorType": author.actor_type,
            "avatarUrl": author.avatar_url,
        },
        "attachments": post.attachments,
        "emojis": post.emojis,
        "replyId": post.reply_to_post_id.map(|id| id.to_string()),
    });
    if post.visibility == "direct" {
        let recipients: HashSet<i64> = post.recipient_actor_ids.iter().copied().collect();
        if !recipients.is_empty() {
            let mut note_json = note_json;
            note_json["visibility"] = serde_json::json!("direct");
            stream_hub.publish_note(recipients, &note_json);
        }
        return;
    }
    // リプライなら、リプライ先の投稿者もフォロー中（または本人）のフォロワーだけに絞る
    // （`post_reply_target_followed`。REST のホームタイムラインと同じ判定）。
    let mut home_recipients: HashSet<i64> = PgFollowRepository::new(pool.clone())
        .find_home_recipient_ids(author.actor_id, post.reply_to_post_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    home_recipients.insert(author.actor_id);
    let list_ids: HashSet<i64> = PgListRepository::new(pool.clone())
        .list_ids_containing_actor(author.actor_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    let hashtags: HashSet<String> = crate::hashtag::extract_hashtags(post.body)
        .into_iter()
        .collect();
    let scope = ChannelScope {
        is_local: false,
        visibility: post.visibility.to_string(),
        home_recipients: Arc::new(home_recipients),
        list_ids: Arc::new(list_ids),
        hashtags: Arc::new(hashtags),
        kept_off_public_feeds: crate::repository::denied_host::actor_is_kept_off_public_feeds(
            pool,
            author.actor_id,
        )
        .await
        .unwrap_or(false),
        author_actor_id: author.actor_id,
        is_repost: false,
        repost_of_actor_id: None,
    };
    stream_hub.publish_channel_note(scope, note_json);
}

// ─── リポスト ───────────────────────────────────────────────────────────

/// 新しく保存したリモートのリポスト。
pub struct ReceivedRepost<'a> {
    /// リポスト自身の投稿行。
    pub post_id: i64,
    pub reposter: RemoteActor<'a>,
    /// リポスト対象（未解決なら `None`）。
    pub repost_of_post_id: Option<i64>,
    /// リポストの発生源の URI（AP の Announce の id・ATP の AT URI）。
    pub source_uri: &'a str,
}

/// 新しく保存したリモートのリポストについて、対象がローカルユーザーの投稿ならその投稿者へ
/// 通知する（自分の投稿のリポストは除く）。対象が未解決ならローカル投稿か判定できないので
/// 通知しない。
pub async fn on_repost_received(
    pool: &PgPool,
    stream_hub: &StreamHub,
    repost: &ReceivedRepost<'_>,
) {
    let Some(target_id) = repost.repost_of_post_id else {
        return;
    };
    let Some(target_author) = local_author_of(pool, Some(target_id))
        .await
        .filter(|id| *id != repost.reposter.actor_id)
    else {
        return;
    };
    notify(
        pool,
        stream_hub,
        &NewNotification {
            notifier_actor_id: Some(repost.reposter.actor_id),
            note_id: Some(repost.post_id),
            source_uri: Some(repost.source_uri),
            repost_of_post_id: Some(target_id),
            ..NewNotification::new(
                new_notification_id(),
                target_author,
                NotificationKind::Repost,
            )
        },
        "repost",
        serde_json::json!({
            "postId": repost.post_id.to_string(),
            "actor": repost.reposter.event_json(),
        }),
    )
    .await;
}

// ─── リアクション ───────────────────────────────────────────────────────

/// 受け取ったリモートのリアクション（いいね・絵文字リアクション）。
pub struct ReceivedReaction<'a> {
    pub post_id: i64,
    pub post_author_id: i64,
    pub reactor: RemoteActor<'a>,
    /// `"like"` / `"emoji"`。
    pub reaction_type: &'a str,
    /// Unicode 絵文字か `:shortcode@host:`（異体字セレクタは保存時に除く）。
    pub content: &'a str,
    pub emoji_url: Option<&'a str>,
    pub ap_activity_id: Option<&'a str>,
    pub at_uri: Option<&'a str>,
    /// 通知の重複排除用の `reactions.id`。こちらから ATP へ書き込んだいいねが Jetstream で
    /// 戻ってきたとき、ローカルで作った通知と同じ値になり二重に通知されない。
    pub dedupe_reaction_id: Option<i64>,
}

/// リアクションを保存する（通知・配信はしない）。
pub async fn store_reaction(
    pool: &PgPool,
    reaction: &ReceivedReaction<'_>,
) -> Result<ReactionUpsert, sqlx::Error> {
    let content = normalize_reaction_content(reaction.content);
    let saved = PgReactionRepository::new(pool.clone())
        .upsert(&NewReaction {
            id: generate_snowflake_id(chrono::Utc::now()),
            post_id: reaction.post_id,
            actor_id: reaction.reactor.actor_id,
            reaction_type: reaction.reaction_type,
            content: content.as_ref(),
            ap_activity_id: reaction.ap_activity_id,
            at_uri: reaction.at_uri,
            emoji_url: reaction.emoji_url,
        })
        .await?;
    tracing::info!(
        "[RemoteInbound] post {} に {} を記録 (actor_id={})",
        reaction.post_id,
        content,
        reaction.reactor.actor_id
    );
    Ok(saved)
}

/// リアクションを保存し、投稿者へ通知し（自分の投稿へのリアクションは除く）、表示中の
/// 画面へリアクション数の変化を配信する。
pub async fn save_received_reaction(
    pool: &PgPool,
    stream_hub: &StreamHub,
    reaction: &ReceivedReaction<'_>,
) -> Result<(), sqlx::Error> {
    let content = normalize_reaction_content(reaction.content);
    let content = content.as_ref();
    let saved = store_reaction(pool, reaction).await?;

    if reaction.post_author_id != reaction.reactor.actor_id {
        notify(
            pool,
            stream_hub,
            &NewNotification {
                notifier_actor_id: Some(reaction.reactor.actor_id),
                note_id: Some(reaction.post_id),
                reaction: Some(content),
                reaction_emoji_url: reaction.emoji_url,
                source_uri: reaction.ap_activity_id.or(reaction.at_uri),
                reaction_id: reaction.dedupe_reaction_id,
                ..NewNotification::new(
                    new_notification_id(),
                    reaction.post_author_id,
                    NotificationKind::Reaction,
                )
            },
            "reaction",
            serde_json::json!({
                "postId": reaction.post_id.to_string(),
                "emoji": content,
                "emojiUrl": reaction.emoji_url,
                "actor": reaction.reactor.event_json(),
            }),
        )
        .await;
    }

    broadcast_reaction(
        pool,
        stream_hub,
        reaction.post_id,
        reaction.post_author_id,
        ReactorChange {
            actor_id: reaction.reactor.actor_id,
            emoji: Some(content),
            previous_emoji: saved.previous.as_ref().map(|p| p.content.as_str()),
        },
    )
    .await;
    Ok(())
}

/// 取り消されたリモートのリアクション（削除済みの行）について、リアクション数の変化を配信する。
pub async fn on_reaction_removed(pool: &PgPool, stream_hub: &StreamHub, deleted: &DeletedReaction) {
    let post_author_id = match PgPostRepository::new(pool.clone())
        .find_by_id(deleted.post_id)
        .await
    {
        Ok(Some(post)) => post.actor_id,
        Ok(None) => return,
        Err(e) => {
            tracing::error!("[RemoteInbound] リアクション対象の投稿の取得に失敗: {}", e);
            return;
        }
    };
    broadcast_reaction(
        pool,
        stream_hub,
        deleted.post_id,
        post_author_id,
        ReactorChange {
            actor_id: deleted.actor_id,
            emoji: None,
            previous_emoji: Some(&deleted.content),
        },
    )
    .await;
}

async fn broadcast_reaction(
    pool: &PgPool,
    stream_hub: &StreamHub,
    post_id: i64,
    post_author_id: i64,
    reactor: ReactorChange<'_>,
) {
    let is_direct = crate::repository::post::is_direct(pool, post_id)
        .await
        .unwrap_or(false);
    let follows = PgFollowRepository::new(pool.clone());
    let dm = PgDmRepository::new(pool.clone());
    let reactions = PgReactionRepository::new(pool.clone());
    broadcast_reaction_change(
        stream_hub,
        ReactionBroadcastRepos {
            follows: &follows,
            dm: &dm,
            reactions: &reactions,
        },
        post_id,
        post_author_id,
        is_direct,
        reactor,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_targets_exclude_author_and_reply_parent_from_mentions() {
        let targets = post_notice_targets(1, Some(2), Some(3), &[1, 2, 3, 4, 4]);
        assert_eq!(
            targets,
            PostNoticeTargets {
                reply: Some(2),
                quote: Some(3),
                mentions: vec![3, 4],
            }
        );
    }

    #[test]
    fn notice_targets_skip_self_reply_and_self_quote() {
        let targets = post_notice_targets(1, Some(1), Some(1), &[]);
        assert_eq!(
            targets,
            PostNoticeTargets {
                reply: None,
                quote: None,
                mentions: vec![],
            }
        );
    }
}
