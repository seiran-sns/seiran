//! Bsky から届いた投稿・いいね・リポストの受け取り（受け取り可否の判定・保存・通知）。
//!
//! 届く経路は2つあり、どちらもここを通す。
//! - Jetstream（`seiran-atp-repo::firehose`）: ローカルからフォローされているかリストに入って
//!   いる相手のもの。
//! - AppView の通知一覧（`Job::BskyNotificationProcess`）: 誰からであれ、ローカルユーザーへ
//!   向けられたもの。
//!
//! 同じものが両方から届くので、どちらが先でも保存と通知は1回になる。

use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::Value as JsonValue;
use sqlx::PgPool;

use crate::atp::ingest::{
    denied_interaction, parse_post_record, prepare_bsky_post, save_bsky_post, BskyIngestOutcome,
    BskyPostAuthor, GateFetch, IncomingBskyPost, IngestMode,
};
use crate::atp::{
    fetch_bsky_profile, fetch_single_bsky_post, upsert_bsky_post, upsert_bsky_post_deferring_gates,
    BskyPost,
};
use crate::generate_snowflake_id;
use crate::remote_inbound::{self, ReceivedPost, ReceivedReaction, ReceivedRepost, RemoteActor};
use crate::repository::{
    bsky_ingest::{self, SenderRow},
    denied_host as denied_host_repo, parse_reaction_shortcode_and_host, ActorRepository,
    EmojiRepository, PgActorRepository, PgEmojiRepository, PgPostRepository, PostRepository,
};
use crate::streaming::StreamHub;
use crate::traits::JobQueue;

/// 受け取りの処理が使う共有資源。
#[derive(Clone, Copy)]
pub struct InboundDeps<'a> {
    pub pool: &'a PgPool,
    pub job_queue: &'a Arc<dyn JobQueue>,
    pub http: &'a reqwest::Client,
    pub stream_hub: &'a StreamHub,
}

/// 保存したことを知らせるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Announce {
    /// 通知を作り、画面へリアルタイム配信する。
    Yes,
    /// 保存だけする（DID 転入者が転入前に Bluesky で受け取っていたもの）。
    Silent,
}

/// 受け取りの結果（取り込んだ件数をログで追うため）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    /// 新しく保存した。
    Saved,
    /// 別の経路で保存済みだった（投稿は、通知が無ければ作っている）。
    Known,
    /// 受け取らなかった。
    Ignored(&'static str),
}

/// 他の投稿を対象（`subject`）とするレコード（`app.bsky.feed.repost`・`like`）。
#[derive(Clone, Copy)]
pub struct InboundSubjectRecord<'a> {
    /// レコードの作成者（リポスト・いいねした側）の DID。
    pub did: &'a str,
    /// このレコード自身の AT URI。
    pub at_uri: &'a str,
    /// 対象投稿の AT URI。
    pub subject_uri: &'a str,
}

/// `subject.uri`（リポスト・いいねの対象投稿）を取り出す。
pub fn subject_uri_of(record: &JsonValue) -> Option<String> {
    record
        .get("subject")
        .and_then(|subject| subject.get("uri"))
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

/// レコードの `createdAt`（無い・読めないときは現在時刻）。
pub fn created_at_of(record: &JsonValue) -> DateTime<Utc> {
    record
        .get("createdAt")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
        .unwrap_or_else(Utc::now)
}

/// Bsky アクターの表示用情報（通知・リアルタイム配信用）。Bsky のアクターはドメインを持たない。
fn bsky_remote_actor<'a>(
    actor_id: i64,
    username: &'a str,
    display_name: Option<&'a str>,
    avatar_url: Option<&'a str>,
) -> RemoteActor<'a> {
    RemoteActor {
        actor_id,
        actor_type: "bsky",
        username,
        domain: None,
        display_name,
        avatar_url,
    }
}

// ─── 投稿（app.bsky.feed.post）──────────────────────────────────────────

/// 本文のメンション facet が指すローカルユーザー。
async fn mentioned_local_actor_ids(pool: &PgPool, mention_facets: &JsonValue) -> Vec<i64> {
    let JsonValue::Array(spans) = mention_facets else {
        return Vec::new();
    };
    let actor_repo = PgActorRepository::new(pool.clone());
    let mut ids = Vec::new();
    for did in spans
        .iter()
        .filter_map(|span| span.get("did").and_then(|v| v.as_str()))
    {
        if let Ok(Some(actor)) = actor_repo.find_by_did(did).await {
            if actor.actor_type == "local" {
                ids.push(actor.id);
            }
        }
    }
    ids
}

