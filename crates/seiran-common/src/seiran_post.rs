//! `seiranPost`拡張オブジェクト（他seiranサーバー間の投稿完全再現、未実装分の実装、#237）。
//!
//! AP Note・ATP post本体の両方に同一構造で埋め込む拡張オブジェクト。標準フィールド
//! （AP標準のNote・ATP標準のpost）は非対応の他実装（Mastodon/Misskey/Bluesky公式等）
//! 向けの互換表現として維持しつつ、これを検出した受信側seiranは標準フィールドを無視して
//! `posts`行を再構築する（無ければ標準フィールドのベストエフォート変換にフォールバック）。
//! 詳細: `docs/protocols.md` 5節。
//!
//! 意図的に含めないもの（詳細は#237本文参照）: reply/quote/repost先の参照
//! （標準のAP/ATP参照機構にそのまま委ねる）、DMのスレッド起点情報、返信・引用制限、
//! `linkCards[].embedSrc`/`embedType`（受信側は自分のホワイトリストで再解決する）、
//! `attachments[].altText`（未実装機能のため）、バージョニング、投稿本体レベルの`isSensitive`。

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

/// 受信した`seiranPost`から保存する添付の上限（`SeiranPost::received_attachments`）。
const MAX_RECEIVED_ATTACHMENTS: usize = 16;

/// `seiranPost.attachments[]`の1件分。
///
/// フィールドはDAG-CBOR canonical順（キーのバイト長→辞書順、`atp/repo.rs`の規約）で
/// 宣言する: url(3) < kind(4) < isGif(5) < width(5) < height(6) < blurhash(8) <
/// mimeType(8) < isSensitive(11)。JSON側（AP埋め込み）は宣言順に依存しないため、
/// このRust構造体1つを両プロトコルで共用できる。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeiranPostAttachment {
    pub url: String,
    /// "image" | "video" | "audio"
    pub kind: String,
    #[serde(rename = "isGif")]
    pub is_gif: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blurhash: Option<String>,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(rename = "isSensitive")]
    pub is_sensitive: bool,
}

/// `seiranPost.linkCards[]`の1件分。
/// canonical順: url(3) < title(5) < description(11) < thumbnailUrl(12)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeiranPostLinkCard {
    pub url: String,
    pub title: String,
    pub description: String,
    #[serde(rename = "thumbnailUrl", skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
}

/// `seiranPost.history[]`の1件分（編集前の版）。seiran の編集で変わるのは本文だけなので、
/// 他のフィールドは持たない。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeiranPostVersion {
    pub body: String,
    /// この版の本文になった日時（最初の版は投稿日時）。
    #[serde(rename = "writtenAt")]
    pub written_at: chrono::DateTime<chrono::Utc>,
}

