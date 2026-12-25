use super::content::{
    escape_html_text, strip_quote_fallback_line_html, strip_quote_fallback_line_html_leading,
    strip_quote_inline_paragraph_html,
};
use super::emoji::{
    ap_tag_values, has_same_origin, has_unresolved_emoji_shortcodes, record_remote_emojis,
    resolve_emoji_map_with_fallback,
};
use super::note_input::{
    detect_loopback_post_id, extract_ap_quote_uri, extract_bridge_target_at_uri,
    guess_attachment_mime_type, normalize_ap_poll, primary_ap_note_url,
    resolve_bridge_duplicate_post_id, strip_quote_fallback_line, strip_quote_fallback_line_leading,
};
use super::reference::{resolve_ref, system_signing_key, ReferenceResolutionMode};
use super::*;
use crate::repository::emoji::with_poll_option_names;

/// `save_ap_note_core`が新規INSERTした場合の結果。呼び出し側固有の後処理
/// （通知生成はCreate直接受信のみ）に必要な値だけを束ねる。
pub(crate) struct SavedApNote {
    pub post_id: i64,
    pub note_id: String,
    pub remote: RemoteActorInfo,
    pub body: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub emoji_map: serde_json::Value,
    pub visibility: &'static str,
    pub reply_to_post_id: Option<i64>,
    pub quote_of_post_id: Option<i64>,
    pub recipient_actor_ids: Vec<i64>,
    /// 絵文字tag補完後の最終tag配列。メンション通知先解決（Create直接受信のみ）に使う。
    pub tags: Vec<serde_json::Value>,
    pub parent_original_post_id: Option<i64>,
}

/// `save_ap_note_core`が投稿として受け入れる AP オブジェクト型か判定する。
/// `Article`はMastodon系ブログプラグイン（WriteFreely/Plume/Ghost等）やbridgy-fedの
/// Webブリッジ（非フェディバース由来サイトのAP化）が使う型。既にfeatured collection側
/// （`ap::outbox::extract_note_flexible`）ではNoteと同列に扱っているため、ここでも
/// 同じ扱いにする。`Article`の`name`（タイトル）は`prepend_article_title`が本文の先頭へ
/// 見出しとして反映する。
fn is_supported_note_type(note_type: Option<&str>) -> bool {
    matches!(note_type, Some("Note") | Some("Question") | Some("Article"))
}

/// `Article`（bridgy-fed Webブリッジ等）の`name`（タイトル）を、本文の先頭に見出しとして
/// 追加する。`Note`/`Question`など`name`を意味のあるタイトルとして使わない型、および
/// `name`が無い/空文字の場合は何もしない。
///
/// `content_html_sanitized`は`sanitize_ap_content_html`で既にサニタイズ済みの値を渡すこと
/// （ここでのタイトル埋め込みはそれより後段のため、`escape_html_text`で自前エスケープする。
/// `sanitize_ap_content_html`の許可タグに`h3`を追加済み——このタイトルをHTMLとして
/// 再度その関数に通すことはしないため、ここで安全な形にしておく必要がある）。
fn prepend_article_title(
    note: &serde_json::Value,
    content_html_sanitized: String,
    body: String,
) -> (String, String) {
    let title = (note["type"].as_str() == Some("Article"))
        .then(|| note["name"].as_str())
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(title) = title else {
        return (content_html_sanitized, body);
    };
    let html = format!(
        "<h3>{}</h3>{}",
        escape_html_text(title),
        content_html_sanitized
    );
    let text = format!("{}\n\n{}", title, body);
    (html, text)
}

/// 取得済みの Note 群（アウトボックス・featured collection）を、Create 受信と同じ
/// `save_ap_note_core` で保存し、保存した（既にあったものを含む）投稿の id を返す。
/// `seiranPost`（本文・リンクカード・添付・CW 等）の解釈も、取得経路にかかわらずここで
/// 1 か所に揃う。`actor_uri` は取得元アクター（`attributedTo` ではなく、取得元を信頼する）。
/// 保存に失敗したノートはログに残して飛ばす。
pub async fn save_fetched_notes(
    notes: &[serde_json::Value],
    actor_uri: &str,
    inbox: &InboxContext,
    ap_client: &ApClient,
) -> Vec<i64> {
    let mut post_ids = Vec::with_capacity(notes.len());
    for note in notes {
        match save_ap_note_core(
            note,
            actor_uri,
            inbox,
            ap_client,
            ReferenceResolutionMode::DbOnly,
        )
        .await
        {
            Ok(SaveApNoteOutcome::Inserted(saved)) => post_ids.push(saved.post_id),
            Ok(SaveApNoteOutcome::AlreadyExists { post_id }) => post_ids.push(post_id),
            Err(e) => tracing::error!("[NoteSave] 取得済みNoteの保存失敗（スキップ）: {}", e),
        }
    }
    post_ids
}

/// `save_ap_note_core`の結果。
pub(crate) enum SaveApNoteOutcome {
    /// 新規にINSERTした。
    Inserted(Box<SavedApNote>),
    /// 既にDBに存在した（ap_object_id重複／seiran_uuidマージ／ループバック検知のいずれか）ため
    /// 新規INSERTを行わなかった。呼び出し側は通知・配信を行わず、この post_id をそのまま使う。
    AlreadyExists { post_id: i64 },
}

