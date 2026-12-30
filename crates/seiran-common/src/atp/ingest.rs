//! Bsky 投稿の取り込み（解析・参照解決・保存）。
//!
//! Jetstream（`seiran-atp-repo`）・過去ログ同期・検索・ピン留め・ブリッジ元取得のどの経路も、
//! `app.bsky.feed.post` のレコードをここで解析（`parse_post_record`）・準備
//! （`prepare_bsky_post`）・保存（`save_bsky_post`）する。`seiranPost`（本文・絵文字・添付・
//! CW・アンケート・リンクカード）の解釈もここ 1 か所なので、取得経路によって投稿の中身が
//! 変わらない。保存した後のリアルタイム配信・通知は、向こうから届いたもの（`crate::atp::inbound`）だけに行う。

use std::sync::Arc;

use serde_json::Value as JsonValue;
use sqlx::PgPool;

use crate::atp::{
    apply_bsky_facets, parse_bsky_embed_attachments, parse_bsky_embed_link_card,
    parse_bsky_embed_quote_uri, ParsedAttachment, ParsedFacet, ParsedLinkCard,
};
use crate::generate_snowflake_id;
use crate::queue::worker::priority;
use crate::repository::bsky_ingest::{self, BskyPostRow, InsertOrMergeOutcome};
use crate::repository::denied_host as denied_host_repo;
use crate::repository::post_edit::{self, EditScope, EditedText, PostEdit, PostEditOutcome};
use crate::repository::post_extras::{
    attachments_from_parsed, link_cards_from_seiran_post, BskyGates, ContentMetadata,
    NewLinkCardInput, PostExtras,
};
use crate::repository::{
    extract_shortcode_candidates, EmojiRepository, PgEmojiRepository, PgPostRepository,
    PostRepository,
};
use crate::seiran_post::{SeiranPost, SeiranPostLinkCard};
use crate::traits::{Job, JobQueue};

/// Bsky投稿本文中のカスタム絵文字（`:shortcode:`）を、このサーバーの `custom_emojis` と
/// 照合して emoji_map を構築する（#126）。ネイティブ投稿作成（`handlers/notes/mod.rs`の
/// `create_regular_post`）と同じ解決ロジック。
/// 解決に失敗しても投稿自体は継続する（絵文字がテキストのまま出るだけ）。
async fn resolve_local_emoji_map(pool: &PgPool, text: &str) -> JsonValue {
    let shortcode_candidates = extract_shortcode_candidates(text);
    if shortcode_candidates.is_empty() {
        return JsonValue::Object(Default::default());
    }
    let emoji_repo = PgEmojiRepository::new(pool.clone());
    let pairs = match emoji_repo
        .find_urls_by_shortcodes(&shortcode_candidates)
        .await
    {
        Ok(pairs) => pairs,
        Err(e) => {
            tracing::error!("[BskyIngest] 絵文字ショートコード解決失敗: {}", e);
            Vec::new()
        }
    };
    JsonValue::Object(
        pairs
            .into_iter()
            .map(|(code, url)| (format!(":{}:", code), JsonValue::String(url)))
            .collect(),
    )
}