/// `seiranPost`拡張オブジェクト本体。
///
/// フィールドはDAG-CBOR canonical順で宣言する: body(4) < poll(4) < history(7) < emojiMap(8) <
/// language(8) < linkCards(9) < visibility(10) < attachments(11) < contentWarning(14) <
/// counterpartPostId(17) < counterpartAuthorId(19)。ATP post record本体への埋め込み
/// （`atp::repo::encode_bsky_feed_post`）はこの宣言順のままDAG-CBORへ直列化されるため、
/// 順序を崩すとcanonical CBORでなくなりCIDが不安定になる（`docs/protocols.md`参照）。
/// AP Note埋め込み（JSON）は宣言順に依存しないため影響しない。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeiranPost {
    /// 変形前の生プレーンテキスト（Single Source of Truth）。
    pub body: String,
    /// `posts.poll`のJSONBをそのまま。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll: Option<serde_json::Value>,
    /// 編集前の本文（古い順、現在の`body`は含まない）。AP Note だけに入れる。ATP の post に
    /// 入れると、AppView が`text`等以外の変更とみなして編集全体を却下する。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<SeiranPostVersion>,
    /// `:shortcode:` → 画像URL。`posts.emoji_map`をそのまま（編集した投稿では過去の版の本文に
    /// 出る絵文字も含む）。
    #[serde(rename = "emojiMap")]
    pub emoji_map: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(rename = "linkCards")]
    pub link_cards: Vec<SeiranPostLinkCard>,
    /// "public" | "unlisted" | "followers_only" | "direct"
    pub visibility: String,
    pub attachments: Vec<SeiranPostAttachment>,
    #[serde(rename = "contentWarning", skip_serializing_if = "Option::is_none")]
    pub content_warning: Option<String>,
    /// この投稿自身が持つ、相手プロトコルでの真正なID（AP object id または AT URI）。
    /// ATP側コミットが未確定の間はこのフィールド自体を省略する（配送側の制約、
    /// `docs/protocols.md` 5節「配送側の制約（非対称、後から`Update`で補完）」参照）。
    #[serde(rename = "counterpartPostId", skip_serializing_if = "Option::is_none")]
    pub counterpart_post_id: Option<String>,
    /// この投稿の投稿者が持つ、相手プロトコルでの真正なID（AP actor URI または AT DID）。
    /// ローカルseiranユーザーは登録時点で両プロトコルのIDを常に持つため、投稿作成と
    /// 同時に必ず確定している（`counterpartPostId`と異なり配送を待つ必要がない）。
    #[serde(rename = "counterpartAuthorId")]
    pub counterpart_author_id: String,
}

/// MIMEタイプ前置詞から`seiranPost.attachments[].kind`の値を導出する。
/// seiranのローカル添付は image/video/audio のいずれかのみ（`docs/database.md`参照）。
pub fn media_kind_from_mime(mime_type: &str) -> &'static str {
    if mime_type.starts_with("video/") {
        "video"
    } else if mime_type.starts_with("audio/") {
        "audio"
    } else {
        "image"
    }
}

/// ローカル投稿の添付ファイル・URLリンクカードを`seiranPost`用の形へまとめて取得する。
/// AP送信（`ap::deliver::activity::build_seiran_post_for_basis`）・ATP送信の両方から使う
/// 共通クエリ（`post_attachments`+`media_files`+`storage_providers`、`post_link_cards`）。
pub async fn fetch_attachments_and_link_cards(
    db: &PgPool,
    post_id: i64,
) -> Result<(Vec<SeiranPostAttachment>, Vec<SeiranPostLinkCard>), sqlx::Error> {
    let attachment_rows = sqlx::query(
        "SELECT mf.mime_type, mf.width, mf.height, mf.blurhash, mf.storage_key, sp.public_url,
                pa.is_sensitive, pa.is_gif
         FROM post_attachments pa
         JOIN media_files mf ON mf.id = pa.media_file_id
         JOIN storage_providers sp ON sp.id = mf.storage_provider_id
         WHERE pa.post_id = $1
         ORDER BY pa.position",
    )
    .bind(post_id)
    .fetch_all(db)
    .await?;

    let attachments = attachment_rows
        .iter()
        .filter_map(|r| {
            let mime_type: String = r.try_get("mime_type").ok()?;
            let storage_key: String = r.try_get("storage_key").ok()?;
            let public_url: String = r.try_get("public_url").ok()?;
            let url = format!("{}/{}", public_url.trim_end_matches('/'), storage_key);
            Some(SeiranPostAttachment {
                url,
                kind: media_kind_from_mime(&mime_type).to_string(),
                is_sensitive: r.try_get("is_sensitive").unwrap_or(false),
                is_gif: r.try_get("is_gif").unwrap_or(false),
                mime_type,
                width: r.try_get("width").ok().flatten(),
                height: r.try_get("height").ok().flatten(),
                blurhash: r.try_get("blurhash").ok().flatten(),
            })
        })
        .collect();

    let link_card_rows = sqlx::query(
        "SELECT url, title, description, thumbnail_url
         FROM post_link_cards
         WHERE post_id = $1
         ORDER BY position",
    )
    .bind(post_id)
    .fetch_all(db)
    .await?;

    let link_cards = link_card_rows
        .iter()
        .filter_map(|r| {
            Some(SeiranPostLinkCard {
                url: r.try_get("url").ok()?,
                title: r.try_get("title").ok()?,
                description: r.try_get("description").ok()?,
                thumbnail_url: r.try_get("thumbnail_url").ok().flatten(),
            })
        })
        .collect();

    Ok((attachments, link_cards))
}