/// AP Note/Questionをpostsテーブルへ保存する唯一の共通処理。Create直接受信
/// （`handle_create_note`）・参照解決経由（`save_fetched_remote_note`、リプライ先/引用元/
/// リポスト対象の1段階フェッチ）のどちらから呼ばれても、アクター解決／絵文字解決／
/// 引用・リプライ参照解決／可視性判定／（`OneHopFetch`時のみ）DM宛先・スレッド起点解決／
/// seiran_uuidマージ／ループバック・ブリッジ重複検知／DB挿入／メタデータ更新／
/// ハッシュタグリンク／OGPリンクカードのenqueue／添付メディア保存を必ず同じ手順で実行する。
/// 通知生成・WebSocket配信は呼び出し側の責務（Create直接受信でのみ行う）。
pub(crate) async fn save_ap_note_core(
    note: &serde_json::Value,
    actor_uri: &str,
    inbox: &InboxContext,
    ap_client: &ApClient,
    ref_mode: ReferenceResolutionMode,
) -> Result<SaveApNoteOutcome, String> {
    if !is_supported_note_type(note["type"].as_str()) {
        return Err(format!(
            "フェッチしたオブジェクトが Note ではありません: type={:?}",
            note["type"]
        ));
    }
    let note_id = note["id"]
        .as_str()
        .ok_or("Note に id がありません")?
        .to_string();

    // 同一Noteの再処理では投稿本体だけでなく引用・返信・メンション通知も二重生成しない。
    // insert_remote_with_dedupのON CONFLICTより前に終了する。
    if let Some(existing) = inbox
        .post_repo
        .find_id_by_ap_or_at_uri(&note_id)
        .await
        .map_err(|e| format!("重複チェック失敗: {}", e))?
    {
        return Ok(SaveApNoteOutcome::AlreadyExists { post_id: existing });
    }

    let published = note["published"].as_str().unwrap_or("");

    // 公開日時を parse して snowflake ID を生成
    let created_at = published
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap_or_else(|_| chrono::Utc::now());
    let post_id = generate_snowflake_id(created_at);

    // リモートアクターを解決・upsert（未登録なら作成）
    let remote = upsert_remote_fedi_actor(inbox, ap_client, actor_uri).await?;
    let actor_id = remote.actor_id;

    let NoteContent {
        seiran_post_ext,
        tags,
        body,
        content_html,
        emoji_map,
        quote_uri: _,
        quote_of_post_id,
        quote_of_ap_uri,
        quote_of_ref_status,
    } = resolve_note_content(
        note,
        &note_id,
        actor_uri,
        &remote.domain,
        ref_mode,
        inbox,
        ap_client,
    )
    .await;
    // to/cc から可視性を判定（#配送先・可視性アイコン追加）。seiranPostがあれば申告された
    // 可視性で上書きする（不明な値ならAP標準の判定を使う）。
    let to_list = as_string_list(&note["to"]);
    let visibility = resolve_note_visibility(note, &to_list, seiran_post_ext.as_ref());

    // AP inReplyTo からローカルの reply_to_post_id を解決する（direct（DM）の
    // スレッド起点伝播に必須）。
    let (reply_to_post_id, reply_to_ap_uri, reply_to_ref_status) =
        resolve_ref(ref_mode, note["inReplyTo"].as_str(), inbox, ap_client)
            .await
            .into_parts();

    // DM（visibility="direct"）の宛先・スレッド起点解決。`OneHopFetch`（＝トップレベル
    // 受信）の時だけ行う。参照解決経由（`DbOnly`）でフェッチしたNoteは実際にはinboxへ
    // 配送されていないため、DM宛先情報を信頼してはならない（意図的に常にスキップ）。
    let dm = if ref_mode == ReferenceResolutionMode::OneHopFetch && visibility == "direct" {
        resolve_dm_addressing(
            inbox,
            actor_uri,
            actor_id,
            post_id,
            reply_to_post_id,
            &to_list,
        )
        .await?
    } else {
        DmAddressing::default()
    };
    let DmAddressing {
        thread_root_post_id,
        recipient_actor_ids,
        remote_recipient_uris,
    } = dm;

    // シナリオ2: 他seiranサーバー間マージ（#237、相互一致方式）。
    // `seiranPost.counterpartPostId`（ATP側の真正なat_uri申告）がある場合のみ、
    // `insert_remote_with_dedup`へ`claimed_at_uri`として渡す。実際の相互一致判定
    // （advisory lock・既存行の逆申告確認・投稿者一貫性チェック）はそちら側
    // （`repository::post::insert_remote_with_dedup`）が担う。旧`seiran_post_uuid`方式
    // （内部限定UUIDの単純一致のみで投稿者確認が無く、他人の投稿を乗っ取れる欠陥があった）
    // はこの方式に置き換えられ廃止した。
    let claimed_at_uri = seiran_post_ext
        .as_ref()
        .and_then(|sp| sp.counterpart_post_id.as_deref());
    let seiran_uuid: Option<&str> = None;

    let note_url = primary_ap_note_url(note);

    // シナリオ1: ループバックは既存のローカル投稿の重複でしかないため、新規INSERTせず無視する。
    if let Some(existing_id) = detect_loopback_post_id(inbox, &note_id, &note_url) {
        tracing::warn!(
            "[NoteSave] ループバック検知、INSERTをスキップ: note_id={} → 既存post_id={}",
            note_id,
            existing_id
        );
        return Ok(SaveApNoteOutcome::AlreadyExists {
            post_id: existing_id,
        });
    }

    let parent_original_post_id = resolve_bridge_duplicate_post_id(inbox, &note_url).await;

    let (bridge_target_at_uri, bridge_of_post_id) = resolve_bridge_original(inbox, note).await;

    // 付帯情報（CW・アンケート、ハッシュタグ、seiranPostのURLカード、添付）は投稿本体と同じ
    // トランザクションで書く（`crate::repository::post_extras`）。ここまでで外部への呼び出し
    // （アクター・参照・絵文字の解決）は済んでおり、トランザクションの中ではSQLしか発行しない。
    let extras = build_note_extras(note, &body, seiran_post_ext.as_ref());

    // posts テーブルに挿入（ap_object_id 重複はスキップ、claimed_at_uriがあれば
    // #237相互一致マージを試みる。旧seiran_uuidは常にNone、詳細は上記コメント参照）。
    inbox
        .post_repo
        .insert_remote_with_dedup(InsertRemoteWithDedupParams {
            id: post_id,
            actor_id,
            body: &body,
            content_html: content_html.as_deref(),
            ap_object_id: &note_id,
            seiran_uuid,
            parent_original_post_id,
            created_at,
            emoji_map: &emoji_map,
            visibility,
            reply_to_post_id,
            reply_to_ap_uri: reply_to_ap_uri.as_deref(),
            reply_to_ref_status: reply_to_ref_status.map(RefStatus::as_db_str),
            thread_root_post_id,
            recipient_actor_ids: &recipient_actor_ids,
            quote_of_post_id,
            quote_of_ap_uri: quote_of_ap_uri.as_deref(),
            quote_of_ref_status: quote_of_ref_status.map(RefStatus::as_db_str),
            claimed_at_uri,
            bridge_of_post_id,
            bridged_original_uri: bridge_target_at_uri.as_deref(),
            edited_at: note_updated_at(note).filter(|updated| *updated > created_at),
            extras: Some(&extras),
        })
        .await
        .map_err(|e| format!("posts INSERT エラー: {}", e))?;

    // ON CONFLICTで既存行だった場合を含め、DB上の真のidを取得する（自前生成idが
    // 実在しない行を指してしまう事故を防ぐ）。
    let post_id = inbox
        .post_repo
        .find_id_by_ap_or_at_uri(&note_id)
        .await
        .map_err(|e| format!("posts id 取得エラー: {}", e))?
        .ok_or_else(|| format!("posts id 取得エラー: {} が見つかりません", note_id))?;

    // 編集済みの他 seiran の投稿: 過去の版を保存する。ATP 側から届いていた行へマージされた場合は、
    // その行の本文も編集後のものにする。
    if let Some(sp) = &seiran_post_ext {
        super::update::apply_seiran_note_edit(note, sp, post_id, inbox).await?;
    }

    enqueue_remote_dm_recipients(inbox, post_id, &remote_recipient_uris).await;
    link_bridge_posts(
        inbox,
        post_id,
        &note_id,
        bridge_target_at_uri.as_deref(),
        bridge_of_post_id,
    )
    .await;
    // URLカードのOGP取得はジョブへ委ねる（コミット後に積む。seiranPostの申告済みカードは
    // 上のトランザクションで保存済み）。OGP取得ジョブはoEmbed discoveryによる埋め込み
    // プレーヤー解決も行う。`Article`（bridgy-fed Webブリッジ等、#242）はNoteと異なり
    // 元記事そのものに価値があるため、本文中リンクの有無に関わらず自身の`id`（ap_object_id）
    // も常にカード化候補へ加える（タイムライン上からでも元記事へジャンプできるように）。
    if extras.link_cards.is_empty() {
        queue_link_cards_for_post(&inbox.queue, post_id, &body, article_url_of(note)).await;
    }

    Ok(SaveApNoteOutcome::Inserted(Box::new(SavedApNote {
        post_id,
        note_id,
        remote,
        body,
        created_at,
        emoji_map,
        visibility,
        reply_to_post_id,
        quote_of_post_id,
        recipient_actor_ids,
        tags,
        parent_original_post_id,
    })))
}