/// 保存した投稿をどこまで知らせるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostAnnouncement {
    /// 返信・引用・メンションの通知と、タイムラインへの配信。
    NotifyAndBroadcast,
    /// 通知だけ。
    NotifyOnly,
}

/// 保存した投稿について、AP の受信と共通の後処理（`crate::remote_inbound`）を行う。
pub async fn announce_post(
    pool: &PgPool,
    stream_hub: &StreamHub,
    post: &IncomingBskyPost,
    post_id: i64,
    announcement: PostAnnouncement,
) {
    let mentioned = mentioned_local_actor_ids(pool, &post.mention_facets).await;
    let attachments: Vec<JsonValue> = post
        .attachments
        .iter()
        .map(|(att, _)| {
            serde_json::json!({
                "url": att.url,
                "mimeType": att.mime_type,
                "width": att.width,
                "height": att.height,
                "thumbnailUrl": att.thumbnail_url,
            })
        })
        .collect();
    let received = ReceivedPost {
        post_id,
        author: bsky_remote_actor(
            post.actor_id,
            &post.username,
            post.display_name.as_deref(),
            post.avatar_url.as_deref(),
        ),
        source_uri: &post.at_uri,
        body: &post.text,
        created_at: post.created_at,
        visibility: "public",
        reply_to_post_id: post.reply_to_post_id,
        quote_of_post_id: post.quote_of_post_id,
        mentioned_local_actor_ids: &mentioned,
        recipient_actor_ids: &[],
        attachments: &attachments,
        emojis: &post.emoji_map,
    };
    match announcement {
        PostAnnouncement::NotifyAndBroadcast => {
            remote_inbound::on_post_received(pool, stream_hub, &received).await
        }
        PostAnnouncement::NotifyOnly => {
            remote_inbound::notify_post_targets(pool, stream_hub, &received).await
        }
    }
}

/// AppView の通知一覧で届いた投稿。
pub struct NotifiedPost<'a> {
    pub did: &'a str,
    pub at_uri: &'a str,
    pub cid: &'a str,
    pub record: &'a JsonValue,
}

/// これより古い投稿は、新しく保存してもタイムラインへ配信しない（初回の遡りで取り込んだ
/// 過去の投稿が、開いている画面に新着として流れ込むため）。
const BROADCAST_MAX_AGE: chrono::Duration = chrono::Duration::hours(1);

/// ローカルユーザーへの返信・引用・メンションを受け取る。投稿者がフォローされているかは問わない。
///
/// 保存済みでも（検索で先に取り込んだ、Jetstream と同着した等）通知がまだ無ければ作る。
/// 通知は投稿・宛先・種別ごとに1件しか作られない（`NotificationRepository::insert`）。
pub async fn receive_notified_post(
    deps: InboundDeps<'_>,
    post: &NotifiedPost<'_>,
    announce: Announce,
) -> Result<Received, String> {
    let Some(parsed) = parse_post_record(post.did, post.record, post.cid.to_string()) else {
        return Ok(Received::Ignored("読めないレコード"));
    };
    let Some(author) = admit_sender(deps, post.did).await? else {
        return Ok(Received::Ignored("凍結済みか拒否サーバーの相手"));
    };
    let stored = bsky_ingest::stored_post_state(deps.pool, post.at_uri)
        .await
        .map_err(|e| format!("保存済み投稿の検索失敗: {}", e))?;
    // ローカルユーザーの投稿は、作成時に通知まで済んでいる。削除した投稿は通知しない。
    if stored.is_some_and(|s| s.deleted || author.is_local) {
        return Ok(if author.is_local {
            Received::Known
        } else {
            Received::Ignored("削除済み")
        });
    }

    for uri in parsed.reply_parent_uri.iter().chain(&parsed.quote_uri) {
        if let Err(e) = fetch_missing_thread(deps, uri).await {
            // 参照先が無くても投稿自体は保存できる（Jetstream で親が未取得のときと同じ）。
            tracing::warn!("[BskyInbound] 参照先の取得に失敗: {}: {}", uri, e);
        }
    }

    let Some(incoming) = prepare_bsky_post(
        deps.pool,
        post.did,
        post.at_uri,
        parsed,
        BskyPostAuthor {
            actor_id: author.id,
            username: author.username,
            display_name: author.display_name,
            avatar_url: author.avatar_url,
        },
        IngestMode::Received,
    )
    .await
    else {
        return Ok(Received::Ignored("拒否サーバーからの働きかけ"));
    };
    let outcome = save_bsky_post(
        deps.pool,
        deps.job_queue,
        deps.http,
        &incoming,
        &GateFetch::Inline,
    )
    .await
    .map_err(|e| format!("投稿の保存失敗: {}", e))?;
    let received = match outcome {
        BskyIngestOutcome::Inserted { .. } => Received::Saved,
        BskyIngestOutcome::Merged { .. } | BskyIngestOutcome::Duplicate { .. } => Received::Known,
    };
    if announce == Announce::Silent {
        return Ok(received);
    }
    let is_new =
        received == Received::Saved && Utc::now() - incoming.created_at < BROADCAST_MAX_AGE;
    let announcement = if is_new {
        PostAnnouncement::NotifyAndBroadcast
    } else {
        PostAnnouncement::NotifyOnly
    };
    announce_post(
        deps.pool,
        deps.stream_hub,
        &incoming,
        outcome.post_id(),
        announcement,
    )
    .await;
    Ok(received)
}

