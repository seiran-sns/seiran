//! `com.atproto.repo.createRecord`/`putRecord`/`applyWrites` で `app.bsky.feed.post` を
//! 受けた場合の専用パイプライン。ATP標準クライアント（bsky.app等）から届いたレコード
//! （text/facets/embed/reply）を `posts` へ変換し、Fedi/Bsky双方へ配送する。
//! seiranネイティブ投稿API（`handlers::notes::create_regular_post`）と対になる、
//! ATPレコード起点の投稿作成経路。
//!
//! 既存の投稿の rkey を指定した `putRecord`/`applyWrites#update`（Bluesky の投稿編集）は、
//! `PATCH /api/notes/:id` と同じ編集として扱う（`handlers::notes::edit`）。

use chrono::{DateTime, Utc};
use seiran_common::repository::NewNotification;
use serde_json::Value as JsonValue;

use seiran_common::atp::{
    apply_bsky_facets, parse_bsky_embed_quote_uri, ParsedFacet, ParsedFacetFeature,
};
use seiran_common::repository::{
    extract_shortcode_candidates, Actor, InsertFullParams, NotificationKind,
};
use seiran_common::{
    generate_snowflake_id, mention::extract_local_mention_actor_ids, ApDeliveryKind,
};

use crate::error::ApiError;
use crate::handlers::notes::delivery::resolve_reply_context;
use crate::handlers::notes::edit::edit_post_from_record;
use crate::AppState;

use super::repo::resolve_blob_media_id;

pub struct AtpPostRecordResult {
    pub uri: String,
    pub cid: String,
}

/// `record.embed` から画像・動画blobのCIDを取り出し、`resolve_blob_media_id` でこのアクターの
/// アップロード済み `media_files` 行に解決する。`app.bsky.embed.images`/`gallery`/`video`/
/// `recordWithMedia`（内側の`media`）に対応。見つからないblob（他PDS由来・未アップロード等）
/// は無視する（投稿自体は継続し、その添付だけ欠落する）。
async fn resolve_embed_attachments(
    state: &AppState,
    embed: Option<&JsonValue>,
    actor_id: i64,
) -> Vec<i64> {
    let Some(embed) = embed else {
        return vec![];
    };
    let embed_type = embed.get("$type").and_then(|v| v.as_str()).unwrap_or("");
    let media = match embed_type {
        "app.bsky.embed.recordWithMedia" => embed.get("media"),
        _ => Some(embed),
    };
    let Some(media) = media else {
        return vec![];
    };
    let media_type = media.get("$type").and_then(|v| v.as_str()).unwrap_or("");
    match media_type {
        "app.bsky.embed.images" | "app.bsky.embed.gallery" => {
            let key = if media_type == "app.bsky.embed.images" {
                "images"
            } else {
                "items"
            };
            let mut resolved = Vec::new();
            if let Some(images) = media.get(key).and_then(|v| v.as_array()) {
                for img in images {
                    if let Some(media_file_id) =
                        resolve_blob_media_id(state, img.get("image"), actor_id).await
                    {
                        resolved.push(media_file_id);
                    }
                }
            }
            resolved
        }
        "app.bsky.embed.video" => {
            match resolve_blob_media_id(state, media.get("video"), actor_id).await {
                Some(media_file_id) => vec![media_file_id],
                None => vec![],
            }
        }
        // 添付を持たない embed（引用・リンクカード）は黙って空を返す
        "app.bsky.embed.record" | "app.bsky.embed.external" => vec![],
        other => {
            // 知らない種別は添付が黙って消える原因になるので、気づけるよう記録する
            tracing::warn!(
                "[post_from_record] 未対応の embed 種別のため添付を無視します: actor_id={} type={}",
                actor_id,
                other
            );
            vec![]
        }
    }
}

/// `putRecord`/`applyWrites#update` で受けた `app.bsky.feed.post`。既存の投稿なら編集し、無ければ
/// 作成する。
pub async fn put_post_record(
    state: &AppState,
    actor: &Actor,
    rkey: String,
    record: &JsonValue,
) -> Result<AtpPostRecordResult, ApiError> {
    let at_did = actor
        .at_did
        .as_deref()
        .ok_or_else(|| ApiError::Internal("at_did が未設定です".to_string()))?;
    let uri = format!("at://{}/app.bsky.feed.post/{}", at_did, rkey);
    let existing = state
        .posts
        .find_id_by_at_uri(&uri)
        .await
        .map_err(|e| ApiError::Internal(format!("投稿検索失敗: {}", e)))?;
    match existing {
        Some(post_id) => {
            let cid = edit_post_from_record(state, actor.id, post_id, record).await?;
            Ok(AtpPostRecordResult { uri, cid })
        }
        None => create_post_from_record(state, actor, rkey, record).await,
    }
}