/// 1投稿あたりのURLカード保存上限。AP受信側（`extract_link_card_urls`）と同じ値を
/// `seiranPost.linkCards[]`側にも適用する（大量リンク投稿でのDB膨張防止）。
pub const MAX_LINK_CARDS_PER_POST: usize = 5;

/// `seiranPost.linkCards[]`（送信側が自己申告したtitle/description/thumbnailUrl）を
/// そのまま`post_link_cards`へ保存する（#237）。AP受信（`jobs::inbound_activity_process::
/// note_save`）・ATP受信（`seiran-atp-repo::firehose`）の両方から使う共通実装。
/// `embed_src`/`embed_type`は設計上、送信側の申告を信用せず常にNULL（受信側が独自に
/// ホワイトリスト判定して埋め込むか決めるべきという方針、`docs/protocols.md` 5節
/// 「意図的に含めないもの」参照）。
pub async fn insert_seiran_post_link_cards(
    pool: &PgPool,
    post_id: i64,
    cards: &[SeiranPostLinkCard],
) {
    for (position, card) in cards.iter().take(MAX_LINK_CARDS_PER_POST).enumerate() {
        if let Err(e) = crate::repository::note_extras::insert_link_card(
            pool,
            &crate::repository::note_extras::NewLinkCard {
                post_id,
                position: position as i16,
                url: &card.url,
                title: &card.title,
                description: &card.description,
                thumbnail_url: card.thumbnail_url.as_deref(),
                embed_src: None,
                embed_type: None,
            },
        )
        .await
        {
            tracing::error!(
                "[seiran_post] linkCards INSERT失敗（スキップ） post_id={} url={}: {}",
                post_id,
                card.url,
                e
            );
        }
    }
}

impl SeiranPost {
    /// AP Note の `seiranPost` フィールド、または ATP post record の `seiranPost`
    /// フィールドから抽出する。フィールド自体が無い・型が合わない場合は`None`
    /// （標準フィールドへのベストエフォート変換フォールバックを呼び出し側が行う）。
    ///
    /// フィールドはあるのに読めないときは警告を出す。黙って標準フィールドへ落ちると、
    /// 添付・リンクカード・改行が欠けた投稿になるのに原因が残らないため。
    pub fn extract(obj: &serde_json::Value) -> Option<Self> {
        let field = obj.get("seiranPost")?;
        match serde_json::from_value(field.clone()) {
            Ok(post) => Some(post),
            Err(error) => {
                tracing::warn!(
                    "[SeiranPost] seiranPost を読めず標準フィールドで代替します id={} error={}",
                    obj.get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("-"),
                    error
                );
                None
            }
        }
    }

    /// 受信側で`post_attachments`へ保存する添付と、それぞれを NSFW 指定にするか。
    ///
    /// `seiranPost`があれば、添付は標準フィールドではなくこちらから組み立てる（AP・ATP 共通）。
    /// 標準フィールドでは画像ごとの NSFW を再現できない（AP の Note の`sensitive`は1枚でも
    /// あれば立ち、Bluesky のラベルは投稿単位）うえ、ATP の`embed`は Bluesky 向けに選んだ
    /// 一部（画像は先頭4枚・動画は1件等）しか含まないため。
    ///
    /// URL は送信元が申告したものをそのまま表示に使うので、`https://`以外は捨てる。
    /// 件数は`MAX_RECEIVED_ATTACHMENTS`で打ち切る（ローカル投稿の上限より十分大きい）。
    pub fn received_attachments(&self) -> Vec<(crate::atp::ParsedAttachment, bool)> {
        self.attachments
            .iter()
            .filter(|a| a.url.starts_with("https://"))
            .take(MAX_RECEIVED_ATTACHMENTS)
            .map(|a| {
                (
                    crate::atp::ParsedAttachment {
                        url: a.url.clone(),
                        mime_type: a.mime_type.clone(),
                        width: a.width.unwrap_or(0),
                        height: a.height.unwrap_or(0),
                        thumbnail_url: None,
                        is_gif: a.is_gif,
                    },
                    a.is_sensitive,
                )
            })
            .collect()
    }