/// 未取得の参照先を遡る上限。Bluesky は返信の5つ上の投稿者にまで通知するので、それより深ければ
/// ローカルユーザーの投稿までつながる。
const MAX_THREAD_FETCH: usize = 10;

/// `at_uri` が未取得なら AppView から取り、取得済みの投稿に行き当たるまで返信先を遡って保存する。
/// 拒否サーバー・凍結済みの相手の投稿に当たったら、そこで打ち切る（受信を契機に取りに行くのは、
/// 向こうから届いたのと同じ扱いになるため）。
async fn fetch_missing_thread(deps: InboundDeps<'_>, at_uri: &str) -> Result<(), String> {
    let mut missing: Vec<(i64, BskyPost)> = Vec::new();
    let mut next = Some(at_uri.to_string());
    while let Some(uri) = next.take() {
        let stored = bsky_ingest::post_exists_by_at_uri(deps.pool, &uri)
            .await
            .map_err(|e| e.to_string())?;
        if stored || missing.len() >= MAX_THREAD_FETCH {
            break;
        }
        let Some(post) = fetch_single_bsky_post(deps.http, &uri).await? else {
            break;
        };
        let Some(author) = admit_sender(deps, &post.author_did).await? else {
            break;
        };
        next = parse_post_record(&post.author_did, &post.record, post.cid.clone())
            .and_then(|parsed| parsed.reply_parent_uri);
        missing.push((author.id, post));
    }
    // 返信先が先に保存されていないと、返信としてつながらない。
    for (author_id, post) in missing.iter().rev() {
        upsert_bsky_post_deferring_gates(deps.pool, deps.job_queue, deps.http, *author_id, post)
            .await?;
    }
    Ok(())
}

// ─── リポスト（app.bsky.feed.repost）────────────────────────────────────

/// Jetstream で届いたリポストをタイムライン投稿として保存する（Fediverse の `Announce` 受信と
/// 対称の処理）。リポスト対象が未保存なら AppView から取得する。対象がローカル投稿なら通知も作る。
///
/// 取り込むのは投稿と同じく、ローカルからフォローされているかリストに入っている、凍結されて
/// いない相手のリポストだけ。これを `wantedDids` 任せにすると、絞り込みが効いていない接続では、
/// 見知らぬ相手のリポストとその対象投稿（AppView から取得）まで保存してしまう。
pub async fn receive_repost(
    deps: InboundDeps<'_>,
    record: &InboundSubjectRecord<'_>,
    created_at: DateTime<Utc>,
) -> Result<Received, String> {
    let pool = deps.pool;
    let Some(row) = bsky_ingest::saveable_author(pool, record.did)
        .await
        .map_err(|e| format!("リポストした人の検索失敗: {}", e))?
    else {
        return Ok(Received::Ignored("取り込み対象でない相手"));
    };
    if denied_and_not_followed(pool, row.id, record.did).await {
        tracing::debug!(
            "[BskyInbound] 拒否サーバーのリポストを破棄 (did={})",
            record.did
        );
        return Ok(Received::Ignored("拒否サーバーの相手"));
    }
    let Some(target_id) = resolve_repost_target(deps, record.subject_uri).await? else {
        return Ok(Received::Ignored("対象の投稿を受け取れない"));
    };
    let reposter = bsky_remote_actor(
        row.id,
        &row.username,
        row.display_name.as_deref(),
        row.avatar_url.as_deref(),
    );
    store_repost(deps, record, reposter, target_id, created_at, Announce::Yes).await
}