/// `com.atproto.repo.createRecord`/`putRecord`/`applyWrites` で受けた `app.bsky.feed.post`
/// レコードから、ローカル投稿を作成する。`rkey` はクライアント指定（`putRecord`）または
/// 自動生成済み（`createRecord`）のものをそのまま使う。
pub async fn create_post_from_record(
    state: &AppState,
    actor: &Actor,
    rkey: String,
    record: &JsonValue,
) -> Result<AtpPostRecordResult, ApiError> {
    let at_did = actor
        .at_did
        .clone()
        .ok_or_else(|| ApiError::Internal("at_did が未設定です".to_string()))?;

    // レコードのコミットは投稿の保存・通知の後なので、既存（削除済みを含む）の rkey をここで
    // 断らないと、コミットだけが `at_uri` の重複で失敗して投稿と通知が残る。
    let at_uri = format!("at://{}/app.bsky.feed.post/{}", at_did, rkey);
    if seiran_common::repository::bsky_ingest::post_exists_by_at_uri(&state.db, &at_uri)
        .await
        .map_err(|e| ApiError::Internal(format!("重複チェック失敗: {}", e)))?
    {
        return Err(ApiError::Conflict("POST_ALREADY_EXISTS"));
    }

    let text = record
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let embed = record.get("embed");
    if text.trim().is_empty() && embed.is_none() {
        return Err(ApiError::BadRequest(
            "text または embed のいずれかが必要です".to_string(),
        ));
    }

    let now = Utc::now();
    let created_at = record
        .get("createdAt")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<DateTime<Utc>>().ok())
        .unwrap_or(now);

    let facets: Vec<ParsedFacet> = record
        .get("facets")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let mention_dids: Vec<String> = facets
        .iter()
        .flat_map(|f| &f.features)
        .filter_map(|feature| match feature {
            ParsedFacetFeature::Mention { did } => Some(did.clone()),
            _ => None,
        })
        .collect();
    let (body_text, mention_facets) = apply_bsky_facets(&text, facets);
    let quote_uri = embed.and_then(parse_bsky_embed_quote_uri);
    let reply_parent_uri = record
        .get("reply")
        .and_then(|r| r.get("parent"))
        .and_then(|p| p.get("uri"))
        .and_then(|v| v.as_str());

    // ATP クライアントは公開範囲を選べない（常にパブリック）ので、パブリック投稿を禁じられた
    // ロールはひかえめに読み替える。働きかけの相手は AT URI・mention facet の DID と本文の
    // メンション表記で確かめる（`crate::role_restriction`）。
    let restriction = crate::role_restriction::restriction_of(state, actor.id).await;
    let visibility = restriction.cap_visibility("public");
    let target_dids: Vec<&str> = mention_dids
        .iter()
        .map(String::as_str)
        .chain(
            quote_uri
                .as_deref()
                .and_then(crate::role_restriction::did_of_at_uri),
        )
        .chain(reply_parent_uri.and_then(crate::role_restriction::did_of_at_uri))
        .collect();
    crate::role_restriction::require_can_interact_with_dids(
        state,
        actor.id,
        restriction,
        &target_dids,
    )
    .await?;
    crate::role_restriction::require_mentions_allowed(state, actor.id, restriction, &body_text)
        .await?;

    let resolved_attachments = resolve_embed_attachments(state, embed, actor.id).await;

    // 引用先の解決（#116と同じ方針）。ローカルDBに存在する場合のみ quote_of_post_id を設定し、
    // ブロック関係にあれば拒否する。未取得の引用先は通常投稿として保存する。
    let mut quote_of_post_id: Option<i64> = None;
    let mut quote_notif_recipient: Option<i64> = None;
    if let Some(quote_uri) = &quote_uri {
        if let Ok(Some(qid)) = state.posts.find_id_by_at_uri(quote_uri).await {
            match state.posts.find_delivery_meta(qid).await {
                Ok(Some(meta)) => {
                    crate::handlers::target_resolve::check_not_blocked(
                        state,
                        actor.id,
                        meta.actor_id,
                    )
                    .await?;
                    if meta.actor_type == "local" && meta.actor_id != actor.id {
                        quote_notif_recipient = Some(meta.actor_id);
                    }
                    quote_of_post_id = Some(qid);
                }
                Ok(None) => {}
                Err(e) => return Err(ApiError::Internal(format!("引用元ポスト取得失敗: {}", e))),
            }
        }
    }

    // リプライ先の解決。ローカルDBに存在する場合のみ reply_to_post_id を設定する
    // （Bskyプロトコルには可視性の概念が無く、この経路の投稿は常にpublic（ロールによってはunlisted）のため、
    // `resolve_reply_context` の親可視性チェックは実質発生しない）。
    let mut reply_to_post_id: Option<i64> = None;
    let mut parent_local_actor_id: Option<i64> = None;
    if let Some(uri) = reply_parent_uri {
        if let Ok(Some(rid)) = state.posts.find_id_by_at_uri(uri).await {
            let ctx = resolve_reply_context(state, &rid.to_string(), actor.id).await?;
            reply_to_post_id = Some(rid);
            parent_local_actor_id = ctx.parent_local_actor_id;
        }
    }

    let shortcode_candidates = extract_shortcode_candidates(&body_text);
    let local_emoji_map: JsonValue = if shortcode_candidates.is_empty() {
        serde_json::json!({})
    } else {
        match state
            .emojis
            .find_urls_by_shortcodes(&shortcode_candidates)
            .await
        {
            Ok(pairs) => JsonValue::Object(
                pairs
                    .into_iter()
                    .map(|(code, url)| (format!(":{}:", code), JsonValue::String(url)))
                    .collect(),
            ),
            Err(e) => {
                tracing::error!("[post_from_record] 絵文字ショートコード解決失敗: {}", e);
                serde_json::json!({})
            }
        }
    };

    let post_id = generate_snowflake_id(created_at);
    let ap_object_id = format!("https://{}/notes/{}", state.local_domain, post_id);
    let seiran_post_uuid = uuid::Uuid::new_v4().to_string();

    state
        .posts
        .insert_full(InsertFullParams {
            id: post_id,
            actor_id: actor.id,
            body: &body_text,
            ap_object_id: &ap_object_id,
            seiran_post_uuid: &seiran_post_uuid,
            reply_to_post_id,
            quote_of_post_id,
            created_at,
            visibility,
            deliver_fedi: true,
            deliver_bsky: true,
            thread_root_post_id: None,
            recipient_actor_ids: &[],
            emoji_map: &local_emoji_map,
            poll: None,
            content_warning: None,
            // このレコードは外部ATPクライアントが直接createRecordしたもの（record自体を
            // 検証せずそのままコミットする経路）で、record.langsが既に含まれる場合がある。
            // `posts.language`はseiranネイティブ投稿API向けの検証済み値専用のためNone固定。
            language: None,
            scheduled_post: None,
        })
        .await
        .map_err(|e| ApiError::Internal(format!("投稿の INSERT 失敗: {}", e)))?;

    // Bluesky のラベルは投稿単位なので、閲覧注意のラベルがあれば添付すべてを NSFW 指定にする。
    let is_sensitive = seiran_common::atp::record_has_media_self_label(record);
    for (position, media_file_id) in resolved_attachments.into_iter().enumerate() {
        let position = position as i16;
        if let Err(e) = state
            .posts
            .attach_media(post_id, media_file_id, position, is_sensitive)
            .await
        {
            tracing::error!("[post_from_record] 添付 INSERT 失敗: {}", e);
        }
    }

    if let Err(e) = state.hashtags.link_post(post_id, &body_text).await {
        tracing::error!(
            "[post_from_record] ハッシュタグ抽出・リンク失敗（投稿自体は成功済み）: {}",
            e
        );
    }

    // mention_facets は record 由来の値をそのまま採用する（apply_bsky_facets の戻り値）。
    if mention_facets.as_array().is_some_and(|a| !a.is_empty()) {
        if let Err(e) = state
            .posts
            .update_mention_facets(post_id, &mention_facets)
            .await
        {
            tracing::error!(
                "[post_from_record] mention_facets 更新失敗（投稿自体は成功済み）: {}",
                e
            );
        }
    }

    if let Some(parent_actor_id) = parent_local_actor_id.filter(|id| *id != actor.id) {
        state.stream_hub.publish_event(
            std::collections::HashSet::from([parent_actor_id]),
            "reply",
            serde_json::json!({
                "postId": post_id.to_string(),
                "actor": { "username": actor.username, "domain": serde_json::Value::Null },
            }),
        );
        let notif_id = generate_snowflake_id(now);
        if let Err(e) = state
            .notifications
            .insert(&NewNotification {
                notifier_actor_id: Some(actor.id),
                note_id: Some(post_id),
                ..NewNotification::new(notif_id, parent_actor_id, NotificationKind::Reply)
            })
            .await
        {
            tracing::error!("[post_from_record] reply notifications INSERT 失敗: {}", e);
        }
    }

    if let Some(quoted_actor_id) = quote_notif_recipient {
        state.stream_hub.publish_event(
            std::collections::HashSet::from([quoted_actor_id]),
            "quote",
            serde_json::json!({
                "postId": post_id.to_string(),
                "actor": { "username": actor.username, "domain": serde_json::Value::Null },
            }),
        );
        let notif_id = generate_snowflake_id(now);
        if let Err(e) = state
            .notifications
            .insert(&NewNotification {
                notifier_actor_id: Some(actor.id),
                note_id: Some(post_id),
                ..NewNotification::new(notif_id, quoted_actor_id, NotificationKind::Quote)
            })
            .await
        {
            tracing::error!("[post_from_record] quote notifications INSERT 失敗: {}", e);
        }
    }

    for mentioned_actor_id in
        extract_local_mention_actor_ids(&body_text, &state.local_domain, &state.db).await
    {
        if mentioned_actor_id == actor.id {
            continue;
        }
        state.stream_hub.publish_event(
            std::collections::HashSet::from([mentioned_actor_id]),
            "mention",
            serde_json::json!({
                "postId": post_id.to_string(),
                "actor": { "username": actor.username, "domain": serde_json::Value::Null },
            }),
        );
        let notif_id = generate_snowflake_id(now);
        if let Err(e) = state
            .notifications
            .insert(&NewNotification {
                notifier_actor_id: Some(actor.id),
                note_id: Some(post_id),
                ..NewNotification::new(notif_id, mentioned_actor_id, NotificationKind::Mention)
            })
            .await
        {
            tracing::error!(
                "[post_from_record] mention notifications INSERT 失敗: {}",
                e
            );
        }
    }

    // ATPリポジトリへコミット。クライアントが送ってきた record をそのままエンコードする
    // （`commit_post` と異なり、embed をDB添付情報から再構築しない）。
    let (_, record_cid) = state
        .atp_service
        .commit_post_record(actor.id, post_id, rkey.clone(), record, "create", now)
        .await
        .map_err(|e| ApiError::Internal(format!("[createRecord] ATP コミット失敗: {}", e)))?;

    // Note（本文・引用・返信先）は配送時に DB から組み立てる（`build_local_note`）。
    state
        .enqueue_ap_delivery(actor.id, ApDeliveryKind::PostToFollowers { post_id })
        .await;

    Ok(AtpPostRecordResult {
        uri: format!("at://{}/app.bsky.feed.post/{}", at_did, rkey),
        cid: seiran_common::atp::cid_to_string(&record_cid),
    })
}