    /// `serde_json::Value`へ変換する（AP Note / ATP post record への埋め込み用）。
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attachment(url: &str, is_sensitive: bool) -> SeiranPostAttachment {
        SeiranPostAttachment {
            url: url.to_string(),
            kind: "image".to_string(),
            is_gif: false,
            width: Some(640),
            height: None,
            blurhash: None,
            mime_type: "image/png".to_string(),
            is_sensitive,
        }
    }

    #[test]
    fn received_attachments_keep_per_attachment_sensitivity() {
        let mut sp = sample();
        sp.attachments = vec![
            attachment("https://example.com/a.png", false),
            attachment("https://example.com/b.png", true),
            attachment("javascript:alert(1)", true),
            attachment("http://example.com/c.png", false),
        ];
        let got = sp.received_attachments();
        let summary: Vec<(&str, bool)> = got.iter().map(|(a, s)| (a.url.as_str(), *s)).collect();
        assert_eq!(
            summary,
            vec![
                ("https://example.com/a.png", false),
                ("https://example.com/b.png", true)
            ]
        );
        assert_eq!(got[0].0.width, 640);
        assert_eq!(got[0].0.height, 0);

        sp.attachments = (0..30)
            .map(|i| attachment(&format!("https://example.com/{i}.png"), false))
            .collect();
        assert_eq!(sp.received_attachments().len(), MAX_RECEIVED_ATTACHMENTS);
    }

    fn sample() -> SeiranPost {
        SeiranPost {
            history: Vec::new(),
            body: "こんにちは".to_string(),
            language: Some("ja".to_string()),
            visibility: "public".to_string(),
            content_warning: None,
            emoji_map: serde_json::json!({}),
            poll: None,
            counterpart_post_id: Some("did:plc:abc/app.bsky.feed.post/xyz".to_string()),
            counterpart_author_id: "did:plc:abc".to_string(),
            attachments: vec![],
            link_cards: vec![],
        }
    }

    #[test]
    fn roundtrips_through_json() {
        let post = sample();
        let value = post.to_value();
        assert_eq!(
            value["counterpartPostId"],
            "did:plc:abc/app.bsky.feed.post/xyz"
        );
        assert_eq!(value["counterpartAuthorId"], "did:plc:abc");
        let parsed = SeiranPost::extract(&serde_json::json!({ "seiranPost": value })).unwrap();
        assert_eq!(parsed, post);
    }

    #[test]
    fn omits_counterpart_post_id_when_unconfirmed() {
        let mut post = sample();
        post.counterpart_post_id = None;
        let value = post.to_value();
        assert!(!value.as_object().unwrap().contains_key("counterpartPostId"));
    }

    #[test]
    fn extract_returns_none_when_absent() {
        assert!(SeiranPost::extract(&serde_json::json!({"type": "Note"})).is_none());
    }

    #[test]
    fn extract_returns_none_when_missing_required_field() {
        // counterpartAuthorId が無い不正な形は None（フォールバック対象）にする。
        let broken = serde_json::json!({
            "seiranPost": {
                "body": "x",
                "visibility": "public",
                "emojiMap": {},
                "attachments": [],
                "linkCards": []
            }
        });
        assert!(SeiranPost::extract(&broken).is_none());
    }
}