/// AppView の通知一覧で届いた、ローカルユーザーの投稿のリポストを受け取る。リポストした人が
/// フォローされているかは問わない。対象の投稿がこちらに無ければ捨てる。
pub async fn receive_notified_repost(
    deps: InboundDeps<'_>,
    record: &InboundSubjectRecord<'_>,
    created_at: DateTime<Utc>,
    announce: Announce,
) -> Result<Received, String> {
    let Some(target_id) = find_local_target(deps.pool, record.subject_uri).await? else {
        return Ok(Received::Ignored("対象の投稿がこちらに無い"));
    };
    let Some(actor) = admit_sender(deps, record.did).await? else {
        return Ok(Received::Ignored("凍結済みか拒否サーバーの相手"));
    };
    let reposter = bsky_remote_actor(
        actor.id,
        &actor.username,
        actor.display_name.as_deref(),
        actor.avatar_url.as_deref(),
    );
    store_repost(deps, record, reposter, target_id, created_at, announce).await
}

/// リポスト対象の post_id。受け取らないもの（拒否サーバーの投稿・見つからない投稿）は `None`。
async fn resolve_repost_target(
    deps: InboundDeps<'_>,
    subject_uri: &str,
) -> Result<Option<i64>, String> {
    let pool = deps.pool;
    if let Some(id) = PgPostRepository::new(pool.clone())
        .find_id_by_at_uri(subject_uri)
        .await
        .map_err(|e| format!("リポスト対象の検索失敗: {}", e))?
    {
        if repost_target_is_denied(pool, id).await {
            tracing::debug!(
                "[BskyInbound] 拒否サーバーのポストのリポストを破棄: {}",
                subject_uri
            );
            return Ok(None);
        }
        return Ok(Some(id));
    }
    let Some(post) = fetch_single_bsky_post(deps.http, subject_uri)
        .await
        .map_err(|e| format!("リポスト対象の取得失敗: {}", e))?
    else {
        tracing::warn!(
            "[BskyInbound] リポスト対象を取得できません（存在しない/削除済み）: {}",
            subject_uri
        );
        return Ok(None);
    };
    let author_id =
        resolve_or_upsert_bsky_actor(pool, deps.job_queue, deps.http, &post.author_did).await?;
    if denied_and_not_followed(pool, author_id, &post.author_did).await {
        tracing::debug!(
            "[BskyInbound] 拒否サーバーのポストのリポストを破棄: {}",
            subject_uri
        );
        return Ok(None);
    }
    upsert_bsky_post(pool, deps.job_queue, deps.http, author_id, &post)
        .await
        .map(Some)
        .map_err(|e| format!("リポスト対象の保存失敗: {}", e))
}

async fn store_repost(
    deps: InboundDeps<'_>,
    record: &InboundSubjectRecord<'_>,
    reposter: RemoteActor<'_>,
    target_id: i64,
    created_at: DateTime<Utc>,
    announce: Announce,
) -> Result<Received, String> {
    let post_repo = PgPostRepository::new(deps.pool.clone());
    // 同じ人による同じ投稿のリポストは1件（再接続時の再送・2つの経路の重複）。
    let known = post_repo
        .find_repost_undo_info(reposter.actor_id, target_id)
        .await
        .map_err(|e| format!("既存リポストの検索失敗: {}", e))?
        .is_some()
        || bsky_ingest::post_exists_by_at_uri(deps.pool, record.at_uri)
            .await
            .map_err(|e| format!("既存リポストの検索失敗: {}", e))?;
    if known {
        return Ok(Received::Known);
    }
    let post_id = generate_snowflake_id(created_at);
    post_repo
        .insert_repost_bsky(
            post_id,
            reposter.actor_id,
            record.at_uri,
            target_id,
            created_at,
        )
        .await
        .map_err(|e| format!("リポストの保存失敗: {}", e))?;
    if announce == Announce::Yes {
        remote_inbound::on_repost_received(
            deps.pool,
            deps.stream_hub,
            &ReceivedRepost {
                post_id,
                reposter,
                repost_of_post_id: Some(target_id),
                source_uri: record.at_uri,
            },
        )
        .await;
    }
    tracing::info!(
        "[BskyInbound] リポスト保存完了: id={}, actor_id={}, repost_of={}",
        post_id,
        reposter.actor_id,
        target_id
    );
    Ok(Received::Saved)
}