/// `com.atproto.repo.deleteRecord`/`applyWrites#delete` で受けた `app.bsky.feed.post` の
/// 削除。`handlers::notes::delete_note`（`DELETE /api/notes/:id`）と同じ処理（論理削除・
/// 実際に配送済みだったFedi宛へのDelete(Note)配送）を行った上で、ATPリポジトリからも
/// レコードを削除する（`delete_atp_record_generic`、他コレクションの`deleteRecord`と同じ経路）。
pub async fn delete_post_by_rkey(
    state: &AppState,
    actor: &Actor,
    rkey: &str,
) -> Result<(), ApiError> {
    let at_did = actor
        .at_did
        .clone()
        .ok_or_else(|| ApiError::Internal("at_did が未設定です".to_string()))?;
    let at_uri = format!("at://{}/app.bsky.feed.post/{}", at_did, rkey);

    let post_id = state
        .posts
        .find_id_by_at_uri(&at_uri)
        .await
        .map_err(|e| ApiError::Internal(format!("投稿検索失敗: {}", e)))?
        .ok_or(ApiError::NotFound("RECORD_NOT_FOUND"))?;

    let info = state
        .posts
        .find_delete_info(post_id)
        .await
        .map_err(|e| ApiError::Internal(format!("投稿取得失敗: {}", e)))?
        .ok_or(ApiError::NotFound("RECORD_NOT_FOUND"))?;
    if info.actor_id != actor.id {
        return Err(ApiError::Forbidden("NOT_YOUR_POST"));
    }

    state
        .posts
        .soft_delete_by_id(post_id)
        .await
        .map_err(|e| ApiError::Internal(format!("UPDATE 失敗: {}", e)))?;

    tracing::info!(
        "[deleteRecord] actor_id={} が post_id={} (rkey={}) を削除",
        actor.id,
        post_id,
        rkey
    );

    if info.deliver_fedi && info.visibility != "direct" {
        state
            .enqueue_ap_delivery(actor.id, ApDeliveryKind::DeleteNote { post_id })
            .await;
    }

    state
        .atp_service
        .delete_atp_record_generic(actor.id, "app.bsky.feed.post", rkey, Utc::now())
        .await
        .map_err(|e| ApiError::Internal(format!("[deleteRecord] ATP 削除失敗: {}", e)))?;

    Ok(())
}