/// `app.bsky.feed.post` レコードから保存に必要な値を取り出したもの（`parse_post_record`）。
pub struct ParsedPostRecord {
    pub body_text: String,
    pub cid: String,
    /// `seiranPost`拡張オブジェクト（他seiranサーバー間の投稿完全再現、#237）。検出できた場合、
    /// 本文・絵文字マップの標準変換をこちらの値で上書きし、`counterpartPostId`（AP object id
    /// 申告）を使ってAP側先着行との相互一致マージを試みる（`docs/protocols.md` 5節）。
    pub seiran_post_ext: Option<SeiranPost>,
    /// brid.gy(Bridgy Fed)ブリッジポスト対応（`crate::bridge_post`参照）:
    /// レキシコン外の非標準フィールド`bridgyOriginalUrl`（元AP投稿のURL）。
    pub bridged_original_url: Option<String>,
    /// リンク・メンションの facet（byteStart/byteEnd で示される範囲）。未指定・パース失敗時は
    /// 空のまま（投稿保存自体はブロックしない）。
    pub parsed_facets: Vec<ParsedFacet>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// リプライなら reply.parent.uri（親がこちらの既知投稿かどうかで reply_to_post_id を解決する）。
    pub reply_parent_uri: Option<String>,
    /// 添付（画像・動画）。CDN URL は DID + blob CID から決定的に組み立てる。
    pub attachments: Vec<ParsedAttachment>,
    /// 閲覧注意系の self-label（`record.labels`）があり、添付を NSFW 指定で保存するか。
    pub attachments_sensitive: bool,
    /// 引用先の at:// URI（#116）。`app.bsky.embed.record`/`recordWithMedia` のみ対象。
    pub quote_uri: Option<String>,
    /// URLカード（YouTube/Spotify/x.com/一般）。GIFピッカー由来の`external`は既に
    /// `attachments`側で動画として扱われているためここには含まれない。
    pub link_card: Option<ParsedLinkCard>,
    /// AppView が示す編集日時（`PostView.editedAt`）。レコード自体には載らないので、AppView から
    /// 取得した投稿だけが持つ。
    pub edited_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// 投稿レコードを解析する。本文・作成日時が無いものは保存対象外（`None`）。
pub fn parse_post_record(did: &str, record: &JsonValue, cid: String) -> Option<ParsedPostRecord> {
    let body_text = record.get("text").and_then(|v| v.as_str())?.to_string();
    let created_at = record
        .get("createdAt")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<chrono::DateTime<chrono::Utc>>().ok())?;
    let embed = record.get("embed");
    Some(ParsedPostRecord {
        body_text,
        cid,
        seiran_post_ext: SeiranPost::extract(record),
        bridged_original_url: record
            .get("bridgyOriginalUrl")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        parsed_facets: record
            .get("facets")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        created_at,
        reply_parent_uri: record
            .get("reply")
            .and_then(|r| r.get("parent"))
            .and_then(|p| p.get("uri"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        attachments: embed
            .map(|embed| parse_bsky_embed_attachments(embed, did))
            .unwrap_or_default(),
        attachments_sensitive: crate::atp::record_has_media_self_label(record),
        quote_uri: embed.and_then(parse_bsky_embed_quote_uri),
        link_card: embed.and_then(|embed| parse_bsky_embed_link_card(embed, did)),
        edited_at: None,
    })
}

/// 保存対象の投稿者。
pub struct BskyPostAuthor {
    pub actor_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

/// 保存する Bsky 投稿（`save_bsky_post`の入力）。投稿者はDB上で解決済みで、リプライ先・
/// 引用先・facet・絵文字・`seiranPost` の上書きまで済んだ値（`prepare_bsky_post`）。
pub struct IncomingBskyPost {
    pub at_uri: String,
    pub author_did: String,
    pub at_cid: String,
    pub text: String,
    pub mention_facets: JsonValue,
    pub emoji_map: JsonValue,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 投稿者の`actors.id`・表示用情報。
    pub actor_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub reply_to_post_id: Option<i64>,
    pub quote_of_post_id: Option<i64>,
    /// 添付と、それぞれを NSFW 指定で保存するか。
    pub attachments: Vec<(ParsedAttachment, bool)>,
    pub link_card: Option<ParsedLinkCard>,
    /// `seiranPost.counterpartPostId`（AP側の ap_object_id の自己申告、#237）。
    pub claimed_ap_object_id: Option<String>,
    pub content_warning: Option<String>,
    pub poll: Option<JsonValue>,
    pub seiran_link_cards: Vec<SeiranPostLinkCard>,
    /// brid.gy ブリッジポストの元 AP 投稿 URL。
    pub bridged_original_url: Option<String>,
    pub edited_at: Option<chrono::DateTime<chrono::Utc>>,
    /// `seiranPost` を持つ投稿か。編集済みでも `text` は編集前の本文（`apply_bsky_edit`）。
    pub from_seiran: bool,
    /// 添付すべてに効く閲覧注意のラベルが付いているか。
    pub has_media_label: bool,
}

/// 投稿の at URI をローカルの post_id へ解決する（未取得なら`None`、検索失敗はログのみ）。
async fn resolve_local_post_id(pool: &PgPool, at_uri: Option<&str>, what: &str) -> Option<i64> {
    match PgPostRepository::new(pool.clone())
        .find_id_and_actor_by_at_uri(at_uri?)
        .await
    {
        Ok(found) => found.map(|(post_id, _)| post_id),
        Err(e) => {
            tracing::error!(
                "[BskyIngest] {}投稿検索失敗（通常投稿として保存）: {}",
                what,
                e
            );
            None
        }
    }
}

/// 拒否サーバーのアクターから、本人がフォローしていないローカルユーザーへの働きかけか。
/// `post_ids`は返信先・引用元・いいね対象、`dids`はメンション先。
pub async fn denied_interaction(
    pool: &PgPool,
    actor_id: i64,
    did: &str,
    post_ids: &[i64],
    dids: &[String],
) -> bool {
    if !crate::denied_host::atp_actor_is_denied(pool, actor_id, did).await {
        return false;
    }
    let targets = denied_host_repo::local_actor_ids_for_atp(pool, post_ids, dids)
        .await
        .unwrap_or_default();
    denied_host_repo::any_local_not_following(pool, &targets, actor_id, false)
        .await
        .unwrap_or(true)
}

/// 投稿を取り込む契機。拒否サーバー（`docs/architecture.md`「拒否サーバー」）の制限は、
/// 向こうから届いたものにだけ掛け、こちらからの能動的な取得には掛けない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestMode {
    /// Jetstream で届いた投稿。拒否サーバーのアクターの投稿が、返信先・引用元・メンション先の
    /// ローカルユーザー本人にフォローされていない働きかけなら捨てる。
    Received,
    /// 「開く」・検索・プロフィール表示（ピン留め）・フォロー時の過去ログなど、こちらから
    /// 取りに行ったもの。拒否サーバーの制限は受けない。
    Fetched,
}

/// 解析済みの投稿を、リプライ先・引用先の解決、facet・絵文字の適用、seiranPost による上書きを
/// 経て保存できる形にする。`mode` が `Received` で拒否サーバーの働きかけに当たるときは
/// `None`（投稿ごと捨てる）。
pub async fn prepare_bsky_post(
    pool: &PgPool,
    did: &str,
    at_uri: &str,
    parsed: ParsedPostRecord,
    author: BskyPostAuthor,
    mode: IngestMode,
) -> Option<IncomingBskyPost> {
    // 親・引用先が未取得のリモート投稿等でローカルDBに存在しない場合は通常投稿として保存する。
    let reply_to_post_id =
        resolve_local_post_id(pool, parsed.reply_parent_uri.as_deref(), "リプライ親").await;
    let quote_of_post_id = resolve_local_post_id(pool, parsed.quote_uri.as_deref(), "引用元").await;
    let (body_text, mention_facets) = apply_bsky_facets(&parsed.body_text, parsed.parsed_facets);
    let emoji_map = resolve_local_emoji_map(pool, &body_text).await;
    let mentioned_dids: Vec<String> = match &mention_facets {
        JsonValue::Array(spans) => spans
            .iter()
            .filter_map(|span| span.get("did").and_then(|v| v.as_str()).map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    let referenced_posts: Vec<i64> = reply_to_post_id
        .into_iter()
        .chain(quote_of_post_id)
        .collect();
    if mode == IngestMode::Received
        && denied_interaction(
            pool,
            author.actor_id,
            did,
            &referenced_posts,
            &mentioned_dids,
        )
        .await
    {
        tracing::debug!("[BskyIngest] 拒否サーバーのポストを破棄: {}", at_uri);
        return None;
    }
    // seiranPostがあれば本文・絵文字マップ等を上書きする（Single Source of Truth）。
    let sp = parsed.seiran_post_ext;
    // seiranPost は NSFW を添付ごとに持つので、投稿単位のラベルを全添付に当てない。
    let has_media_label = parsed.attachments_sensitive && sp.is_none();
    let from_seiran = sp.is_some();
    let (text, emoji_map) = match &sp {
        Some(sp) => (sp.body.clone(), sp.emoji_map.clone()),
        None => (body_text, emoji_map),
    };
    // seiranPost があれば添付はそちらから（`SeiranPost::received_attachments`）。
    let attachments = match &sp {
        Some(sp) => sp.received_attachments(),
        None => parsed
            .attachments
            .into_iter()
            .map(|att| (att, parsed.attachments_sensitive))
            .collect(),
    };
    Some(IncomingBskyPost {
        at_uri: at_uri.to_string(),
        author_did: did.to_string(),
        at_cid: parsed.cid,
        text,
        mention_facets,
        emoji_map,
        created_at: parsed.created_at,
        actor_id: author.actor_id,
        username: author.username,
        display_name: author.display_name,
        avatar_url: author.avatar_url,
        reply_to_post_id,
        quote_of_post_id,
        attachments,
        link_card: parsed.link_card,
        claimed_ap_object_id: sp.as_ref().and_then(|sp| sp.counterpart_post_id.clone()),
        content_warning: sp.as_ref().and_then(|sp| sp.content_warning.clone()),
        poll: sp.as_ref().and_then(|sp| sp.poll.clone()),
        seiran_link_cards: sp.map(|sp| sp.link_cards).unwrap_or_default(),
        bridged_original_url: parsed.bridged_original_url,
        edited_at: parsed.edited_at,
        from_seiran,
        has_media_label,
    })
}

/// 保存済みの Bsky 投稿 `post_id` に、AppView が採用した編集 `post` を反映する。
/// AppView から取得した投稿（`edited_at` あり）だけを渡すこと。リポジトリ上の変更（Jetstream の
/// `update`）は AppView が却下することがあり、そのまま反映すると Bluesky 上の表示とずれる。
///
/// 他 seiran の投稿は `at_cid` だけを進める。レコードの `text` は Bluesky 向けに書き換えた本文
/// （CW 付きなら警告文）で、`seiranPost` は編集前のまま（変えると AppView が編集を却下する）なので、
/// 編集後の本文はどちらからも得られない。`Job::SeiranPostEditFetch` が元サーバーから取る。
pub async fn apply_bsky_edit(
    pool: &PgPool,
    post_id: i64,
    post: &IncomingBskyPost,
) -> Result<PostEditOutcome, sqlx::Error> {
    let Some(edited_at) = post.edited_at else {
        return Ok(PostEditOutcome::Ignored);
    };
    if post.from_seiran {
        return Ok(
            if post_edit::advance_at_cid(pool, post_id, &post.at_cid).await? {
                PostEditOutcome::CidAdvanced
            } else {
                PostEditOutcome::Unchanged
            },
        );
    }
    post_edit::apply_post_edit(
        pool,
        post_id,
        &PostEdit {
            edited_at,
            text: EditedText {
                body: &post.text,
                content_html: None,
                emoji_map: &post.emoji_map,
                mention_facets: Some(&post.mention_facets),
            },
            scope: EditScope::Bsky {
                at_cid: &post.at_cid,
                mark_sensitive: post.has_media_label,
            },
        },
    )
    .await
}

/// 他 seiran の投稿の編集を、元サーバーへ取りに行くジョブを積む。
pub async fn queue_seiran_edit_fetch(
    job_queue: &Arc<dyn JobQueue>,
    at_uri: &str,
) -> Result<(), String> {
    job_queue
        .enqueue(
            Job::SeiranPostEditFetch {
                at_uri: at_uri.to_string(),
            },
            priority::NORMAL,
        )
        .await
        .map_err(|e| format!("SeiranPostEditFetch enqueue失敗: {}", e))
}

/// 返信許可・引用可否をいつ取得するか。
pub enum GateFetch {
    /// 保存の中で取得する（取り込んだ投稿にすぐ返信・引用しうる経路）。
    Inline,
    /// `Job::BskyGatesFetch` に回す。PostView に threadgate が付いていれば（`threadgate_allow`）
    /// 返信制限はその場で保存し、引用可否はジョブが取るまで「制限なし」。
    Deferred { threadgate_allow: Option<JsonValue> },
}

/// `save_bsky_post` の結果。どれも `post_id` は保存済みの投稿の id。
pub enum BskyIngestOutcome {
    /// 新規にINSERTした。
    Inserted { post_id: i64 },
    /// AP側先着行との相互一致マージが成立し、INSERTしなかった（#237）。
    Merged { post_id: i64 },
    /// 既に保存済みだった。
    Duplicate { post_id: i64 },
}

impl BskyIngestOutcome {
    pub fn post_id(&self) -> i64 {
        match self {
            Self::Inserted { post_id } | Self::Merged { post_id } | Self::Duplicate { post_id } => {
                *post_id
            }
        }
    }
}

/// 準備済みの投稿を DB に保存し、コミット後のジョブ（リンクカード埋め込み解決・ブリッジ結合・
/// 返信可否取得）を積む。ローカルフォロワーへの配信・通知は呼び出し側（Jetstream）の責務。
///
/// 投稿本体と付帯情報（CW・投票、返信可否・引用可否、URLカード、ハッシュタグ、添付）は1つの
/// トランザクションで書く（`crate::repository::post_extras`）。トランザクションの前に
/// 外部への呼び出し（返信可否・引用可否の取得）を済ませ、コミットの後にジョブの積み込みを
/// 行う。`Err` のときは何も保存されていない。
pub async fn save_bsky_post(
    pool: &PgPool,
    job_queue: &Arc<dyn JobQueue>,
    http: &reqwest::Client,
    post: &IncomingBskyPost,
    gate_fetch: &GateFetch,
) -> Result<BskyIngestOutcome, sqlx::Error> {
    if let Some(post_id) = bsky_ingest::post_id_by_at_uri(pool, &post.at_uri).await? {
        return Ok(BskyIngestOutcome::Duplicate { post_id });
    }
    let post_id = generate_snowflake_id(post.created_at);

    // brid.gy(Bridgy Fed)ブリッジポスト対応（`crate::bridge_post`参照）: 元AP投稿の
    // `ap_object_id`と一致する既存行を探す。見つかれば`bridge_of_post_id`を即座に解決し、
    // 無ければ`bridged_original_uri`だけ保存する（INSERT後に`Job::FetchBridgeOriginal`を積む）。
    let bridge_of_post_id = match &post.bridged_original_url {
        Some(url) => crate::bridge_post::resolve_bridge_target(
            pool,
            url,
            crate::bridge_post::BridgeTargetProtocol::Ap,
        )
        .await
        .unwrap_or(None),
        None => None,
    };

    // 返信許可（threadgate）・引用可否（postgate）を取得する（#返信/引用グレーアウト、
    // `docs/protocols.md`参照）。HTTP 呼び出しなのでトランザクションの前に行う。取得失敗時は
    // 両方とも「制限なし」になる（誤ってボタンをグレーアウトしない）。
    let gates = match gate_fetch {
        GateFetch::Inline => {
            let (reply_allow, quote_disabled) =
                crate::atp::fetch_bsky_gates(http, &post.author_did, &post.at_uri).await;
            Some(BskyGates {
                reply_allow,
                quote_disabled,
            })
        }
        GateFetch::Deferred { threadgate_allow } => {
            threadgate_allow.clone().map(|allow| BskyGates {
                reply_allow: Some(allow),
                quote_disabled: false,
            })
        }
    };
    let extras = build_bsky_post_extras(post, gates);

    // #237 相互一致マージ判定〜INSERTまでを単一トランザクションで行う
    // （`insert_remote_with_dedup`, AP側と同じ形）。直列化はadvisory lockではなく
    // `posts`の複合UNIQUE制約（`posts_mutual_claim_key`）に委ね、違反時は
    // `retry_on_unique_violation`がトランザクションの頭からやり直す。AP側とATP側が
    // ほぼ同時に到着し双方が「まだ相手はいない」と判定してもINSERT時点で
    // 制約違反として検知でき、再試行時のSELECTは正しい最新状態を見る
    // （`docs/protocols.md` 5節参照）。
    let row = BskyPostRow {
        post_id,
        actor_id: post.actor_id,
        text: &post.text,
        at_uri: &post.at_uri,
        at_cid: &post.at_cid,
        created_at: post.created_at,
        reply_to_post_id: post.reply_to_post_id,
        mention_facets: &post.mention_facets,
        emoji_map: &post.emoji_map,
        quote_of_post_id: post.quote_of_post_id,
        claimed_ap_object_id: post.claimed_ap_object_id.as_deref(),
        bridge_of_post_id,
        bridged_original_uri: post.bridged_original_url.as_deref(),
        // 他 seiran の投稿は編集前の本文で保存し、編集は下のジョブが反映する。
        edited_at: post.edited_at.filter(|_| !post.from_seiran),
        extras: Some(&extras),
    };
    let outcome = crate::unique_retry::retry_on_unique_violation(|| {
        bsky_ingest::insert_or_merge_bsky_post(pool, &row)
    })
    .await?;

    if post.from_seiran
        && post.edited_at.is_some()
        && !matches!(outcome, InsertOrMergeOutcome::DuplicateSkipped)
    {
        if let Err(e) = queue_seiran_edit_fetch(job_queue, &post.at_uri).await {
            tracing::warn!("[BskyIngest] {}", e);
        }
    }

    match outcome {
        InsertOrMergeOutcome::Merged {
            post_id: merged_post_id,
        } => {
            tracing::info!(
                "[BskyIngest] seiranPostマージ成立（ATP側更新）、INSERTはスキップ: at_uri={} → post_id={}",
                post.at_uri,
                merged_post_id
            );
            Ok(BskyIngestOutcome::Merged {
                post_id: merged_post_id,
            })
        }
        InsertOrMergeOutcome::DuplicateSkipped => {
            tracing::warn!("[BskyIngest] 重複スキップ: {}", post.at_uri);
            // 並行競合で先に作成した側が保存済み。確定した id を引き直す。
            let existing = bsky_ingest::post_id_by_at_uri(pool, &post.at_uri)
                .await?
                .ok_or(sqlx::Error::RowNotFound)?;
            Ok(BskyIngestOutcome::Duplicate { post_id: existing })
        }
        InsertOrMergeOutcome::Inserted => {
            tracing::info!("[BskyIngest] 保存完了: {}", post.at_uri);
            queue_bsky_link_card_embed(job_queue, post, post_id).await;
            link_bsky_bridge_posts(pool, job_queue, post, post_id, bridge_of_post_id).await;
            if matches!(gate_fetch, GateFetch::Deferred { .. }) {
                queue_bsky_gates_fetch(job_queue, post, post_id).await;
            }
            Ok(BskyIngestOutcome::Inserted { post_id })
        }
    }
}

/// Bsky の URL カード（external embed）を保存するか。`seiranPost.linkCards[]` があればそちらを
/// 使い、投票付き投稿では保存しない。
///
/// `poll.is_none()`ガード: Bskyの埋め込み枠は1投稿につき1つしか無く、投票
/// （`poll`）付き投稿をBskyへ配信する際は`resolve_poll_embed`が「自分自身の
/// URL＋選択肢の箇条書きdescription」という投票の代替表現を`external` embed
/// として自動生成する（Bskyに投票型が無いため）。このガードが無いと、
/// ATP経由でのみ受信した投票付き投稿（`seiranPost.linkCards[]`は当然空）で、
/// この投票の代替表現を本物のリンクカードと誤認して保存してしまい、本来の
/// 投票ウィジェットとは別に同じ選択肢を並べただけの余計なカードが表示される
/// （AP受信側`note_save.rs`は本文URL抽出方式のためこの問題が無い）。
fn bsky_link_card_to_store(post: &IncomingBskyPost) -> Option<&ParsedLinkCard> {
    if !post.seiran_link_cards.is_empty() || post.poll.is_some() {
        return None;
    }
    post.link_card.as_ref()
}

/// 投稿本体と同じトランザクションで書く付帯情報を組み立てる。SQLもHTTPも発行しない。
fn build_bsky_post_extras(post: &IncomingBskyPost, gates: Option<BskyGates>) -> PostExtras {
    // seiranPost拡張オブジェクト（#237）のCW・投票をposts.content_warning/pollへ反映する。
    let content_metadata =
        (post.content_warning.is_some() || post.poll.is_some()).then(|| ContentMetadata {
            content_warning: post.content_warning.clone(),
            poll: post.poll.clone(),
        });
    // URLカード。`seiranPost.linkCards[]`があれば送信側が既に申告したtitle/description/
    // thumbnailUrlをそのまま反映する（AP受信側と共通のロジック、#237）。無ければBskyの
    // external embed（常に最大1件、position=0固定）。
    let link_cards = if post.seiran_link_cards.is_empty() {
        bsky_link_card_to_store(post)
            .map(|card| NewLinkCardInput {
                url: card.url.clone(),
                title: card.title.clone(),
                description: card.description.clone(),
                thumbnail_url: card.thumbnail_url.clone(),
            })
            .into_iter()
            .collect()
    } else {
        link_cards_from_seiran_post(&post.seiran_link_cards)
    };
    PostExtras {
        content_metadata,
        hashtag_text: Some(post.text.clone()),
        attachments: attachments_from_parsed(&post.attachments),
        link_cards,
        bsky_gates: gates,
    }
}

/// Bsky の URL カードを保存したなら、埋め込みプレーヤーのiframe src（oEmbed discovery）の解決を
/// `Job::LinkCardEmbedResolve`へ委ねる（Bskyのexternal embedにはiframe情報が無いため）。
/// `seiranPost.linkCards[]`由来のカードは`embed_src`を設計上NULLのまま（送信側の申告を信用
/// しない方針）にするので積まない。コミットの後に呼ぶ。
async fn queue_bsky_link_card_embed(
    job_queue: &Arc<dyn JobQueue>,
    post: &IncomingBskyPost,
    post_id: i64,
) {
    let Some(card) = bsky_link_card_to_store(post) else {
        return;
    };
    if let Err(e) = job_queue
        .enqueue(
            Job::LinkCardEmbedResolve {
                post_id,
                position: 0,
                url: card.url.clone(),
            },
            priority::LOW,
        )
        .await
    {
        tracing::error!("[BskyIngest] LinkCardEmbedResolve enqueue失敗: {}", e);
    }
}

/// 返信許可・引用可否の取得を後追いのジョブへ回す（`GateFetch::Deferred`）。
async fn queue_bsky_gates_fetch(
    job_queue: &Arc<dyn JobQueue>,
    post: &IncomingBskyPost,
    post_id: i64,
) {
    if let Err(e) = job_queue
        .enqueue(
            Job::BskyGatesFetch {
                post_id,
                author_did: post.author_did.clone(),
                at_uri: post.at_uri.clone(),
            },
            priority::NORMAL,
        )
        .await
    {
        tracing::error!("[BskyIngest] BskyGatesFetch enqueue失敗: {}", e);
    }
}

/// ブリッジポスト処理（`crate::bridge_post`参照）: この投稿がブリッジポストなら元ポストとの
/// 相互参照を張り（元ポスト未取り込みなら取得ジョブを積む）、この投稿を待っている未解決
/// ブリッジポストがあれば結合する。
async fn link_bsky_bridge_posts(
    pool: &PgPool,
    job_queue: &Arc<dyn JobQueue>,
    post: &IncomingBskyPost,
    post_id: i64,
    bridge_of_post_id: Option<i64>,
) {
    if let Some(url) = &post.bridged_original_url {
        match bridge_of_post_id {
            Some(original_id) => {
                if let Err(e) = crate::bridge_post::set_original_bridge_pointer(
                    pool,
                    original_id,
                    post_id,
                    crate::bridge_post::BridgeTargetProtocol::Atp,
                )
                .await
                {
                    tracing::warn!("[BskyIngest] 元ポストへのブリッジ逆参照更新に失敗: {}", e);
                }
            }
            None => {
                if let Err(e) = job_queue
                    .enqueue(
                        Job::FetchBridgeOriginal {
                            bridge_post_id: post_id,
                            target_uri: url.clone(),
                            protocol: "ap".to_string(),
                        },
                        priority::NORMAL,
                    )
                    .await
                {
                    tracing::warn!("[BskyIngest] FetchBridgeOriginalの積み込みに失敗: {}", e);
                }
            }
        }
    }
    // 受動的リンク: このATP投稿自身（at_uri）を待っている未解決ブリッジポストが
    // 無いか確認し、あれば結合する（安全網）。
    if let Err(e) = crate::bridge_post::link_pending_bridges_for_new_original(
        pool,
        post_id,
        None,
        Some(&post.at_uri),
    )
    .await
    {
        tracing::warn!(
            "[BskyIngest] 待機中ブリッジポストの結合チェックに失敗: {}",
            e
        );
    }
}