/// カードの先頭に必ず加える記事自身の URL（`Article` だけ）。
pub(super) fn article_url_of(note: &serde_json::Value) -> Option<&str> {
    (note["type"].as_str() == Some("Article"))
        .then(|| note["id"].as_str())
        .flatten()
}

/// Note の `updated`（最後に編集された日時）。
///
/// 送信側の時計が進んでいると、以後の正しい編集まで「古い」と扱ってしまうので、現在時刻で頭打ちに
/// する。
pub(super) fn note_updated_at(note: &serde_json::Value) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::SubsecRound;
    note["updated"]
        .as_str()
        .and_then(|s| s.parse::<chrono::DateTime<chrono::Utc>>().ok())
        // DB の精度（マイクロ秒）に揃え、保存した値と同じ版かを比べられるようにする。
        .map(|updated| updated.min(chrono::Utc::now()).trunc_subsecs(6))
}

/// Note の内容を保存できる形にしたもの（`resolve_note_content`）。
pub(super) struct NoteContent {
    /// `seiranPost`拡張オブジェクト（#237）。
    pub seiran_post_ext: Option<crate::seiran_post::SeiranPost>,
    /// 絵文字tag補完後の最終tag配列。
    pub tags: Vec<serde_json::Value>,
    pub body: String,
    pub content_html: Option<String>,
    pub emoji_map: serde_json::Value,
    pub quote_uri: Option<String>,
    pub quote_of_post_id: Option<i64>,
    pub quote_of_ap_uri: Option<String>,
    pub quote_of_ref_status: Option<RefStatus>,
}

/// Note の本文・絵文字・引用元を解決する。新規の保存と編集の反映（`update.rs`）が共有する。
/// `seiranPost` があれば本文・絵文字マップは標準フィールドの変換結果ではなくそちらを使う
/// （Single Source of Truth、`docs/protocols.md` 5節）。
pub(super) async fn resolve_note_content(
    note: &serde_json::Value,
    note_id: &str,
    actor_uri: &str,
    author_domain: &str,
    ref_mode: ReferenceResolutionMode,
    inbox: &InboxContext,
    ap_client: &ApClient,
) -> NoteContent {
    let seiran_post_ext = crate::seiran_post::SeiranPost::extract(note);
    let content =
        convert_note_content(note, note_id, actor_uri, author_domain, inbox, ap_client).await;
    let quote_uri = extract_ap_quote_uri(note, &content.tags);
    let (quote_of_post_id, quote_of_ap_uri, quote_of_ref_status, content) =
        resolve_quote_and_strip_fallback(quote_uri.as_deref(), content, ref_mode, inbox, ap_client)
            .await;
    let ConvertedNoteContent {
        tags,
        body,
        content_html_sanitized,
        emoji_map,
    } = content;
    let (content_html_sanitized, body) = prepend_article_title(note, content_html_sanitized, body);
    let (body, content_html, emoji_map) = match &seiran_post_ext {
        Some(sp) => (sp.body.clone(), None, sp.emoji_map.clone()),
        None => (body, Some(content_html_sanitized), emoji_map),
    };
    NoteContent {
        seiran_post_ext,
        tags,
        body,
        content_html,
        emoji_map,
        quote_uri,
        quote_of_post_id,
        quote_of_ap_uri,
        quote_of_ref_status,
    }
}