// ─── いいね（app.bsky.feed.like）────────────────────────────────────────

/// いいねのレコードに載る、seiran 独自の値。
#[derive(Debug, Clone, Default)]
pub struct LikeExtras {
    /// 絵文字リアクション（`emoji`）。無ければ通常のいいね。
    pub emoji: Option<String>,
    /// こちらのユーザーが付けたリアクションの `reactions.id`（`seiranReactionId`、
    /// `encode_bsky_feed_like`）。自分がコミットしたいいねが戻ってきたとき、ローカルで作った
    /// 通知と同じ `reaction_id` を持たせることで、`notifications.reaction_id` の UNIQUE 制約により
    /// 二重に通知されない（`docs/protocols.md` 8節）。
    pub seiran_reaction_id: Option<i64>,
}

impl LikeExtras {
    pub fn from_record(record: &JsonValue) -> Self {
        Self {
            emoji: record
                .get("emoji")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            seiran_reaction_id: record.get("seiranReactionId").and_then(|v| v.as_i64()),
        }
    }
}

/// いいねを受け取る。対象の投稿がこちらに無ければ捨てる。
pub async fn receive_like(
    deps: InboundDeps<'_>,
    record: &InboundSubjectRecord<'_>,
    extras: &LikeExtras,
    announce: Announce,
) -> Result<Received, String> {
    let pool = deps.pool;
    let Some((post_id, post_author_id)) = PgPostRepository::new(pool.clone())
        .find_id_and_actor_by_at_uri(record.subject_uri)
        .await
        .map_err(|e| format!("いいね対象の検索失敗: {}", e))?
    else {
        return Ok(Received::Ignored("対象の投稿がこちらに無い"));
    };

    let actor_id =
        resolve_or_upsert_bsky_actor(pool, deps.job_queue, deps.http, record.did).await?;
    if is_actor_suspended(pool, actor_id).await {
        tracing::info!(
            "[BskyInbound] 凍結済みアクター (did={}) のいいねを破棄",
            record.did
        );
        return Ok(Received::Ignored("凍結済みの相手"));
    }
    if denied_interaction(pool, actor_id, record.did, &[post_id], &[]).await {
        tracing::debug!(
            "[BskyInbound] 拒否サーバーのいいねを破棄 (did={})",
            record.did
        );
        return Ok(Received::Ignored("拒否サーバーの相手"));
    }

    let Some(liker) = PgActorRepository::new(pool.clone())
        .find_by_id(actor_id)
        .await
        .map_err(|e| format!("いいねした人の取得失敗: {}", e))?
    else {
        return Ok(Received::Ignored("アクターが無い"));
    };

    // ATP は「1投稿1いいね」が前提（Like レコード自体が unique）なので content は
    // 常に絵文字1個。emoji フィールドが無ければ いいね（`HEART_REACTION`）として扱う。
    let content = extras
        .emoji
        .as_deref()
        .unwrap_or(crate::repository::HEART_REACTION);

    // カスタム絵文字（`:shortcode:`）の画像 URL を解決する。ローカルユーザーが付けたカスタム
    // 絵文字リアクションが戻ってきたとき、`None` で保存すると `create_reaction` が設定した
    // 正しい URL を消してしまう。
    let emoji_url = match parse_reaction_shortcode_and_host(content) {
        Some((shortcode, _)) => PgEmojiRepository::new(pool.clone())
            .find_url_by_shortcode(shortcode)
            .await
            .unwrap_or_else(|e| {
                tracing::error!("[BskyInbound] 絵文字URL解決失敗: {}", e);
                None
            }),
        None => None,
    };

    let reaction = ReceivedReaction {
        post_id,
        post_author_id,
        // こちらのユーザーが ATP へ書き込んだいいねが戻ってきたときは、liker はローカルの
        // アクターなのでドメインを持つ。
        reactor: RemoteActor {
            domain: Some(liker.domain.as_str()).filter(|d| !d.is_empty()),
            ..bsky_remote_actor(
                actor_id,
                &liker.username,
                liker.display_name.as_deref(),
                None,
            )
        },
        reaction_type: "like",
        content,
        emoji_url: emoji_url.as_deref(),
        ap_activity_id: None,
        at_uri: Some(record.at_uri),
        dedupe_reaction_id: extras.seiran_reaction_id,
    };
    match announce {
        Announce::Yes => {
            remote_inbound::save_received_reaction(pool, deps.stream_hub, &reaction).await
        }
        Announce::Silent => remote_inbound::store_reaction(pool, &reaction)
            .await
            .map(|_| ()),
    }
    .map_err(|e| format!("リアクションの保存失敗: {}", e))?;
    Ok(Received::Saved)
}

