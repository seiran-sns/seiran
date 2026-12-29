use super::emoji::{ap_tag_values, record_remote_emojis, resolve_single_emoji_url_with_fallback};
use super::*;
use crate::repository::{normalize_reaction_content, HEART_REACTION};

/// いいね（Like）・絵文字リアクション（EmojiReact）を受信し reactions テーブルへ保存する (#22)。
///
/// Misskey は絵文字リアクション（Unicode 絵文字・カスタム絵文字とも）でも AP の `type` を
/// `"Like"` 固定で送り、実際の内容は `content`/`_misskey_reaction` フィールドに載せる
/// （`EmojiReact` 型は使わない）。そのため種別判定に wire type を使わず、`content` /
/// `_misskey_reaction` の値の有無で決める（どちらも無い場合のみ、Mastodon 等の素の
/// お気に入りとみなし ❤️ を割り当てる）。
pub(super) async fn handle_reaction(
    activity: serde_json::Value,
    inbox: &InboxContext,
    ap_client: &ApClient,
) -> Result<(), String> {
    let actor_uri = activity["actor"]
        .as_str()
        .ok_or("Reaction: actor フィールドがありません")?;
    // object は対象ノートの URI（文字列 or {id}）
    let object_uri = activity["object"]
        .as_str()
        .or_else(|| activity["object"]["id"].as_str())
        .ok_or("Reaction: object フィールドがありません")?;
    let activity_id = activity["id"].as_str();

    let content: String = activity["content"]
        .as_str()
        .or_else(|| activity["_misskey_reaction"].as_str())
        .unwrap_or(HEART_REACTION)
        .to_string();
    let reaction_type = if normalize_reaction_content(&content) == HEART_REACTION {
        "like"
    } else {
        "emoji"
    };
    // content が `:shortcode:`/`:shortcode@host:` 形式（カスタム絵文字）の場合、ホスト部分を
    // 除いた素の shortcode で tag 配列または remote_emojis カタログから画像 URL を解決する。
    // Unicode 絵文字や素の Like（❤️ 固定）では構文的にマッチせず自然に None になる。
    let bare_shortcode =
        parse_reaction_shortcode_and_host(&content).map(|(shortcode, _)| shortcode.to_string());

    // 対象ローカルポストを ap_object_id で検索（未知のポストなら無視）
    let (post_id, post_author_id) = match inbox
        .post_repo
        .find_id_and_actor_by_ap_object_id(object_uri)
        .await
        .map_err(|e| format!("対象ポスト検索エラー: {}", e))?
    {
        Some(pair) => pair,
        None => return Ok(()), // 未知ポストへのリアクションは無視
    };

    // リアクションを打ったアクターを解決・upsert
    let remote = upsert_remote_fedi_actor(inbox, ap_client, actor_uri).await?;

    // tag 配列から画像 URL を取り出す。tag に欠落している場合は remote_emojis カタログからフォールバック検索する（#126）。
    let tags = ap_tag_values(&activity);
    let emoji_url = match bare_shortcode.as_deref() {
        Some(shortcode) => {
            resolve_single_emoji_url_with_fallback(inbox, &remote.domain, &tags, shortcode).await
        }
        None => None,
    };

    // カスタム絵文字リアクションなら remote_emojis にも記録する（#73）。tag.name は
    // 本家Misskey準拠で常にホストなしの素の shortcode を使う。
    if let (Some(url), Some(shortcode)) = (emoji_url.as_deref(), bare_shortcode.as_deref()) {
        let tag = serde_json::json!({
            "type": "Emoji",
            "name": format!(":{shortcode}:"),
            "icon": { "url": url },
        });
        record_remote_emojis(inbox, &remote.domain, &[tag]).await;
    }

    // DB保存・通知・ブロードキャストに使う正規形。カスタム絵文字はワイヤ上のホスト値を信用せず、
    // ここで解決したリアクション実行者のドメインを使って `:shortcode@{domain}:` を組み立てる
    // （本家Misskey準拠）。Unicode絵文字・素のLikeはワイヤの content をそのまま使う。
    let db_content = match bare_shortcode.as_deref() {
        Some(shortcode) => format_remote_reaction_content(shortcode, &remote.domain),
        None => content.clone(),
    };

    // 保存・投稿者への通知・リアクション数の配信は ATP の受信と共通。
    crate::remote_inbound::save_received_reaction(
        &inbox.db_pool,
        &inbox.stream_hub,
        &crate::remote_inbound::ReceivedReaction {
            post_id,
            post_author_id,
            reactor: remote.as_remote_actor(),
            reaction_type,
            content: &db_content,
            emoji_url: emoji_url.as_deref(),
            ap_activity_id: activity_id,
            at_uri: None,
            dedupe_reaction_id: None,
        },
    )
    .await
    .map_err(|e| format!("reactions INSERT エラー: {}", e))?;

    Ok(())
}