/// AP Note の本文を変換した結果（`convert_note_content`）。
struct ConvertedNoteContent {
    /// 絵文字tag補完後の最終tag配列。
    tags: Vec<serde_json::Value>,
    /// Markdownリンク記法を含むプレーンテキスト本文。
    body: String,
    /// seiran Web UI でのリッチ表示用にサニタイズしたHTML。
    content_html_sanitized: String,
    emoji_map: serde_json::Value,
}

/// AP Note の`content`を本文（Markdown）とサニタイズ済みHTMLへ変換し、カスタム絵文字を解決する。
async fn convert_note_content(
    note: &serde_json::Value,
    note_id: &str,
    actor_uri: &str,
    author_domain: &str,
    inbox: &InboxContext,
    ap_client: &ApClient,
) -> ConvertedNoteContent {
    let content_html = note["content"].as_str().unwrap_or("").to_string();
    let mut tags = ap_tag_values(note);

    // kmyblue系は`<p class="quote-inline">RE: <a>URL</a></p>`を本文の**先頭**（Fedibird/
    // Misskeyが本文末尾に付ける`RE:`/`QT:`行とは逆の位置）に自動挿入する（実例:
    // kblue.10rino.net等）。`class`属性は`sanitize_ap_content_html`が全タグから剥がすため、
    // Markdown化・サニタイズより前の生HTMLの段階で検出・除去する。tag補完前の`tags`で
    // 十分（`quote`/`_misskey_quote`/`quoteUri`はNote直下フィールドでtag補完の対象外）。
    let early_quote_uri = extract_ap_quote_uri(note, &tags);
    let content_html_pre = early_quote_uri
        .as_deref()
        .and_then(|uri| {
            // 第一候補: `class="quote-inline"`（Mastodon/kmyblue系の標準的なマーカー）。
            // 第二候補: classが無い場合でも、先頭ブロックがテキストベースで
            // `RE:`/`QT:`フォールバックと判定できれば除去する。
            strip_quote_inline_paragraph_html(&content_html, uri).or_else(|| {
                let leading = strip_quote_fallback_line_html_leading(&content_html, uri);
                (leading != content_html).then_some(leading)
            })
        })
        .unwrap_or_else(|| content_html.clone());

    // HTML タグを除去して本文を得る（<a href> はリンクとして保持し、Markdownリンク記法
    // `[text](url)` に変換する。メンションは `@user@host` のプレーンテキストに正規化）。
    let mut body = ap_content_to_markdown_body(&content_html_pre, &tags, author_domain);
    // seiran Web UI でのリッチ表示用（`<blockquote>`/`<ruby>`等の構造保持、#233）。
    // `body`とは別に、意味的構造をクレンジングして保持したHTMLを`content_html`列に持つ。
    let mut content_html_sanitized =
        sanitize_ap_content_html(&content_html_pre, &tags, author_domain);
    // リレー実装によっては、配送する Create の埋め込み Note から Emoji tag を
    // 省略する一方、object.id の正規 Note には完全な tag を載せる。本文に未解決の
    // shortcode がある場合だけ正規 Note を取得し、欠落した tag を補完する。
    // object.id は外部入力なので、解決済み投稿者actorと同一originの場合だけ取得する。
    // アンケート選択肢中のショートコードも本文と同様に解決する。
    let emoji_source = with_poll_option_names(&body, normalize_ap_poll(note).as_ref());
    if has_unresolved_emoji_shortcodes(&tags, &emoji_source) && has_same_origin(note_id, actor_uri)
    {
        let signing_key = system_signing_key(inbox);
        match ap_client
            .fetch_object(note_id, (&signing_key.0, &signing_key.1))
            .await
        {
            Ok(canonical_note) => {
                for tag in ap_tag_values(&canonical_note) {
                    if !tags.contains(&tag) {
                        tags.push(tag);
                    }
                }
                body = ap_content_to_markdown_body(&content_html_pre, &tags, author_domain);
                content_html_sanitized =
                    sanitize_ap_content_html(&content_html_pre, &tags, author_domain);
            }
            Err(error) => {
                tracing::warn!(
                    "[NoteSave] 正規Noteからの絵文字tag補完失敗 note_id={}: {}",
                    note_id,
                    error
                );
            }
        }
    }
    // 本文中のカスタム絵文字（`:shortcode:`）→画像URLマップ（AP Note の tag 配列由来）。
    record_remote_emojis(inbox, author_domain, &tags).await;
    let emoji_map =
        resolve_emoji_map_with_fallback(inbox, author_domain, &tags, &emoji_source).await;
    ConvertedNoteContent {
        tags,
        body,
        content_html_sanitized,
        emoji_map,
    }
}