/// AppView の通知一覧で届いた、ローカルユーザーの投稿へのいいねを受け取る。Jetstream が保存済みの
/// ものと、ローカルユーザーのリアクション（付けた時点で通知まで済んでいる）は何もしない。
pub async fn receive_notified_like(
    deps: InboundDeps<'_>,
    record: &InboundSubjectRecord<'_>,
    extras: &LikeExtras,
    announce: Announce,
) -> Result<Received, String> {
    let Some(target_id) = find_local_target(deps.pool, record.subject_uri).await? else {
        return Ok(Received::Ignored("対象の投稿がこちらに無い"));
    };
    if bsky_ingest::like_is_known(deps.pool, record.at_uri, target_id, record.did)
        .await
        .map_err(|e| format!("既存リアクションの検索失敗: {}", e))?
    {
        return Ok(Received::Known);
    }
    receive_like(deps, record, extras, announce).await
}

// ─── 受け取り可否・アクターの解決 ───────────────────────────────────────

/// 対象がローカルユーザーの投稿（削除済みを除く）ならその post_id。
async fn find_local_target(pool: &PgPool, subject_uri: &str) -> Result<Option<i64>, String> {
    bsky_ingest::local_post_id_by_at_uri(pool, subject_uri)
        .await
        .map_err(|e| format!("対象の投稿の検索失敗: {}", e))
}

/// 働きかけてきた相手のアクター。凍結済みと、ローカルからフォローされていない拒否サーバーの
/// 相手は `None`（受け取らない）。
async fn admit_sender(deps: InboundDeps<'_>, did: &str) -> Result<Option<SenderRow>, String> {
    let actor_id = resolve_or_upsert_bsky_actor(deps.pool, deps.job_queue, deps.http, did).await?;
    if is_actor_suspended(deps.pool, actor_id).await
        || denied_and_not_followed(deps.pool, actor_id, did).await
    {
        tracing::debug!("[BskyInbound] 受け取らない相手のものを破棄 (did={})", did);
        return Ok(None);
    }
    bsky_ingest::sender(deps.pool, actor_id)
        .await
        .map_err(|e| format!("アクターの取得失敗: {}", e))
}

/// 拒否サーバーのアクターで、ローカルからフォローもリスト追加もされていないか
/// （`crate::denied_host`）。
async fn denied_and_not_followed(pool: &PgPool, actor_id: i64, did: &str) -> bool {
    crate::denied_host::atp_actor_is_denied(pool, actor_id, did).await
        && !denied_host_repo::actor_is_locally_followed(pool, actor_id)
            .await
            .unwrap_or(false)
}

/// 取り込み済みのリポスト対象が、ローカルからフォローされていない拒否サーバーのアクターの
/// 投稿か（PDS ホストは記録済みの値で判定する）。
async fn repost_target_is_denied(pool: &PgPool, post_id: i64) -> bool {
    crate::denied_host::any_denied(pool).await
        && denied_host_repo::post_author_is_denied_and_not_followed(pool, post_id)
            .await
            .unwrap_or(false)
}

async fn is_actor_suspended(pool: &PgPool, actor_id: i64) -> bool {
    bsky_ingest::is_actor_suspended(pool, actor_id)
        .await
        .unwrap_or(false)
}

/// DID からローカル `actors` 行を解決する。無ければ AppView からプロフィールを取得して upsert する
/// （AP 側 `upsert_remote_fedi_actor` の ATP 版）。
pub async fn resolve_or_upsert_bsky_actor(
    pool: &PgPool,
    job_queue: &Arc<dyn JobQueue>,
    http: &reqwest::Client,
    did: &str,
) -> Result<i64, String> {
    let actor_repo = PgActorRepository::new(pool.clone());
    if let Ok(Some(actor)) = actor_repo.find_by_did(did).await {
        return Ok(actor.id);
    }

    let profile = fetch_bsky_profile(http, did).await?;
    let outcome = crate::seiran_actor_merge::discover_bsky_profile(
        pool,
        job_queue.as_ref(),
        &(&profile).into(),
        crate::seiran_actor_merge::DeclarationLookup::Always,
        true,
    )
    .await
    .map_err(|e| format!("discover_bsky_actor 失敗: {}", e))?;
    Ok(outcome.actor_id)
}