/// 引用URIの解決（#116）と、本文からの`RE:`/`QT:`フォールバック行の除去。
/// `OneHopFetch`ならDBに無ければ1段階だけフェッチを試みる（#231）。取得できた場合、
/// Misskey/Fedibirdが本文末尾に自動付加する`RE:`/`QT:`フォールバック行（引用URIと同じURLを
/// 指す）を本文から取り除く。kmyblueの先頭`quote-inline`段落は`convert_note_content`で既に
/// 除去済みのため、ここでは除去し損ねた場合（`class`が付かない・末尾に来るkmyblueの別表記等）
/// のフォールバックとして働く。tag補完後の最終`tags`から抽出した`quote_uri`を渡すこと。
async fn resolve_quote_and_strip_fallback(
    quote_uri: Option<&str>,
    mut content: ConvertedNoteContent,
    ref_mode: ReferenceResolutionMode,
    inbox: &InboxContext,
    ap_client: &ApClient,
) -> (
    Option<i64>,
    Option<String>,
    Option<RefStatus>,
    ConvertedNoteContent,
) {
    let (quote_of_post_id, quote_of_ap_uri, quote_of_ref_status) =
        resolve_ref(ref_mode, quote_uri, inbox, ap_client)
            .await
            .into_parts();
    if let Some(uri) = quote_uri {
        // 末尾（Fedibird/Misskey）と先頭（kmyblue）の両方を確認する。先頭段落を除去できて
        // いれば、ここでの先頭側呼び出しは通常no-opになる保険。
        content.body = strip_quote_fallback_line(&content.body, uri);
        content.body = strip_quote_fallback_line_leading(&content.body, uri);
        content.content_html_sanitized =
            strip_quote_fallback_line_html(&content.content_html_sanitized, uri);
        content.content_html_sanitized =
            strip_quote_fallback_line_html_leading(&content.content_html_sanitized, uri);
    }
    (
        quote_of_post_id,
        quote_of_ap_uri,
        quote_of_ref_status,
        content,
    )
}

/// to/cc から可視性を判定し、seiranPostがあれば申告された可視性で上書きする
/// （不明な値ならAP標準の判定を使う）。
fn resolve_note_visibility(
    note: &serde_json::Value,
    to_list: &[String],
    seiran_post_ext: Option<&crate::seiran_post::SeiranPost>,
) -> &'static str {
    let visibility = classify_ap_visibility(to_list, &as_string_list(&note["cc"]));
    seiran_post_ext
        .and_then(|sp| match sp.visibility.as_str() {
            "public" => Some("public"),
            "unlisted" => Some("unlisted"),
            "followers_only" => Some("followers_only"),
            "direct" => Some("direct"),
            _ => None,
        })
        .unwrap_or(visibility)
}

/// DM（direct）の宛先・スレッド起点（`resolve_dm_addressing`）。DM以外は全て空。
#[derive(Default)]
struct DmAddressing {
    thread_root_post_id: Option<i64>,
    /// ローカルの宛先（即座に解決）。
    recipient_actor_ids: Vec<i64>,
    /// リモートの宛先URI（INSERT後に`DmRecipientResolve`ジョブで解決する）。
    remote_recipient_uris: Vec<String>,
}

/// 受信した DM の宛先・スレッド起点を解決する。リプライ先が他人同士の DM なら拒否する。
async fn resolve_dm_addressing(
    inbox: &InboxContext,
    actor_uri: &str,
    actor_id: i64,
    post_id: i64,
    reply_to_post_id: Option<i64>,
    to_list: &[String],
) -> Result<DmAddressing, String> {
    // リプライ先が direct（DM）の場合、送信元アクターがその DM の当事者
    // （投稿者本人 or post_recipients の宛先）でなければ拒否する。ここを
    // 確認せずに受理すると、リモートの送信元がinReplyTo/toを自由に申告できる
    // ことを悪用し、無関係な第三者が他人同士のDMスレッドへ thread_root_post_id
    // 経由で紛れ込める（当事者側のDM画面にまで表示されてしまう）。
    if let Some(parent_id) = reply_to_post_id {
        if let Ok(Some(m)) = inbox.post_repo.find_delivery_meta(parent_id).await {
            if m.visibility == "direct" {
                let authorized = crate::repository::post::direct_post_visible_to(
                    &inbox.db_pool,
                    actor_id,
                    m.actor_id,
                    parent_id,
                )
                .await
                .unwrap_or(false);
                if !authorized {
                    return Err(format!(
                        "direct投稿へのリプライ拒否: actor_id={} は親投稿{}の当事者ではありません",
                        actor_id, parent_id
                    ));
                }
            }
        }
    }

    let parent_thread_root = match reply_to_post_id {
        Some(parent_id) => inbox
            .post_repo
            .find_delivery_meta(parent_id)
            .await
            .ok()
            .flatten()
            .and_then(|m| {
                if m.visibility == "direct" {
                    m.thread_root_post_id
                } else {
                    None
                }
            }),
        None => None,
    };
    let thread_root = parent_thread_root.unwrap_or(post_id);

    // ローカルユーザーの `actors.ap_uri` は登録時に設定されない（都度
    // `https://{local_domain}/users/{username}` として動的組み立てされる）ため
    // `find_by_ap_uri` では引っかからない。`extract_local_username` で
    // ホスト名まで含めて自ドメインのURIか検証してから解決する（末尾セグメント
    // だけを見ると、リモートの同名ユーザー宛のDMをローカルの同名ユーザー宛だと
    // 誤認してしまう）。
    let mut recipients = Vec::new();
    // ローカル宛先はここで即座に解決するが、リモート宛先（3人以上の会話に
    // 混じるリモートユーザー等）は都度フェッチが必要になり受信処理をブロック
    // したくないため、`DmRecipientResolve`ジョブへ回す（宛先表示、
    // `docs/ui_spec.md` 2.5節）。送信者自身のURIは宛先ではないため除外。
    let mut remote_uris = Vec::new();
    for uri in to_list {
        let Some(local_username) = crate::ap::extract_local_username(uri, &inbox.local_domain)
        else {
            if uri != actor_uri {
                remote_uris.push(uri.clone());
            }
            continue;
        };
        if let Ok(Some(actor)) = inbox
            .actor_repo
            .find_by_username_domain(local_username, &inbox.local_domain)
            .await
        {
            if actor.actor_type == "local" {
                recipients.push(actor.id);
            }
        }
    }
    Ok(DmAddressing {
        thread_root_post_id: Some(thread_root),
        recipient_actor_ids: recipients,
        remote_recipient_uris: remote_uris,
    })
}

/// ブリッジポスト検出（brid.gy等がATP原本をAPへ自動ブリッジしたコピー、`crate::bridge_post`
/// 参照）。元ポストが既にDBにあれば`bridge_of_post_id`を即座に解決し、無ければ
/// `bridged_original_uri`だけ保存してINSERT後に`Job::FetchBridgeOriginal`を積む。
/// 戻り値:（ブリッジ元のAT URI, 解決済みの元ポストid）。
async fn resolve_bridge_original(
    inbox: &InboxContext,
    note: &serde_json::Value,
) -> (Option<String>, Option<i64>) {
    let bridge_target_at_uri = extract_bridge_target_at_uri(note);
    let bridge_of_post_id = match &bridge_target_at_uri {
        Some(at_uri) => crate::bridge_post::resolve_bridge_target(
            &inbox.db_pool,
            at_uri,
            crate::bridge_post::BridgeTargetProtocol::Atp,
        )
        .await
        .unwrap_or(None),
        None => None,
    };
    (bridge_target_at_uri, bridge_of_post_id)
}

/// DM宛先のうちリモート分の解決ジョブを積む。posts行が確定した後でないと
/// `post_recipients`のFK制約に違反するため、INSERT後に呼ぶ。
async fn enqueue_remote_dm_recipients(inbox: &InboxContext, post_id: i64, uris: &[String]) {
    for uri in uris {
        if let Err(e) = inbox
            .queue
            .enqueue(
                Job::DmRecipientResolve {
                    post_id,
                    uri: uri.clone(),
                },
                priority::LOW,
            )
            .await
        {
            tracing::warn!("[NoteSave] DmRecipientResolveの積み込みに失敗: {}", e);
        }
    }
}

/// ブリッジポスト関連の結合（`crate::bridge_post`参照）: このNoteがブリッジポストなら元ポスト
/// との相互参照を張り（元ポスト未取り込みなら取得ジョブを積む）、このNote自身を待っている
/// 未解決ブリッジポストがあれば結合する。
async fn link_bridge_posts(
    inbox: &InboxContext,
    post_id: i64,
    note_id: &str,
    bridge_target_at_uri: Option<&str>,
    bridge_of_post_id: Option<i64>,
) {
    // ブリッジポスト処理（`crate::bridge_post`参照）。
    if let Some(at_uri) = bridge_target_at_uri {
        match bridge_of_post_id {
            // 元ポストが既に解決済み: 元ポスト側の逆参照(ap_bridge_post_id)を更新する。
            Some(original_id) => {
                if let Err(e) = crate::bridge_post::set_original_bridge_pointer(
                    &inbox.db_pool,
                    original_id,
                    post_id,
                    crate::bridge_post::BridgeTargetProtocol::Ap,
                )
                .await
                {
                    tracing::warn!("[NoteSave] 元ポストへのブリッジ逆参照更新に失敗: {}", e);
                }
            }
            // 元ポスト未取り込み: 能動的に取得しに行くジョブを積む（見つからなくても
            // 受動的リンクが安全網になるため、キュー投入失敗はログのみで無視してよい）。
            None => {
                if let Err(e) = inbox
                    .queue
                    .enqueue(
                        Job::FetchBridgeOriginal {
                            bridge_post_id: post_id,
                            target_uri: at_uri.to_string(),
                            protocol: "atp".to_string(),
                        },
                        priority::NORMAL,
                    )
                    .await
                {
                    tracing::warn!("[NoteSave] FetchBridgeOriginalの積み込みに失敗: {}", e);
                }
            }
        }
    }

    // 受動的リンク: このNote自身（ap_object_id = note_id）を待っている未解決ブリッジポストが
    // 無いか確認し、あれば結合する（安全網）。
    if let Err(e) = crate::bridge_post::link_pending_bridges_for_new_original(
        &inbox.db_pool,
        post_id,
        Some(note_id),
        None,
    )
    .await
    {
        tracing::warn!("[NoteSave] 待機中ブリッジポストの結合チェックに失敗: {}", e);
    }
}

/// 投稿本体と同じトランザクションで書く付帯情報（CW・アンケート、ハッシュタグ、seiranPost の
/// URLカード、添付メディア）を組み立てる。SQLもHTTPも発行しない。
///
/// URLカードは、`seiranPost.linkCards[]` があれば送信側が既に申告した title/description/
/// thumbnailUrl をそのまま使う（受信側で改めてOGP取得し直す必要がない。#237）。無ければ空で
/// 返し、呼び出し元がコミット後に本文中URLのOGP取得ジョブを積む。
pub(super) fn build_note_extras(
    note: &serde_json::Value,
    body: &str,
    seiran_post_ext: Option<&crate::seiran_post::SeiranPost>,
) -> crate::repository::post_extras::PostExtras {
    use crate::repository::post_extras::{
        link_cards_from_seiran_post, ContentMetadata, PostExtras,
    };
    let (content_warning, poll) = match seiran_post_ext {
        Some(sp) => (sp.content_warning.clone(), sp.poll.clone()),
        None => (
            note["summary"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            normalize_ap_poll(note),
        ),
    };
    PostExtras {
        content_metadata: Some(ContentMetadata {
            content_warning,
            poll,
        }),
        hashtag_text: Some(body.to_string()),
        attachments: remote_attachments_of(note, seiran_post_ext),
        link_cards: seiran_post_ext
            .map(|sp| link_cards_from_seiran_post(&sp.link_cards))
            .unwrap_or_default(),
        bsky_gates: None,
    }
}

/// 1投稿から抽出するURLカード候補の上限。大量リンクを含む投稿でのOGPフェッチ暴走を防ぐ。
const MAX_LINK_CARDS_PER_POST: usize = 5;

/// 本文（`ap_content_to_markdown_body`が生成したMarkdown）中のリンク`[text](url)`から
/// カード化対象のURLを重複排除しつつ抽出する。画像記法`![...]()`とハッシュタグリンク
/// （表示テキストが`#`始まり）は対象外（メンションはそもそもMarkdownリンクにならない）。
fn extract_link_card_urls(body: &str, max: usize) -> Vec<String> {
    use std::collections::HashSet as Set;
    let re = regex::Regex::new(r"\[([^\]]*)\]\((https?://[^)\s]+)\)").expect("valid regex");
    let mut seen: Set<String> = Set::new();
    let mut urls = Vec::new();
    for cap in re.captures_iter(body) {
        if urls.len() >= max {
            break;
        }
        let full_start = cap.get(0).expect("group 0 always matches").start();
        if full_start > 0 && body.as_bytes().get(full_start - 1) == Some(&b'!') {
            continue;
        }
        let text = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        if text.starts_with('#') {
            continue;
        }
        let url = cap
            .get(2)
            .expect("group 2 always matches")
            .as_str()
            .to_string();
        if seen.insert(url.clone()) {
            urls.push(url);
        }
    }
    urls
}

/// `primary_url`（あれば）を先頭に置いた上で、本文中リンクを重複排除しつつ
/// `max`件まで組み合わせる。`primary_url`は`Article`（#242）の`id`専用。
fn build_link_card_urls(body: &str, primary_url: Option<&str>, max: usize) -> Vec<String> {
    use std::collections::HashSet as Set;
    let mut seen: Set<String> = Set::new();
    let mut urls = Vec::new();
    if let Some(url) = primary_url {
        if seen.insert(url.to_string()) {
            urls.push(url.to_string());
        }
    }
    for url in extract_link_card_urls(body, max) {
        if urls.len() >= max {
            break;
        }
        if seen.insert(url.clone()) {
            urls.push(url);
        }
    }
    urls
}

/// 投稿本文中のURLカード化対象URLを、一律OGP取得ジョブ（`Job::OgpFetch`、OGPタグに加えて
/// oEmbed discoveryによる埋め込みプレーヤー解決も行う）へ積む。投稿保存自体は既に完了して
/// いるため、ここでの失敗はログのみでハンドラ全体を失敗させない。
/// Create直接受信・参照解決経由（リプライ先/引用元/リポスト対象の1段階フェッチ）の
/// どちらから保存された投稿でも`save_ap_note_core`から必ず呼ばれる。
/// `primary_url`は`Article`（#242）の`id`をカード先頭へ強制的に加えるためのもの
/// （brid.gyのWebブリッジ等、`id`自体が人間のブラウザには元記事へ301リダイレクトするURLで
/// あるため、`fetch_ogp`が実記事のOGPタグをそのまま取得できる）。それ以外の型では常に`None`。
pub(super) async fn queue_link_cards_for_post(
    queue: &Arc<dyn JobQueue>,
    post_id: i64,
    body: &str,
    primary_url: Option<&str>,
) {
    let urls = build_link_card_urls(body, primary_url, MAX_LINK_CARDS_PER_POST);
    for (position, url) in urls.into_iter().enumerate() {
        let position = position as i16;
        if let Err(e) = queue
            .enqueue(
                Job::OgpFetch {
                    post_id,
                    url,
                    position,
                },
                priority::LOW,
            )
            .await
        {
            tracing::error!("[Create/Note] OgpFetch enqueue失敗: {}", e);
        }
    }
}

/// AP Note の `attachment` 配列（seiranPost があればその `attachments[]`）を、投稿の添付メディア
/// URL の一覧にする（S3 には保存せず URL のみ記録する）。
pub(super) fn remote_attachments_of(
    note: &serde_json::Value,
    seiran_post_ext: Option<&crate::seiran_post::SeiranPost>,
) -> Vec<crate::repository::post_extras::NewRemoteAttachment> {
    use crate::repository::post_extras::{attachments_from_parsed, NewRemoteAttachment};
    // seiranPost があれば添付はそちらから（画像ごとの NSFW を再現する。Note の `sensitive`
    // は1枚でも NSFW があれば立つので、それを全添付に当てると全部ぼかしになる）。
    if let Some(sp) = seiran_post_ext {
        return attachments_from_parsed(&sp.received_attachments())
            .into_iter()
            .map(|att| NewRemoteAttachment {
                thumbnail_url: None,
                ..att
            })
            .collect();
    }
    let Some(attachments) = note["attachment"].as_array() else {
        return Vec::new();
    };
    // 添付ごとの `sensitive` を1つでも送ってくる実装（Misskey 系）は、それに従う。Note の
    // `sensitive` は1枚でも NSFW があれば立つので、全添付に当てると全部ぼかしになる。
    // 添付ごとの値を送らない実装（Mastodon 系）は、Note の値を投稿の添付全体に当てる。
    let per_attachment = attachments.iter().any(|att| att["sensitive"].is_boolean());
    let note_sensitive = note["sensitive"].as_bool().unwrap_or(false);
    attachments
        .iter()
        .filter_map(|att| {
            let url = att["url"].as_str().or_else(|| att.as_str())?;
            if url.is_empty() {
                return None;
            }
            Some(NewRemoteAttachment {
                url: url.to_string(),
                mime_type: guess_attachment_mime_type(att, url),
                thumbnail_url: None,
                is_sensitive: if per_attachment {
                    att["sensitive"].as_bool().unwrap_or(false)
                } else {
                    note_sensitive
                },
                is_gif: false,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sensitivity_of(note: serde_json::Value) -> Vec<bool> {
        remote_attachments_of(&note, None)
            .into_iter()
            .map(|att| att.is_sensitive)
            .collect()
    }

    #[test]
    fn remote_attachments_follow_per_attachment_sensitive() {
        let note = serde_json::json!({
            "sensitive": true,
            "attachment": [
                { "url": "https://example.com/1.webp", "mediaType": "image/webp", "sensitive": false },
                { "url": "https://example.com/2.webp", "mediaType": "image/webp", "sensitive": true },
            ],
        });
        assert_eq!(sensitivity_of(note), vec![false, true]);
    }

    #[test]
    fn remote_attachments_use_note_sensitive_without_per_attachment_values() {
        let note = serde_json::json!({
            "sensitive": true,
            "attachment": [
                { "url": "https://example.com/1.png", "mediaType": "image/png" },
                { "url": "https://example.com/2.png", "mediaType": "image/png" },
            ],
        });
        assert_eq!(sensitivity_of(note), vec![true, true]);
    }

    #[test]
    fn extract_link_card_urls_finds_multiple_and_dedups() {
        let body = "見て [記事](https://example.com/a) それと [同じ記事](https://example.com/a) [別記事](https://example.com/b)";
        let urls = extract_link_card_urls(body, 5);
        assert_eq!(
            urls,
            vec![
                "https://example.com/a".to_string(),
                "https://example.com/b".to_string()
            ]
        );
    }

    #[test]
    fn extract_link_card_urls_ignores_hashtag_links() {
        let body = "[#foo](https://example.social/tags/foo) [記事](https://example.com/a)";
        let urls = extract_link_card_urls(body, 5);
        assert_eq!(urls, vec!["https://example.com/a".to_string()]);
    }

    #[test]
    fn extract_link_card_urls_ignores_image_markdown() {
        let body = "![alt](https://example.com/pic.png) [記事](https://example.com/a)";
        let urls = extract_link_card_urls(body, 5);
        assert_eq!(urls, vec!["https://example.com/a".to_string()]);
    }

    #[test]
    fn extract_link_card_urls_respects_max() {
        let body =
            "[a](https://example.com/1) [b](https://example.com/2) [c](https://example.com/3)";
        let urls = extract_link_card_urls(body, 2);
        assert_eq!(urls.len(), 2);
    }

    #[test]
    fn build_link_card_urls_puts_primary_first_and_dedups() {
        let body = "見て [記事](https://example.com/a)";
        let urls = build_link_card_urls(body, Some("https://web.brid.gy/r/https://a.example/x"), 5);
        assert_eq!(
            urls,
            vec![
                "https://web.brid.gy/r/https://a.example/x".to_string(),
                "https://example.com/a".to_string()
            ]
        );

        // 本文中の同一URLが既にprimaryと重複する場合は1件にまとめる。
        let body_dup = "見て [記事](https://web.brid.gy/r/https://a.example/x)";
        let urls_dup = build_link_card_urls(
            body_dup,
            Some("https://web.brid.gy/r/https://a.example/x"),
            5,
        );
        assert_eq!(
            urls_dup,
            vec!["https://web.brid.gy/r/https://a.example/x".to_string()]
        );
    }

    #[test]
    fn build_link_card_urls_respects_max_including_primary() {
        let body = "[a](https://example.com/1) [b](https://example.com/2)";
        let urls = build_link_card_urls(body, Some("https://example.com/primary"), 2);
        assert_eq!(
            urls,
            vec![
                "https://example.com/primary".to_string(),
                "https://example.com/1".to_string()
            ]
        );
    }

    #[test]
    fn build_link_card_urls_without_primary_falls_back_to_body_only() {
        let body = "[a](https://example.com/1)";
        let urls = build_link_card_urls(body, None, 5);
        assert_eq!(urls, vec!["https://example.com/1".to_string()]);
    }

    /// bridgy-fedのWebブリッジ（非フェディバース由来サイトのAP化）はNoteの代わりに
    /// `type: "Article"`を返す。これを拒否すると、そのようなページへのリポスト・引用・
    /// リプライの参照解決が常に失敗する（実例: https://gourmet.watch.impress.co.jp への
    /// リポストが `web.brid.gy` 経由でArticleとして返り、取り込みに失敗していた）。
    #[test]
    fn is_supported_note_type_accepts_article() {
        assert!(is_supported_note_type(Some("Article")));
    }

    #[test]
    fn is_supported_note_type_accepts_note_and_question() {
        assert!(is_supported_note_type(Some("Note")));
        assert!(is_supported_note_type(Some("Question")));
    }

    #[test]
    fn is_supported_note_type_rejects_other_types() {
        assert!(!is_supported_note_type(Some("Person")));
        assert!(!is_supported_note_type(Some("Image")));
        assert!(!is_supported_note_type(None));
    }

    #[test]
    fn prepend_article_title_adds_h3_and_text_heading() {
        let note = serde_json::json!({"type": "Article", "name": "記事タイトル"});
        let (html, body) =
            prepend_article_title(&note, "<p>本文</p>".to_string(), "本文".to_string());
        assert_eq!(html, "<h3>記事タイトル</h3><p>本文</p>");
        assert_eq!(body, "記事タイトル\n\n本文");
    }

    #[test]
    fn prepend_article_title_escapes_html_special_chars() {
        let note = serde_json::json!({"type": "Article", "name": "<script>alert(1)</script>"});
        let (html, _) = prepend_article_title(&note, "<p>本文</p>".to_string(), "本文".to_string());
        assert_eq!(
            html,
            "<h3>&lt;script&gt;alert(1)&lt;/script&gt;</h3><p>本文</p>"
        );
    }

    #[test]
    fn prepend_article_title_ignores_non_article_types() {
        let note = serde_json::json!({"type": "Note", "name": "無視されるはずのタイトル"});
        let (html, body) =
            prepend_article_title(&note, "<p>本文</p>".to_string(), "本文".to_string());
        assert_eq!(html, "<p>本文</p>");
        assert_eq!(body, "本文");
    }

    #[test]
    fn prepend_article_title_ignores_missing_or_blank_name() {
        let no_name = serde_json::json!({"type": "Article"});
        assert_eq!(
            prepend_article_title(&no_name, "<p>本文</p>".to_string(), "本文".to_string()),
            ("<p>本文</p>".to_string(), "本文".to_string())
        );

        let blank_name = serde_json::json!({"type": "Article", "name": "   "});
        assert_eq!(
            prepend_article_title(&blank_name, "<p>本文</p>".to_string(), "本文".to_string()),
            ("<p>本文</p>".to_string(), "本文".to_string())
        );
    }
}
