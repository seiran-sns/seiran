use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// リプライ/引用/リポストのどの参照を指すか（#230/#233）。投稿詳細取得時の同期フェッチ・
/// 手動「取り込む」APIエンドポイントで、対象列を選ぶために使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceKind {
    Reply,
    Quote,
    Repost,
}

impl ReferenceKind {
    /// (post_idカラム名, ap_uriカラム名, ref_statusカラム名) のリテラル3つ組。
    /// バリアントは3値のみでユーザー入力を含まないため、SQL文字列への直接埋め込みでも安全。
    fn columns(self) -> (&'static str, &'static str, &'static str) {
        match self {
            ReferenceKind::Reply => ("reply_to_post_id", "reply_to_ap_uri", "reply_to_ref_status"),
            ReferenceKind::Quote => ("quote_of_post_id", "quote_of_ap_uri", "quote_of_ref_status"),
            ReferenceKind::Repost => (
                "repost_of_post_id",
                "repost_of_ap_uri",
                "repost_of_ref_status",
            ),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ReferenceKind::Reply => "reply",
            ReferenceKind::Quote => "quote",
            ReferenceKind::Repost => "repost",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "reply" => Some(ReferenceKind::Reply),
            "quote" => Some(ReferenceKind::Quote),
            "repost" => Some(ReferenceKind::Repost),
            _ => None,
        }
    }
}

/// プロフィール画面アクティビティタブの絞り込み条件。各項目は `None` なら絞り込まない。
/// 2項目は AND で作用する。
#[derive(Debug, Clone, Default)]
pub struct ProfileFeedFilter {
    /// 投稿の種別（OR）: `normal`（通常）/`reply`/`reply_to_me`（閲覧者の投稿への返信）/
    /// `quote`/`quote_of_mine`（閲覧者の投稿の引用）/`repost`/`repost_of_mine`（閲覧者の投稿のリポスト）。
    /// `reaction` は投稿ではないので、ここでは無視する（呼び出し側がリアクションの要否を決める）。
    pub kinds: Option<Vec<String>>,
    /// 添付メディア（AND）: `none`（添付なし）/`image`/`video`/`audio`。`none` と他は同時に指定しない。
    /// リポストはラッパー投稿ではなく、リポストされている元の投稿の添付で判定する。
    pub media: Option<Vec<String>>,
}

/// `ProfileFeedFilter` の SQL 断片（`$2`=閲覧者、`$7`=kinds、`$8`=media、投稿は `p`）。
macro_rules! profile_feed_filter_sql {
    () => {
        "AND ($7::text[] IS NULL OR (
                    ('normal' = ANY($7)
                      AND p.reply_to_post_id IS NULL AND p.reply_to_ap_uri IS NULL
                      AND p.quote_of_post_id IS NULL AND p.quote_of_ap_uri IS NULL
                      AND p.repost_of_post_id IS NULL AND p.repost_of_ap_uri IS NULL)
                    OR ('reply' = ANY($7)
                      AND (p.reply_to_post_id IS NOT NULL OR p.reply_to_ap_uri IS NOT NULL))
                    OR ('reply_to_me' = ANY($7) AND $2::bigint IS NOT NULL
                      AND EXISTS (SELECT 1 FROM posts t WHERE t.id = p.reply_to_post_id AND t.actor_id = $2))
                    OR ('quote' = ANY($7)
                      AND (p.quote_of_post_id IS NOT NULL OR p.quote_of_ap_uri IS NOT NULL))
                    OR ('quote_of_mine' = ANY($7) AND $2::bigint IS NOT NULL
                      AND EXISTS (SELECT 1 FROM posts t WHERE t.id = p.quote_of_post_id AND t.actor_id = $2))
                    OR ('repost' = ANY($7)
                      AND (p.repost_of_post_id IS NOT NULL OR p.repost_of_ap_uri IS NOT NULL))
                    OR ('repost_of_mine' = ANY($7) AND $2::bigint IS NOT NULL
                      AND EXISTS (SELECT 1 FROM posts t WHERE t.id = p.repost_of_post_id AND t.actor_id = $2))
               ))
               AND ($8::text[] IS NULL OR (
                    (NOT ('none' = ANY($8))
                      OR NOT EXISTS (SELECT 1 FROM post_attachments pa WHERE pa.post_id = COALESCE(p.repost_of_post_id, p.id)))
                    AND (NOT ('image' = ANY($8)) OR EXISTS (
                      SELECT 1 FROM post_attachments pa LEFT JOIN media_files mf ON mf.id = pa.media_file_id
                      WHERE pa.post_id = COALESCE(p.repost_of_post_id, p.id) AND COALESCE(mf.mime_type, pa.remote_mime_type) LIKE 'image/%'))
                    AND (NOT ('video' = ANY($8)) OR EXISTS (
                      SELECT 1 FROM post_attachments pa LEFT JOIN media_files mf ON mf.id = pa.media_file_id
                      WHERE pa.post_id = COALESCE(p.repost_of_post_id, p.id) AND COALESCE(mf.mime_type, pa.remote_mime_type) LIKE 'video/%'))
                    AND (NOT ('audio' = ANY($8)) OR EXISTS (
                      SELECT 1 FROM post_attachments pa LEFT JOIN media_files mf ON mf.id = pa.media_file_id
                      WHERE pa.post_id = COALESCE(p.repost_of_post_id, p.id) AND COALESCE(mf.mime_type, pa.remote_mime_type) LIKE 'audio/%'))
               ))"
    };
}

/// `TimelinePost`の全列（`actor_suspended_at`を除く）を返すSELECT列リスト。posts を`p`、
/// actors を`a`、アバター解決用の結合を`timeline_post_joins!()`の別名で参照する前提。
/// `concat!`でSQLリテラルへ埋め込んで使う（`TimelinePost`を返す全クエリが必ずこれを使う）。
///
/// 列を追加するときはここだけを変更する（`#[sqlx(default)]`で書き漏れを空値にしない）。
/// `actor_suspended_at`は参照埋め込み・単体取得でのみ必要なため（タイムライン項目で
/// 返すとフロントが凍結ユーザーの投稿を伏せ字表示に切り替えてしまう）、必要なクエリが
/// `, a.suspended_at AS actor_suspended_at`を個別に後置する。
#[macro_export]
macro_rules! timeline_post_columns {
    () => {
        "p.id, p.body, p.created_at, p.actor_id, a.username, a.domain, a.display_name, \
         a.actor_type::text AS actor_type, \
         p.repost_of_post_id, p.quote_of_post_id, p.reply_to_post_id, p.parent_original_post_id, \
         COALESCE(rtrim(asp.public_url, '/') || '/' || amf.storage_key, a.avatar_url) AS avatar_url, \
         p.emoji_map AS post_emoji_map, a.emoji_map AS actor_emoji_map, \
         p.visibility::text AS visibility, p.deliver_fedi, p.deliver_bsky, p.mention_facets, \
         p.content_warning, p.poll, p.reply_count, p.quote_count, p.repost_count, p.content_html, \
         p.ap_object_id AS post_ap_object_id, p.at_uri AS post_at_uri, \
         p.reply_to_ap_uri, p.reply_to_ref_status::text AS reply_to_ref_status, \
         p.quote_of_ap_uri, p.quote_of_ref_status::text AS quote_of_ref_status, \
         p.repost_of_ap_uri, p.repost_of_ref_status::text AS repost_of_ref_status, \
         p.bridge_of_post_id, p.ap_bridge_post_id, p.atp_bridge_post_id, p.thread_root_post_id, p.edited_at"
    };
}

/// `timeline_post_columns!()`が参照する actors（`a`）とアバター解決用テーブル
/// （`amf`/`asp`）の結合句。posts が`p`として既にFROM/JOINされている位置に置く。
#[macro_export]
macro_rules! timeline_post_joins {
    () => {
        "JOIN actors a ON a.id = p.actor_id \
         LEFT JOIN media_files amf ON amf.id = a.avatar_media_id \
         LEFT JOIN storage_providers asp ON asp.id = amf.storage_provider_id"
    };
}

/// 引用・リポスト・返信先などの「参照埋め込み」用に、`ids`のうち`viewer_actor_id`から
/// 可視なポストを一括取得する（`actor_suspended_at`込み、並び順は不定）。
/// frontend API（`embed_renotes`/`embed_quotes`）とMisskey互換API（`fetch_referenced_notes`）の
/// 共通実装。可視性判定は必ず`post_is_visible_to`を使う（手書きの条件で`direct`を
/// `followers_only`と同じ扱いにすると、宛先外のフォロワーへDM本文が漏れる）。
pub async fn find_visible_by_ids(
    pool: &PgPool,
    ids: &[i64],
    viewer_actor_id: Option<i64>,
) -> Result<Vec<TimelinePost>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, TimelinePost>(concat!(
        "SELECT ",
        crate::timeline_post_columns!(),
        ", a.suspended_at AS actor_suspended_at
         FROM posts p ",
        crate::timeline_post_joins!(),
        " WHERE p.id = ANY($1) AND p.deleted_at IS NULL
           AND post_is_visible_to($2, p.actor_id, p.visibility::text, p.id, false)"
    ))
    .bind(ids)
    .bind(viewer_actor_id)
    .fetch_all(pool)
    .await
}

/// `media_file_id` を添付している投稿のIDを新しい順に返す（Misskey互換
/// `POST /api/drive/files/attached-notes` 用）。可視性フィルタは呼び出し元が
/// `find_visible_by_ids` で別途適用する。
pub async fn find_post_ids_by_media_file_id(
    pool: &PgPool,
    media_file_id: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "SELECT DISTINCT post_id FROM post_attachments WHERE media_file_id = $1 ORDER BY post_id DESC",
    )
    .bind(media_file_id)
    .fetch_all(pool)
    .await
}

/// リモート投稿の添付（実体を取り込まずURLだけ保持する）。`attach_remote_media_url`の入力。
#[derive(Debug, Clone, Copy)]
pub struct RemoteAttachment<'a> {
    pub url: &'a str,
    pub mime_type: Option<&'a str>,
    pub thumbnail_url: Option<&'a str>,
    pub is_sensitive: bool,
    pub is_gif: bool,
    /// 投稿内の並び順（`post_attachments.position`）。
    pub position: i16,
}

/// `ids`のポストを論理削除済みも含めて一括取得する（可視性チェック無し）。取り消し済み
/// リポストのラッパー投稿を指す通知の表示など、呼び出し元が別途アクセス制御を済ませている
/// 場合のみ使うこと。
pub async fn find_by_ids_including_deleted(
    pool: &PgPool,
    ids: &[i64],
) -> Result<Vec<TimelinePost>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, TimelinePost>(concat!(
        "SELECT ",
        crate::timeline_post_columns!(),
        " FROM posts p ",
        crate::timeline_post_joins!(),
        " WHERE p.id = ANY($1)"
    ))
    .bind(ids)
    .fetch_all(pool)
    .await
}

/// タイムライン表示用のポスト + アクター結合行。取得クエリは必ず`timeline_post_columns!()`を
/// 使う（`#[sqlx(default)]`は`actor_suspended_at`以外に付けない。列の書き漏れを実行時エラーとして
/// 検出するため）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct TimelinePost {
    pub id: i64,
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub actor_id: i64,
    pub username: String,
    pub domain: String,
    pub display_name: Option<String>,
    pub actor_type: String,
    pub repost_of_post_id: Option<i64>,
    pub quote_of_post_id: Option<i64>,
    pub reply_to_post_id: Option<i64>,
    pub parent_original_post_id: Option<i64>,
    /// 投稿者アバター URL（local は avatar_media_id 解決、remote は actors.avatar_url）。
    pub avatar_url: Option<String>,
    /// 投稿本文中のカスタム絵文字（`:shortcode:`）→画像URLマップ（Fedi受信、AP `tag` 配列由来）。
    pub post_emoji_map: Option<serde_json::Value>,
    /// 投稿者アクターの表示名中のカスタム絵文字→画像URLマップ。
    pub actor_emoji_map: Option<serde_json::Value>,
    /// 可視性（`public`/`unlisted`/`followers_only`/`direct`）。Fedi受信ポストは`to`/`cc`から
    /// 判定した値、ローカル投稿は常に`public`（可視性選択は将来課題）。
    pub visibility: String,
    /// ローカル投稿が実際にFedi/Bskyへ配送されたか（投稿作成時の`deliver_to_fedi`/`deliver_to_bsky`
    /// を永続化したもの）。ローカル投稿以外では意味を持たない。
    pub deliver_fedi: bool,
    pub deliver_bsky: bool,
    /// Bsky メンションfacetの位置情報（`[{"byteStart":N,"byteEnd":M,"did":"did:plc:..."}]`）。
    /// `body` 自体は書き換えず、表示時（`to_note_response`）に都度 DID を解決して
    /// `@handle.domain` へ置換する（ハンドルは可変なため）。ローカル投稿・Fedi受信は常に空配列。
    pub mention_facets: Option<serde_json::Value>,
    /// リモート投稿の AP Note ID（`posts.ap_object_id`）。「リモートで表示」リンク組み立て用
    /// （ローカル投稿・Bsky受信投稿では `None`）。
    pub post_ap_object_id: Option<String>,
    /// リモート投稿の AT URI（`posts.at_uri`、`at://did/collection/rkey` 形式）。
    /// 「リモートで表示」リンク組み立て用（ローカル投稿・Fedi受信投稿では `None`）。
    pub post_at_uri: Option<String>,
    pub content_warning: Option<String>,
    pub poll: Option<serde_json::Value>,
    /// このポストへの返信・引用・リポストの件数（`posts.reply_count`/`quote_count`/`repost_count`、
    /// トリガー `posts_apply_relation_counts` により INSERT/論理削除時に自動増減する非正規化カウンタ）。
    pub reply_count: i64,
    pub quote_count: i64,
    pub repost_count: i64,
    /// サニタイズ済みHTML（seiran Web UIでのリッチ表示用、#233）。リモートFedi投稿のみ
    /// 設定。ローカル投稿・Bsky投稿・移行前の既存行は`None`（フロントは`body`の
    /// プレーンテキスト描画にフォールバックする）。
    pub content_html: Option<String>,
    /// 参照が未解決の場合の生AP URIと状態（`"pending"`/`"gone"`、#230）。
    /// 対応する`*_post_id`がSomeなら意味を持たない。
    pub reply_to_ap_uri: Option<String>,
    pub reply_to_ref_status: Option<String>,
    pub quote_of_ap_uri: Option<String>,
    pub quote_of_ref_status: Option<String>,
    pub repost_of_ap_uri: Option<String>,
    pub repost_of_ref_status: Option<String>,
    /// 投稿者アクターの凍結日時。`timeline_post_columns!()`には含めず、必要なクエリ
    /// （`find_visible_by_ids`・単体取得）だけが後置する。`NoteResponse.author_suspended`
    /// の判定元（#凍結リモート対応）。伏せ字化（本文を「凍結されたユーザーのポストです」に
    /// 置き換える）はフロントが「参照として表示する場合」にだけ行う: 引用カード・リポストに
    /// 埋め込まれた元投稿・ポスト詳細画面で積み上げる返信先。ポスト詳細画面で直接開いた投稿
    /// そのもの（`isMainSubject`）は伏せ字にしない。タイムライン項目はこの列を取得しないため
    /// 伏せ字にならない。
    #[sqlx(default)]
    pub actor_suspended_at: Option<DateTime<Utc>>,
    /// brid.gyブリッジポスト対応（`crate::bridge_post`・`docs/protocols.md`参照）: この投稿
    /// 自身がブリッジポストの場合の解決済み元ポストid（「元ポストを表示」リンク組み立て用）。
    pub bridge_of_post_id: Option<i64>,
    /// この投稿（元ポスト）に対応するAP側/ATP側の解決済みブリッジポストid。
    pub ap_bridge_post_id: Option<i64>,
    pub atp_bridge_post_id: Option<i64>,
    /// `visibility='direct'`の場合のスレッド起点ポストID（DMメッセージスレッドURL組み立て用）。
    pub thread_root_post_id: Option<i64>,
    /// 現在の内容に編集された日時（編集されていなければ`None`）。
    pub edited_at: Option<DateTime<Utc>>,
}

/// プロフィール表示用のポスト要約。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PostSummary {
    pub id: i64,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

/// XRPC getRecord / listRecords 用のレコード行。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PostRecord {
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub at_uri: String,
    pub at_cid: String,
    pub at_rkey: String,
}

/// リポスト・リプライ・引用の配送先を判定するために必要な、元ポストのメタ情報。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PostDeliveryMeta {
    /// 元ポストの投稿者actor_id（ブロック関係チェック用）。
    pub actor_id: i64,
    pub ap_object_id: Option<String>,
    pub at_uri: Option<String>,
    pub at_cid: Option<String>,
    pub domain: String,
    /// `actors.actor_type`（`"local"`/`"fedi"`/`"bsky"`等）。ローカル/リモート判定は
    /// `domain == local_domain`の文字列比較ではなくこちらを使う
    /// （`insert_local_actor_row`の不変条件によりlocal⇔domain=local_domainは常に一致するが、
    /// actor_type判定の方が環境非依存でSQL側の意味とも一致する）。
    pub actor_type: String,
    pub display_name: Option<String>,
    pub username: String,
    pub body: String,
    pub avatar_url: Option<String>,
    pub first_image_url: Option<String>,
    /// 元ポストの可視性（"public"|"unlisted"|"followers_only"|"direct"）。
    /// リポスト可否判定・可視性継承・Bsky配送許可判定に使う。
    pub visibility: String,
    /// 元ポストが`direct`の場合のスレッド起点ポストID。DM返信時、この値を子ポストへ
    /// そのまま伝播コピーする（元ポストが`direct`でなければ`None`）。
    pub thread_root_post_id: Option<i64>,
    /// ローカル投稿が実際にFedi/Bskyへ配送されたか（投稿作成時の`deliver_to_fedi`/
    /// `deliver_to_bsky`を永続化したもの）。ローカル投稿以外では常に`true`固定で意味を持たない
    /// （リモート受信時はこのカラムに触れずDBデフォルトのままのため）。`ap_object_id`はローカル
    /// 投稿なら`deliver_fedi`の値に関わらず常に生成されるため、返信の配送先制御はローカル投稿では
    /// 実体の有無ではなくこのフラグを直接見る必要がある（`notes::delivery::reply_delivery_allowed`）。
    pub deliver_fedi: bool,
    pub deliver_bsky: bool,
    /// brid.gyブリッジポスト対応（`crate::bridge_post`参照）: この投稿自身がブリッジポストの
    /// 場合の解決済み元ポストid。非ブリッジ/未解決なら`None`。
    #[sqlx(default)]
    pub bridge_of_post_id: Option<i64>,
    /// この投稿（元ポスト）に対応するAP側/ATP側の解決済みブリッジポストid。
    /// リポスト/引用時、対向プロトコルへの配送先をブリッジポスト側へ切り替えるために使う
    /// （`classify_post`が`LocalOrSeiran`の場合はネイティブ実体があるため参照しない）。
    #[sqlx(default)]
    pub ap_bridge_post_id: Option<i64>,
    #[sqlx(default)]
    pub atp_bridge_post_id: Option<i64>,
}

/// DMメッセージセッション（スレッド起点を同じくするdirect投稿の集合）の要約。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DmSessionSummary {
    pub thread_root_post_id: i64,
    pub last_post_id: i64,
    pub last_body: String,
    pub last_created_at: DateTime<Utc>,
    /// 自分以外の宛先アクターID一覧（グループではないため実務上1件のことが多いが、
    /// 過去参加者を含め複数になりうる）。
    pub peer_actor_ids: Vec<i64>,
}

/// リポスト取り消し（Undo）に必要な情報。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RepostUndoInfo {
    pub repost_id: i64,
    pub repost_ap_id: Option<String>,
    pub orig_ap_id: Option<String>,
    pub atp_repost_rkey: Option<String>,
    /// Fedi リモートポストのリポスト時に作った Bsky フォールバックテキスト投稿の rkey。
    /// `atp_repost_rkey`（ネイティブ ATP repost）とは排他。
    pub at_rkey: Option<String>,
    /// 元ポスト（repost_of_post_id 先）の at_uri。`orig_ap_id` が無くこれがある場合、
    /// 元ポストは Bsky ネイティブであり、Fedi へは Announce ではなく
    /// `PostToFollowers` の Create(Note) フォールバックを送っている。
    pub orig_at_uri: Option<String>,
}

/// リポストタブ（#226）の1件。リポストラッパー自身の投稿行（`repost_of_post_id`が
/// 対象ポストを指す行）から取る。`deleted_at`が非NULLなら取り消し済み（履歴として残す）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RepostEntry {
    /// リポストラッパー自身の投稿ID（詳細画面へのリンク先、`deleted_at`がNULLの場合のみ有効）。
    pub id: i64,
    pub actor_id: i64,
    pub username: String,
    pub domain: String,
    pub display_name: Option<String>,
    /// 表示名中のカスタム絵文字（`:shortcode:` → 画像URL、`emoji_map::to_string_map` で変換）。
    pub emoji_map: Option<serde_json::Value>,
    pub actor_type: String,
    pub avatar_url: Option<String>,
    pub created_at: DateTime<Utc>,
    /// 取り消し済み（Undo済み）リポストなら`Some`。
    pub deleted_at: Option<DateTime<Utc>>,
}

/// 投稿削除（`DELETE /api/notes/:id`）に必要な情報。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PostDeleteInfo {
    /// 投稿者actor_id（本人以外は削除不可）。
    pub actor_id: i64,
    /// この投稿が実際にFediへ配送されたか（true の場合のみ AP Delete(Note) を送る）。
    pub deliver_fedi: bool,
    pub visibility: String,
    /// Bskyへコミット済みの場合の rkey（未コミットなら None）。
    pub at_rkey: Option<String>,
}

/// `PostRepository::insert_full` の引数一式（`docs/coding_rules.md` 引数肥大化対策）。
pub struct InsertFullParams<'a> {
    pub id: i64,
    pub actor_id: i64,
    pub body: &'a str,
    pub ap_object_id: &'a str,
    pub seiran_post_uuid: &'a str,
    pub reply_to_post_id: Option<i64>,
    pub quote_of_post_id: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub visibility: &'a str,
    pub deliver_fedi: bool,
    pub deliver_bsky: bool,
    /// `visibility='direct'`（DM）専用。direct以外は`None`を渡すこと。
    pub thread_root_post_id: Option<i64>,
    /// `visibility='direct'`（DM）専用。direct以外は空スライスを渡すこと。
    pub recipient_actor_ids: &'a [i64],
    /// 本文中のカスタム絵文字（`:shortcode:`）→画像URLマップ。ローカル投稿作成時に本文から
    /// 抽出・解決した値を渡す（Fedi受信時と同様、これが空だと本文中のショートコードが
    /// 画像化されない）。無ければ `serde_json::json!({})` を渡すこと。
    pub emoji_map: &'a serde_json::Value,
    /// アンケート（#228）。`{multiple, options:[{name,votes}], endTime}`
    /// （Fedi受信Questionと同じ形、`normalize_ap_poll`参照）。無ければ`None`。
    pub poll: Option<&'a serde_json::Value>,
    /// CW（閲覧注意）ガイド文（#229）。無ければ`None`。
    pub content_warning: Option<&'a str>,
    /// ポストの言語（ISO 639-1、2文字コード）。Bsky配送の`langs`にのみ意味を持つ
    /// （AP配送では使わない）。無ければ`None`（従来通り言語情報なし）。
    pub language: Option<&'a str>,
    /// 予約投稿の実行なら、その予約。投稿の INSERT と同じトランザクションで予約行を消す。
    pub scheduled_post: Option<ScheduledPostSource>,
}

/// 予約投稿（`scheduled_posts`）から投稿を作るときの元の予約。
#[derive(Clone, Copy, Debug)]
pub struct ScheduledPostSource {
    pub id: i64,
    /// 実行側が読んだ時点の `scheduled_posts.revision`。
    pub revision: i32,
}

/// `insert_full` が予約投稿の実行で拒まれた理由のうち、「他の誰かが先に処理した」ことを示すか。
/// 他のプロセスが同じ予約を先に投稿した（`posts_scheduled_post_id_key` の一意制約違反）か、
/// 実行中に予約が取り消し・編集された（予約行を読んだ版のまま消せない、`RowNotFound`）とき真。
pub fn is_scheduled_post_already_handled(e: &sqlx::Error) -> bool {
    match e {
        sqlx::Error::RowNotFound => true,
        sqlx::Error::Database(db) => db.constraint() == Some("posts_scheduled_post_id_key"),
        _ => false,
    }
}

/// `PostRepository::insert_remote_with_dedup` の引数一式（`docs/coding_rules.md` 引数肥大化対策）。
/// 全フィールドがCopy可能な値のみなので`Copy`を導出し、UNIQUE制約違反時のリトライ
/// （`crate::unique_retry`）で複数回渡せるようにしている。
#[derive(Clone, Copy)]
pub struct InsertRemoteWithDedupParams<'a> {
    pub id: i64,
    pub actor_id: i64,
    pub body: &'a str,
    /// サニタイズ済みHTML（seiran Web UIでのリッチ表示用、#233）。元のAP `Note.content`
    /// から構造保持してクレンジングした値。`None`ならフロントは`body`のプレーンテキスト
    /// 描画にフォールバックする。
    pub content_html: Option<&'a str>,
    pub ap_object_id: &'a str,
    pub seiran_uuid: Option<&'a str>,
    pub parent_original_post_id: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub emoji_map: &'a serde_json::Value,
    pub visibility: &'a str,
    pub reply_to_post_id: Option<i64>,
    /// `reply_to_post_id`が`None`でもリプライ先URIが存在する場合の生AP URI（#230）。
    /// 参照が元から無いなら`None`、解決済みなら（`reply_to_post_id`がSomeなら）意味を持たない。
    pub reply_to_ap_uri: Option<&'a str>,
    /// `reply_to_ap_uri`があるときの状態（`"pending"`/`"gone"`）。DB側で`post_reference_status`にキャストする。
    pub reply_to_ref_status: Option<&'a str>,
    /// AP `quoteUrl`/`_misskey_quote`（またはBsky `app.bsky.embed.record`）から解決した
    /// 引用元投稿のローカルID（#116）。未解決・非引用なら `None`。
    pub quote_of_post_id: Option<i64>,
    /// `quote_of_post_id`が`None`でも引用元URIが存在する場合の生AP URI（#230）。
    pub quote_of_ap_uri: Option<&'a str>,
    /// `quote_of_ap_uri`があるときの状態（`"pending"`/`"gone"`）。
    pub quote_of_ref_status: Option<&'a str>,
    /// `visibility='direct'`（DM）専用。direct以外は`None`を渡すこと。
    pub thread_root_post_id: Option<i64>,
    /// `visibility='direct'`（DM）専用。direct以外は空スライスを渡すこと。
    pub recipient_actor_ids: &'a [i64],
    /// `seiranPost.counterpartPostId`（他seiranサーバー間の投稿マージ、#237）。
    /// `Some`の場合、`insert_remote_with_dedup`は挿入前にこの値を`at_uri`に持つ既存行を
    /// 検索し、その既存行自身の`claimed_ap_object_id`が`ap_object_id`を指し返し、かつ
    /// 投稿者（`actor_id`）が一致する場合のみ新規INSERTせず既存行を更新する
    /// （`docs/protocols.md` 5節の相互一致アルゴリズム）。マージ不成立ならこの値を
    /// `claimed_at_uri`として新規行に保存する。`None`なら従来通りの単純INSERT
    /// （seiranPost非対応の一般的なリモート投稿）。
    pub claimed_at_uri: Option<&'a str>,
    /// brid.gyブリッジポスト対応（`crate::bridge_post`）: この投稿自身がブリッジポストで、
    /// 元ポストが既にDBに存在する場合の解決済み元ポストid。未解決/非ブリッジなら`None`。
    pub bridge_of_post_id: Option<i64>,
    /// この投稿自身がブリッジポストである場合、元ポストを指す識別子の生値
    /// （ATP原本ブリッジなら`at://...`）。非ブリッジなら`None`。
    pub bridged_original_uri: Option<&'a str>,
    /// 取得した時点で既に編集済みだった場合の編集日時。
    pub edited_at: Option<DateTime<Utc>>,
    /// 投稿本体と同じトランザクションで書く付帯情報（添付・CW/アンケート・ハッシュタグ・
    /// URLカード、`crate::repository::post_extras`）。新規INSERTしたときと、相互一致マージで
    /// 既存行を更新したときに書く。`ON CONFLICT`で重複スキップしたときは書かない（先に
    /// 保存した側が同じトランザクションで書いている）。
    pub extras: Option<&'a crate::repository::post_extras::PostExtras>,
}

/// `PostRepository::insert_repost` の引数一式（`docs/coding_rules.md` 引数肥大化対策）。
pub struct InsertRepostParams<'a> {
    pub id: i64,
    pub actor_id: i64,
    pub ap_object_id: &'a str,
    pub repost_of_post_id: Option<i64>,
    /// `repost_of_post_id`が`None`でもリポスト対象URIが存在する場合の生AP URI（#230）。
    pub repost_of_ap_uri: Option<&'a str>,
    /// `repost_of_ap_uri`があるときの状態（`"pending"`/`"gone"`）。DB側で`post_reference_status`にキャストする。
    pub repost_of_ref_status: Option<&'a str>,
    pub created_at: DateTime<Utc>,
    pub visibility: &'a str,
}

/// `PostRepository::referencing_posts` で取得する参照の種類。
#[derive(Debug, Clone, Copy, Default)]
pub struct ReferencingKinds {
    pub replies: bool,
    pub quotes: bool,
    pub reposts: bool,
}

#[async_trait]
pub trait PostRepository: Send + Sync {
    /// 新規ポストを挿入する。
    async fn insert(
        &self,
        id: i64,
        actor_id: i64,
        body: &str,
        ap_object_id: &str,
        created_at: DateTime<Utc>,
    ) -> Result<(), sqlx::Error>;

    /// ホームタイムライン（自分 + フォロー中の accepted アクターの投稿）を取得する。
    /// リプライ投稿は、リプライ先投稿の投稿者も自分がフォロー中（または自分自身）の場合のみ
    /// 含める（`post_reply_target_followed`）。
    /// `exclude_direct=true` の場合、自分が宛先の`direct`投稿も含め`direct`を一切含めない
    /// （DM機能のため、フロントエンドはタイムライン取得時に常にこれを指定する。
    /// Misskey API互換のためデフォルト`false`＝自分が宛先の`direct`は含まれる）。
    async fn home_timeline(
        &self,
        actor_id: i64,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// ローカルタイムライン（ローカルアクターの投稿）を取得する。`viewer_actor_id` は閲覧者の
    /// actor_id（匿名なら `None`）。`unlisted` と `followers_only` は投稿者本人を含めて除外し、
    /// `direct`は投稿者本人または宛先（`post_recipients`）のみ取得できる
    /// （可視性による閲覧制御）。`exclude_direct` は `home_timeline` 参照。
    async fn local_timeline(
        &self,
        viewer_actor_id: Option<i64>,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// 管理者のモデレーション用ローカルタイムライン。`local_timeline`と違い`unlisted`・
    /// `followers_only`も閲覧者の可視性に関わらず含める（`direct`は含めない）。管理者が
    /// ローカルユーザーの投稿を監視するためのもので、呼び出し側で管理者であることを確かめる。
    /// ミュート・ブロック・リポストミュートは`local_timeline`と同じく効かせる。
    async fn local_timeline_for_moderation(
        &self,
        viewer_actor_id: i64,
        page: super::Page,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// ソーシャルタイムライン（自分 + フォロー中 + ローカル全アクターの投稿、リプライ含む、#78）を取得する。
    /// `home_timeline`（自分+フォロー中のみ）と`local_timeline`（ローカル全体のみ）を合成した形。
    /// フォロー中経由（自分+フォロー中）のパートは`home_timeline`と同じリプライ先フォロー条件を
    /// 適用するが、ローカル全体パートはフォロー云々に関係なく無条件で含めるため対象外
    /// （リプライ先フォロー条件は付けない）。
    async fn social_timeline(
        &self,
        actor_id: i64,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// グローバルタイムライン（`posts`テーブルに入ってきた全投稿、リプライ含む、#78）を取得する。
    /// `local_timeline`から`is_local`条件を外したもの。
    async fn global_timeline(
        &self,
        viewer_actor_id: Option<i64>,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// 指定アクターの最近の投稿を取得する（プロフィール要約用の軽量版）。
    async fn recent_by_actor(
        &self,
        actor_id: i64,
        limit: i64,
    ) -> Result<Vec<PostSummary>, sqlx::Error>;

    /// 指定アクターの最近の投稿を、タイムラインと同じ結合行（アクター情報込み）で取得する。
    /// プロフィール画面でタイムラインと同一の NoteCard を描画するために使う（#43）。
    /// `until_id`/`since_id` は他のタイムライン系クエリと同じカーソルページネーション規約
    /// （プロフィール投稿一覧の無限スクロール用、#64）。
    /// `viewer_actor_id` は閲覧者の actor_id（匿名なら `None`）。`followers_only`/`direct` は
    /// 投稿者本人または accepted フォロワーのみ取得できる（可視性による閲覧制御）。`unlisted` は
    /// プロフィール表示のため除外しない。
    async fn timeline_by_actor(
        &self,
        actor_id: i64,
        viewer_actor_id: Option<i64>,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// `timeline_by_actor` に `ProfileFeedFilter` の絞り込みを加えたもの（プロフィール画面の
    /// アクティビティタブ用）。`viewer_actor_id` は「あなたへの返信」等の「あなた」にもなる。
    async fn timeline_by_actor_filtered(
        &self,
        actor_id: i64,
        viewer_actor_id: Option<i64>,
        page: super::Page,
        exclude_direct: bool,
        filter: &ProfileFeedFilter,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// Misskey互換API `POST /api/notes/mentions`用。自分宛のメンションを取得する
    /// （本家の「`note.mentions`に自分が含まれる投稿」に相当する語彙が無いため、
    /// `notifications`テーブルの`type IN ('mention', 'reply')`と`post_recipients`
    /// （direct投稿の宛先、テキスト中の`@username`表記の有無を問わない）の
    /// 和集合で代用する。詳細: `docs/protocols.md` 7節）。
    /// `specified_only=true`で`visibility='direct'`の投稿のみに絞る（Aria等の「指名」タブ用）。
    async fn mentions_timeline(
        &self,
        actor_id: i64,
        specified_only: bool,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// DID + rkey で app.bsky.feed.post レコードを取得する。
    async fn find_record(&self, did: &str, rkey: &str) -> Result<Option<PostRecord>, sqlx::Error>;

    /// 指定アクターの app.bsky.feed.post レコード一覧を at_rkey 順にページングして返す
    /// （`com.atproto.repo.listRecords` 用）。`reverse=false` は rkey 昇順（古い順）、
    /// `true` は降順（新しい順）。`cursor_rkey` は前回レスポンス最後の rkey。
    async fn list_records_by_actor(
        &self,
        actor_id: i64,
        limit: i64,
        cursor_rkey: Option<&str>,
        reverse: bool,
    ) -> Result<Vec<PostRecord>, sqlx::Error>;

    /// ID でポストとアクター情報を取得する（可視性チェック無し、内部整合性チェック専用）。
    /// HTTP公開エンドポイントからは呼ばないこと（`find_by_id_for_viewer` を使う）。
    async fn find_by_id(&self, id: i64) -> Result<Option<TimelinePost>, sqlx::Error>;

    /// `find_by_id` と同じだが `deleted_at` を問わず取得する（論理削除済みでも返す）。
    /// リポストラッパー投稿が取り消し済み（`delete_repost`で論理削除）でも、その
    /// リポストに対して過去に発生した通知自体はDBに残り続けるため、通知一覧構築時に
    /// 元のリポスト情報（`repost_of_post_id`経由で`embed_renotes`が解決する元投稿）を
    /// 復元する用途専用（`misskey::convert::build_notifications`）。通常の表示・操作では
    /// `find_by_id`/`find_by_id_for_viewer`を使うこと。
    async fn find_by_id_including_deleted(
        &self,
        id: i64,
    ) -> Result<Option<TimelinePost>, sqlx::Error>;

    /// 複数IDでポストとアクター情報を一括取得する（可視性チェック無し）。呼び出し元が
    /// 別途アクセス制御を済ませている場合のみ使うこと（DMセッション一覧の最終メッセージ取得等）。
    async fn find_by_ids(&self, ids: &[i64]) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// ID でポストとアクター情報を取得する（閲覧者の可視性チェック付き、HTTP公開エンドポイント専用）。
    /// `followers_only`/`direct` は投稿者本人または accepted フォロワーの `viewer_actor_id` のみ
    /// 取得できる。それ以外（匿名・非フォロワー）には `None` を返す（＝404 相当）。
    /// `unlisted`/`public` は無条件で返す。
    async fn find_by_id_for_viewer(
        &self,
        id: i64,
        viewer_actor_id: Option<i64>,
    ) -> Result<Option<TimelinePost>, sqlx::Error>;

    /// 指定ノートIDより前（id < note_id）の投稿を降順で取得する。`viewer_actor_id` は閲覧者の
    /// actor_id（匿名なら `None`）。`followers_only`/`direct` は投稿者本人または accepted
    /// フォロワーのみ取得できる。
    async fn context_before(
        &self,
        actor_id: i64,
        note_id: i64,
        limit: i64,
        viewer_actor_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// 指定ノートIDより後（id > note_id）の投稿を昇順で取得する。`viewer_actor_id` は
    /// `context_before` と同様。
    async fn context_after(
        &self,
        actor_id: i64,
        note_id: i64,
        limit: i64,
        viewer_actor_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// 指定ノートへの直系リプライ・引用を再帰的に取得する（#226 返信タブ）。
    /// `reply_to_post_id`/`quote_of_post_id` のいずれかが親を指す投稿を子として辿る
    /// `WITH RECURSIVE`。深さ20・件数`limit`で打ち切る。呼び出し側で親子関係から
    /// ツリーを再構築する（`reply_id`/`quote_id` を辿る）。
    async fn thread_descendants(
        &self,
        note_id: i64,
        limit: i64,
        viewer_actor_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// 指定ノートを直接参照する投稿（返信・引用・リポストのうち `kinds` で選んだもの）を
    /// 新しい順にページングして取得する（Misskey 互換 `notes/replies`・`children`・`renotes` 用）。
    /// `thread_descendants` と違い孫以降は辿らない。
    async fn referencing_posts(
        &self,
        note_id: i64,
        kinds: ReferencingKinds,
        page: super::Page,
        viewer_actor_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error>;

    /// 対象ポストへのリポスト一覧を取得する（#226 リポストタブ）。取り消し済み
    /// （`deleted_at`非NULL）も含めて履歴として返す。新しい順、`limit`件まで。
    async fn reposts_of(&self, post_id: i64, limit: i64) -> Result<Vec<RepostEntry>, sqlx::Error>;

    /// リポスト・リプライ・引用の配送先判定に使う、元ポストのメタ情報を取得する。
    async fn find_delivery_meta(&self, id: i64) -> Result<Option<PostDeliveryMeta>, sqlx::Error>;

    /// `seiran_post_uuid` / リプライ / 引用を含むローカル投稿を挿入する。
    /// `deliver_fedi`/`deliver_bsky` は投稿作成時に実際に配送対象とした値をそのまま永続化する
    /// （タイムライン表示時の配送先アイコン用、#配送先・可視性アイコン追加）。
    /// `thread_root_post_id`/`recipient_actor_ids` は`visibility='direct'`（DM）専用
    /// （direct以外は`None`/空スライスを渡すこと）。`recipient_actor_ids`は同一トランザクション内で
    /// `post_recipients` へも一括挿入する。
    async fn insert_full(&self, params: InsertFullParams<'_>) -> Result<(), sqlx::Error>;

    /// `mention_facets`（Bsky流入DIDメンションの位置情報、`[{"byteStart","byteEnd","did"}, ...]`）
    /// を更新する。ATPレコード起点の投稿作成（`com.atproto.repo.createRecord`等）専用。
    /// `insert_full` は本文からのメンション抽出（`@username`）のみでBsky facetsを扱わないため、
    /// facets由来のDIDメンションは作成後に別途この関数で反映する。
    async fn update_mention_facets(
        &self,
        post_id: i64,
        mention_facets: &serde_json::Value,
    ) -> Result<(), sqlx::Error>;

    /// リポストレコードを挿入する（`ap_object_id`の重複はDO NOTHINGで無視する。#231で
    /// リポスト対象が未解決でも箱行だけは必ず保存する設計にしたため、Announce再配送時の
    /// 冪等性を`UNIQUE(actor_id, repost_of_post_id)`だけに頼れなくなった）。
    /// `repost_of_post_id`が`None`の場合、`repost_of_ap_uri`/`repost_of_ref_status`
    /// （`"pending"`/`"gone"`、DB側で`post_reference_status`にキャスト）に未解決状態を記録する（#230）。
    /// `visibility` は元ポストから継承した値（"public"|"unlisted"）。呼び出し元が
    /// `followers_only`/`direct` を渡さないことを保証する（`create_repost` で事前に禁止）。
    async fn insert_repost(&self, params: InsertRepostParams<'_>) -> Result<(), sqlx::Error>;

    /// `pending`な参照が後から解決された（`resolved_post_id`）、または`gone`と新たに確定した
    /// （`ref_status`）場合に、該当行の`*_post_id`/`*_ref_status`を更新する（#233）。
    /// `resolved_post_id`が`Some`なら`*_post_id`を、`None`なら`ref_status`（`"gone"`想定）を
    /// 更新する。両方`None`の呼び出しは何もしない。
    async fn apply_reference_resolution(
        &self,
        post_id: i64,
        kind: ReferenceKind,
        resolved_post_id: Option<i64>,
        ref_status: Option<&str>,
    ) -> Result<(), sqlx::Error>;

    /// リポストレコードを挿入する（Bsky Jetstream `app.bsky.feed.repost` 受信時、`insert_repost`の
    /// ATP版）。`at_uri`はリポストレコード自体のURI（`at://{did}/app.bsky.feed.repost/{rkey}`）。
    /// Bskyのリポストに可視性の概念は無いため常に`public`固定。
    async fn insert_repost_bsky(
        &self,
        id: i64,
        actor_id: i64,
        at_uri: &str,
        repost_of_post_id: i64,
        created_at: DateTime<Utc>,
    ) -> Result<(), sqlx::Error>;

    /// 添付ファイルを投稿に紐付ける（ローカルアップロード済みの `media_file_id` を持つケース）。
    /// `is_sensitive` は投稿者が付けた NSFW 指定（`media_files` は同じ内容のファイルを複数の
    /// 投稿・ユーザーで共有するため、指定は添付ごとに持つ）。
    async fn attach_media(
        &self,
        post_id: i64,
        media_file_id: i64,
        position: i16,
        is_sensitive: bool,
    ) -> Result<(), sqlx::Error>;

    /// リモート添付 URL を投稿に紐付ける（`media_file_id` を持たない受信投稿用）。
    /// `mime_type` は AP attachment の `mediaType`（判別できなければ推定値）。
    /// `thumbnail_url` は Bsky の動画添付（`app.bsky.embed.video`）等、本体 URL とは別に
    /// サムネイル URL を持つケース向け（無ければ `None`）。
    /// `is_gif` は GIF アニメ由来（Tenor/Klipy、または `presentation:"gif"`）で、
    /// フロントが自動再生・ミュート・ループ・コントロール無し表示に切り替える。
    async fn attach_remote_media_url(
        &self,
        post_id: i64,
        media: &RemoteAttachment<'_>,
    ) -> Result<(), sqlx::Error>;

    /// 指定アクターが `note_id` に対して行ったリポストの取り消しに必要な情報を取得する。
    async fn find_repost_undo_info(
        &self,
        actor_id: i64,
        note_id: i64,
    ) -> Result<Option<RepostUndoInfo>, sqlx::Error>;

    /// 投稿削除に必要な情報（所有者チェック・AP/ATP配送要否判定用）を取得する。
    async fn find_delete_info(&self, id: i64) -> Result<Option<PostDeleteInfo>, sqlx::Error>;

    /// 投稿を id で論理削除する。
    async fn soft_delete_by_id(&self, id: i64) -> Result<(), sqlx::Error>;

    /// 投稿を `ap_object_id` で論理削除する（Undo(Announce) 受信時）。返り値は削除行数。
    async fn soft_delete_by_ap_object_id(&self, ap_object_id: &str) -> Result<u64, sqlx::Error>;

    /// `seiran_post_uuid` から (id, ap_object_id) を取得する（seiran 間マージ判定用）。
    async fn find_by_seiran_uuid(
        &self,
        uuid: &str,
    ) -> Result<Option<(i64, Option<String>)>, sqlx::Error>;

    /// `ap_object_id` を更新する（seiran_uuid マージで AP 側が後着した場合）。
    async fn update_ap_object_id(&self, id: i64, ap_object_id: &str) -> Result<(), sqlx::Error>;

    /// `at_uri` から id を取得する（ブリッジ重複検知用）。
    async fn find_id_by_at_uri(&self, at_uri: &str) -> Result<Option<i64>, sqlx::Error>;

    /// `ap_object_id` または `at_uri` から id を取得する（Announce の元ポスト検索用）。
    async fn find_id_by_ap_or_at_uri(&self, uri: &str) -> Result<Option<i64>, sqlx::Error>;

    /// `ap_object_id` から (id, actor_id) を取得する（Like/EmojiReact の対象ポスト特定用）。
    async fn find_id_and_actor_by_ap_object_id(
        &self,
        ap_object_id: &str,
    ) -> Result<Option<(i64, i64)>, sqlx::Error>;

    /// `at_uri` を持つ投稿を論理削除する（ATP `app.bsky.feed.post` の delete commit 受信用）。
    /// 返り値は (id, actor_id)。既に削除済み/該当なしなら None。
    async fn soft_delete_by_at_uri(&self, at_uri: &str) -> Result<Option<(i64, i64)>, sqlx::Error>;

    /// `at_uri` から (id, actor_id) を取得する（ATP `app.bsky.feed.like` の対象ポスト特定用）。
    async fn find_id_and_actor_by_at_uri(
        &self,
        at_uri: &str,
    ) -> Result<Option<(i64, i64)>, sqlx::Error>;

    /// リモートから受信したノートを、重複排除メタ（seiran_uuid・ループバック/ブリッジ紐付け）付きで挿入する。
    /// `ap_object_id` が既存なら何もしない。
    /// `emoji_map` は本文中のカスタム絵文字（`:shortcode:`）→画像URLのマップ（AP `tag` 配列由来、
    /// 無ければ空オブジェクト）。
    /// `reply_to_post_id`はAP `inReplyTo`から解決した親ポストID（Fedi受信投稿にも設定する）。
    /// `thread_root_post_id`/`recipient_actor_ids`は`visibility='direct'`（DM受信）専用
    /// （direct以外は`None`/空スライスを渡すこと）。
    async fn insert_remote_with_dedup(
        &self,
        params: InsertRemoteWithDedupParams<'_>,
    ) -> Result<(), sqlx::Error>;

    /// `seiranPost`相互一致マージ（#237）で、既に別々の行として存在していた
    /// AP起源行とATP起源行を1行へ統合する同期部分（`docs/protocols.md` 5節
    /// 「マージ成立時のクリーンアップ」参照）。呼び出し元がadvisory lock保持中に呼ぶこと。
    ///
    /// `survivor_id`（生き残る行）へ`ap_object_id`/`at_uri`の両方を確定させ、
    /// `doomed_id`（削除予定行）は当該列をNULL化した上で`parent_original_post_id`を
    /// survivorへ張り替え・論理削除する。実際の関連テーブルのFK付け替え・カウンタ調整・
    /// 物理削除は非同期ジョブ（`Job::PostMergeCleanup`）に委譲する。
    async fn finalize_post_merge(
        &self,
        survivor_id: i64,
        doomed_id: i64,
        ap_object_id: &str,
        at_uri: &str,
    ) -> Result<(), sqlx::Error>;

    async fn set_fedi_content_metadata(
        &self,
        post_id: i64,
        content_warning: Option<&str>,
        poll: Option<&serde_json::Value>,
    ) -> Result<(), sqlx::Error>;

    /// 候補`post_id`群のうち、リモートアンケートの生存監視フォールバック
    /// （`Job::PollFetch`）の対象となるものを返す。`poll_update_received=false`
    /// （Update(Question)を一度も受理していない＝未対応実装の可能性）かつ`poll_fetched_at`が
    /// その投稿ごとの`threshold`より古いものが対象。`threshold`は呼び出し側（`handlers::notes::
    /// queries::enqueue_stale_poll_fetches`）が「締切前=直近10分より古いか」「締切後=締切時刻
    /// より古いか（＝締切後まだ一度も取得できていないか）」を投稿ごとに計算して渡す
    /// （締切前に取り逃した票数を締切後も永久に取り戻せなくなるのを防ぐため、一律の
    /// カットオフではなく投稿ごとの`threshold`にしている）。
    async fn find_stale_remote_poll_post_ids(
        &self,
        candidates: &[(i64, DateTime<Utc>)],
    ) -> Result<Vec<i64>, sqlx::Error>;
}

pub struct PgPostRepository {
    pool: PgPool,
}

impl PgPostRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl PostRepository for PgPostRepository {
    async fn insert(
        &self,
        id: i64,
        actor_id: i64,
        body: &str,
        ap_object_id: &str,
        created_at: DateTime<Utc>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "WITH inserted AS (
                 INSERT INTO posts (id, actor_id, body, ap_object_id, created_at)
                 VALUES ($1, $2, $3, $4, $5)
                 RETURNING actor_id
             )
             UPDATE actors SET notes_count = notes_count + 1
             WHERE id = (SELECT actor_id FROM inserted)",
        )
        .bind(id)
        .bind(actor_id)
        .bind(body)
        .bind(ap_object_id)
        .bind(created_at)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn home_timeline(
        &self,
        actor_id: i64,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        // `actor_id = $1 OR actor_id IN (follows...)` を素朴に `ORDER BY id DESC LIMIT` すると、
        // posts 全体（Bsky Jetstream 経由で無関係なリモート投稿を含め100万行超）を id 降順に
        // スキャンしながら1行ずつフィルタする実行計画になり、フォロー中の投稿が疎なほど
        // 大量の無関係行を読み飛ばすまで終わらない。候補の取り出し方は feed.rs 参照。
        let source = super::feed::FeedSource::Following {
            viewer_actor_id: actor_id,
            exclude_direct,
        };
        let page = super::feed::FeedPage {
            limit,
            until_id,
            since_id,
        };
        let ids = super::feed::feed_candidate_ids(&self.pool, source, page).await?;
        super::feed::fetch_feed_posts(&self.pool, &ids).await
    }

    async fn local_timeline(
        &self,
        viewer_actor_id: Option<i64>,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(
            concat!("SELECT ", crate::timeline_post_columns!(), "
             FROM posts p ", crate::timeline_post_joins!(), "
             WHERE p.is_local = true AND p.deleted_at IS NULL
               AND p.id < COALESCE($2::bigint, 9223372036854775807)
               AND p.id > COALESCE($3::bigint, 0)
               AND p.visibility NOT IN ('unlisted', 'followers_only')
               AND ($1::bigint IS NULL OR p.actor_id = $1 OR NOT actor_is_hidden_for_viewer($1, p.actor_id))
               AND ($1::bigint IS NULL OR NOT ((p.repost_of_post_id IS NOT NULL OR p.repost_of_ap_uri IS NOT NULL) AND repost_is_muted_for_viewer($1, p.actor_id)))
               AND ($1::bigint IS NULL OR ", crate::repost_target_not_hidden_sql!("$1"), ")
               AND post_is_visible_to($1, p.actor_id, p.visibility::text, p.id, $5)
             ORDER BY p.id DESC LIMIT $4"),
        )
        .bind(viewer_actor_id)
        .bind(until_id)
        .bind(since_id)
        .bind(limit)
        .bind(exclude_direct)
        .fetch_all(&self.pool)
        .await
    }

    async fn local_timeline_for_moderation(
        &self,
        viewer_actor_id: i64,
        page: super::Page,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        // 可視性を`post_is_visible_to`で判定しないのは、閲覧範囲外の投稿を管理者に見せること
        // 自体がこのクエリの目的だから。`direct`だけは常に除外する。
        sqlx::query_as::<_, TimelinePost>(
            concat!("SELECT ", crate::timeline_post_columns!(), "
             FROM posts p ", crate::timeline_post_joins!(), "
             WHERE p.is_local = true AND p.deleted_at IS NULL
               AND p.id < COALESCE($2::bigint, 9223372036854775807)
               AND p.id > COALESCE($3::bigint, 0)
               AND p.visibility <> 'direct'
               AND (p.actor_id = $1 OR NOT actor_is_hidden_for_viewer($1, p.actor_id))
               AND NOT ((p.repost_of_post_id IS NOT NULL OR p.repost_of_ap_uri IS NOT NULL) AND repost_is_muted_for_viewer($1, p.actor_id))
               AND ", crate::repost_target_not_hidden_sql!("$1"), "
             ORDER BY p.id DESC LIMIT $4"),
        )
        .bind(viewer_actor_id)
        .bind(page.until_id)
        .bind(page.since_id)
        .bind(page.limit)
        .fetch_all(&self.pool)
        .await
    }

    async fn social_timeline(
        &self,
        actor_id: i64,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        // home_timeline と同じフォロー中の候補と、ローカル全体（`idx_posts_local_active`）の
        // 候補をそれぞれ最大 limit 件取り、合わせて新しい順に limit 件にする（#78）。
        let source = super::feed::FeedSource::Following {
            viewer_actor_id: actor_id,
            exclude_direct,
        };
        let page = super::feed::FeedPage {
            limit,
            until_id,
            since_id,
        };
        let mut ids = super::feed::feed_candidate_ids(&self.pool, source, page).await?;
        let local_ids: Vec<i64> = sqlx::query_scalar(concat!(
            "SELECT p.id
             FROM posts p
             WHERE p.is_local = true AND p.deleted_at IS NULL
               AND p.id < COALESCE($2::bigint, 9223372036854775807)
               AND p.id > COALESCE($3::bigint, 0)
               AND (p.visibility != 'unlisted' OR p.actor_id = $1)
               AND (p.actor_id = $1 OR NOT actor_is_hidden_for_viewer($1, p.actor_id))
               AND NOT ((p.repost_of_post_id IS NOT NULL OR p.repost_of_ap_uri IS NOT NULL) AND repost_is_muted_for_viewer($1, p.actor_id))
               AND ",
            crate::repost_target_not_hidden_sql!("$1"),
            "
               AND post_is_visible_to($1, p.actor_id, p.visibility::text, p.id, $5)
             ORDER BY p.id DESC LIMIT $4"
        ))
        .bind(actor_id)
        .bind(until_id)
        .bind(since_id)
        .bind(limit)
        .bind(exclude_direct)
        .fetch_all(&self.pool)
        .await?;
        ids.extend(local_ids);
        ids.sort_unstable_by(|a, b| b.cmp(a));
        ids.dedup();
        ids.truncate(limit.max(0) as usize);
        super::feed::fetch_feed_posts(&self.pool, &ids).await
    }

    async fn global_timeline(
        &self,
        viewer_actor_id: Option<i64>,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        // local_timeline から `is_local = true` 条件のみを外し、拒否サーバーのアクター
        // （`actor_is_kept_off_public_feeds`）を除いたもの（#78）。
        sqlx::query_as::<_, TimelinePost>(
            concat!("SELECT ", crate::timeline_post_columns!(), "
             FROM posts p ", crate::timeline_post_joins!(), "
             WHERE p.deleted_at IS NULL
               AND p.id < COALESCE($2::bigint, 9223372036854775807)
               AND p.id > COALESCE($3::bigint, 0)
               AND p.visibility NOT IN ('unlisted', 'followers_only')
               AND NOT actor_is_kept_off_public_feeds(p.actor_id)
               AND ($1::bigint IS NULL OR p.actor_id = $1 OR NOT actor_is_hidden_for_viewer($1, p.actor_id))
               AND ($1::bigint IS NULL OR NOT ((p.repost_of_post_id IS NOT NULL OR p.repost_of_ap_uri IS NOT NULL) AND repost_is_muted_for_viewer($1, p.actor_id)))
               AND ($1::bigint IS NULL OR ", crate::repost_target_not_hidden_sql!("$1"), ")
               AND post_is_visible_to($1, p.actor_id, p.visibility::text, p.id, $5)
             ORDER BY p.id DESC LIMIT $4"),
        )
        .bind(viewer_actor_id)
        .bind(until_id)
        .bind(since_id)
        .bind(limit)
        .bind(exclude_direct)
        .fetch_all(&self.pool)
        .await
    }

    async fn recent_by_actor(
        &self,
        actor_id: i64,
        limit: i64,
    ) -> Result<Vec<PostSummary>, sqlx::Error> {
        sqlx::query_as::<_, PostSummary>(
            "SELECT id, body, created_at FROM posts
             WHERE actor_id = $1 AND deleted_at IS NULL
             ORDER BY id DESC LIMIT $2",
        )
        .bind(actor_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    async fn timeline_by_actor(
        &self,
        actor_id: i64,
        viewer_actor_id: Option<i64>,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
        exclude_direct: bool,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        let page = super::Page {
            limit,
            until_id,
            since_id,
        };
        self.timeline_by_actor_filtered(
            actor_id,
            viewer_actor_id,
            page,
            exclude_direct,
            &ProfileFeedFilter::default(),
        )
        .await
    }

    async fn timeline_by_actor_filtered(
        &self,
        actor_id: i64,
        viewer_actor_id: Option<i64>,
        page: super::Page,
        exclude_direct: bool,
        filter: &ProfileFeedFilter,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(concat!(
            "SELECT ",
            crate::timeline_post_columns!(),
            "
             FROM posts p
             ",
            crate::timeline_post_joins!(),
            "
             WHERE p.actor_id = $1 AND p.deleted_at IS NULL
               AND p.id < COALESCE($3::bigint, 9223372036854775807)
               AND p.id > COALESCE($4::bigint, 0)
               AND ($2::bigint IS NULL OR p.actor_id = $2 OR NOT actor_profile_is_hidden_for_viewer($2, $1))
               AND post_is_visible_to($2, p.actor_id, p.visibility::text, p.id, $6)
               ",
            profile_feed_filter_sql!(),
            "
             ORDER BY p.id DESC
             LIMIT $5"
        ))
        .bind(actor_id)
        .bind(viewer_actor_id)
        .bind(page.until_id)
        .bind(page.since_id)
        .bind(page.limit)
        .bind(exclude_direct)
        .bind(filter.kinds.as_deref())
        .bind(filter.media.as_deref())
        .fetch_all(&self.pool)
        .await
    }

    async fn mentions_timeline(
        &self,
        actor_id: i64,
        specified_only: bool,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(
            concat!("SELECT ", crate::timeline_post_columns!(), "
             FROM posts p
             ", crate::timeline_post_joins!(), "
             WHERE p.deleted_at IS NULL
               AND p.actor_id != $1
               AND p.id < COALESCE($3::bigint, 9223372036854775807)
               AND p.id > COALESCE($4::bigint, 0)
               AND (
                 (p.visibility = 'direct' AND EXISTS (
                     SELECT 1 FROM post_recipients pr WHERE pr.post_id = p.id AND pr.actor_id = $1
                 ))
                 OR (NOT $2 AND EXISTS (
                     SELECT 1 FROM notifications n
                     WHERE n.note_id = p.id AND n.recipient_actor_id = $1 AND n.type IN ('mention', 'reply')
                 ))
               )
             ORDER BY p.id DESC
             LIMIT $5"),
        )
        .bind(actor_id)
        .bind(specified_only)
        .bind(until_id)
        .bind(since_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    async fn find_record(&self, did: &str, rkey: &str) -> Result<Option<PostRecord>, sqlx::Error> {
        sqlx::query_as::<_, PostRecord>(
            "SELECT p.body, p.created_at, p.at_uri, p.at_cid, p.at_rkey
             FROM posts p
             JOIN actors a ON a.id = p.actor_id
             LEFT JOIN media_files amf ON amf.id = a.avatar_media_id
             LEFT JOIN storage_providers asp ON asp.id = amf.storage_provider_id
             WHERE a.at_did = $1 AND p.at_rkey = $2 AND p.deleted_at IS NULL
             LIMIT 1",
        )
        .bind(did)
        .bind(rkey)
        .fetch_optional(&self.pool)
        .await
    }

    async fn list_records_by_actor(
        &self,
        actor_id: i64,
        limit: i64,
        cursor_rkey: Option<&str>,
        reverse: bool,
    ) -> Result<Vec<PostRecord>, sqlx::Error> {
        if reverse {
            sqlx::query_as::<_, PostRecord>(
                "SELECT p.body, p.created_at, p.at_uri, p.at_cid, p.at_rkey
                 FROM posts p
                 WHERE p.actor_id = $1 AND p.deleted_at IS NULL AND p.at_rkey IS NOT NULL
                   AND ($3::text IS NULL OR p.at_rkey < $3)
                 ORDER BY p.at_rkey DESC
                 LIMIT $2",
            )
            .bind(actor_id)
            .bind(limit)
            .bind(cursor_rkey)
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query_as::<_, PostRecord>(
                "SELECT p.body, p.created_at, p.at_uri, p.at_cid, p.at_rkey
                 FROM posts p
                 WHERE p.actor_id = $1 AND p.deleted_at IS NULL AND p.at_rkey IS NOT NULL
                   AND ($3::text IS NULL OR p.at_rkey > $3)
                 ORDER BY p.at_rkey ASC
                 LIMIT $2",
            )
            .bind(actor_id)
            .bind(limit)
            .bind(cursor_rkey)
            .fetch_all(&self.pool)
            .await
        }
    }

    async fn find_by_id(&self, id: i64) -> Result<Option<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(concat!(
            "SELECT ",
            crate::timeline_post_columns!(),
            ", a.suspended_at AS actor_suspended_at
             FROM posts p ",
            crate::timeline_post_joins!(),
            "
             WHERE p.id = $1 AND p.deleted_at IS NULL
             LIMIT 1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_by_id_including_deleted(
        &self,
        id: i64,
    ) -> Result<Option<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(concat!(
            "SELECT ",
            crate::timeline_post_columns!(),
            "
             FROM posts p ",
            crate::timeline_post_joins!(),
            "
             WHERE p.id = $1
             LIMIT 1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_by_ids(&self, ids: &[i64]) -> Result<Vec<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(concat!(
            "SELECT ",
            crate::timeline_post_columns!(),
            "
             FROM posts p ",
            crate::timeline_post_joins!(),
            "
             WHERE p.id = ANY($1) AND p.deleted_at IS NULL"
        ))
        .bind(ids)
        .fetch_all(&self.pool)
        .await
    }

    async fn find_by_id_for_viewer(
        &self,
        id: i64,
        viewer_actor_id: Option<i64>,
    ) -> Result<Option<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(concat!(
            "SELECT ",
            crate::timeline_post_columns!(),
            ", a.suspended_at AS actor_suspended_at
             FROM posts p ",
            crate::timeline_post_joins!(),
            "
             WHERE p.id = $1 AND p.deleted_at IS NULL
               AND post_is_visible_to($2, p.actor_id, p.visibility::text, p.id, false)
             LIMIT 1"
        ))
        .bind(id)
        .bind(viewer_actor_id)
        .fetch_optional(&self.pool)
        .await
    }

    async fn context_before(
        &self,
        actor_id: i64,
        note_id: i64,
        limit: i64,
        viewer_actor_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(
            concat!("SELECT ", crate::timeline_post_columns!(), "
             FROM posts p
             ", crate::timeline_post_joins!(), "
             WHERE p.actor_id = $1 AND p.id < $2 AND p.deleted_at IS NULL
               AND ($4::bigint IS NULL OR p.actor_id = $4 OR NOT actor_is_hidden_for_viewer($4, p.actor_id))
               AND post_is_visible_to($4, p.actor_id, p.visibility::text, p.id, false)
             ORDER BY p.id DESC
             LIMIT $3"),
        )
        .bind(actor_id)
        .bind(note_id)
        .bind(limit)
        .bind(viewer_actor_id)
        .fetch_all(&self.pool)
        .await
    }

    async fn context_after(
        &self,
        actor_id: i64,
        note_id: i64,
        limit: i64,
        viewer_actor_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(
            concat!("SELECT ", crate::timeline_post_columns!(), "
             FROM posts p
             ", crate::timeline_post_joins!(), "
             WHERE p.actor_id = $1 AND p.id > $2 AND p.deleted_at IS NULL
               AND ($4::bigint IS NULL OR p.actor_id = $4 OR NOT actor_is_hidden_for_viewer($4, p.actor_id))
               AND post_is_visible_to($4, p.actor_id, p.visibility::text, p.id, false)
             ORDER BY p.id ASC
             LIMIT $3"),
        )
        .bind(actor_id)
        .bind(note_id)
        .bind(limit)
        .bind(viewer_actor_id)
        .fetch_all(&self.pool)
        .await
    }

    async fn thread_descendants(
        &self,
        note_id: i64,
        limit: i64,
        viewer_actor_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(
            concat!("WITH RECURSIVE descendants AS (
                 SELECT p.id, 1 AS depth
                 FROM posts p
                 WHERE (p.reply_to_post_id = $1 OR p.quote_of_post_id = $1)
                   AND p.deleted_at IS NULL
                   AND ($3::bigint IS NULL OR p.actor_id = $3 OR NOT actor_is_hidden_for_viewer($3, p.actor_id))
                   AND post_is_visible_to($3, p.actor_id, p.visibility::text, p.id, false)
                 UNION ALL
                 SELECT p.id, d.depth + 1
                 FROM posts p
                 JOIN descendants d ON (p.reply_to_post_id = d.id OR p.quote_of_post_id = d.id)
                 WHERE p.deleted_at IS NULL AND d.depth < 20
                   AND ($3::bigint IS NULL OR p.actor_id = $3 OR NOT actor_is_hidden_for_viewer($3, p.actor_id))
                   AND post_is_visible_to($3, p.actor_id, p.visibility::text, p.id, false)
             )
             SELECT ", crate::timeline_post_columns!(), "
             FROM descendants d
             JOIN posts p ON p.id = d.id
             ", crate::timeline_post_joins!(), "
             ORDER BY d.depth, p.id
             LIMIT $2"),
        )
        .bind(note_id)
        .bind(limit)
        .bind(viewer_actor_id)
        .fetch_all(&self.pool)
        .await
    }

    async fn referencing_posts(
        &self,
        note_id: i64,
        kinds: ReferencingKinds,
        page: super::Page,
        viewer_actor_id: Option<i64>,
    ) -> Result<Vec<TimelinePost>, sqlx::Error> {
        sqlx::query_as::<_, TimelinePost>(concat!(
            "SELECT ",
            crate::timeline_post_columns!(),
            "
             FROM posts p
             ",
            crate::timeline_post_joins!(),
            "
             WHERE ((p.reply_to_post_id = $1 AND $6)
                 OR (p.quote_of_post_id = $1 AND $7)
                 OR (p.repost_of_post_id = $1 AND $8))
               AND p.deleted_at IS NULL
               AND p.id < COALESCE($2::bigint, 9223372036854775807)
               AND p.id > COALESCE($3::bigint, 0)
               AND ($5::bigint IS NULL OR p.actor_id = $5 OR NOT actor_is_hidden_for_viewer($5, p.actor_id))
               AND post_is_visible_to($5, p.actor_id, p.visibility::text, p.id, false)
             ORDER BY p.id DESC
             LIMIT $4"
        ))
        .bind(note_id)
        .bind(page.until_id)
        .bind(page.since_id)
        .bind(page.limit)
        .bind(viewer_actor_id)
        .bind(kinds.replies)
        .bind(kinds.quotes)
        .bind(kinds.reposts)
        .fetch_all(&self.pool)
        .await
    }

    async fn reposts_of(&self, post_id: i64, limit: i64) -> Result<Vec<RepostEntry>, sqlx::Error> {
        sqlx::query_as::<_, RepostEntry>(
            "SELECT p.id, p.actor_id, a.username, a.domain, a.display_name, a.emoji_map,
                    a.actor_type::text AS actor_type,
                    COALESCE(rtrim(asp.public_url, '/') || '/' || amf.storage_key, a.avatar_url) AS avatar_url,
                    p.created_at, p.deleted_at
             FROM posts p
             JOIN actors a ON a.id = p.actor_id
             LEFT JOIN media_files amf ON amf.id = a.avatar_media_id
             LEFT JOIN storage_providers asp ON asp.id = amf.storage_provider_id
             WHERE p.repost_of_post_id = $1
             ORDER BY p.id DESC
             LIMIT $2",
        )
        .bind(post_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    async fn find_delivery_meta(&self, id: i64) -> Result<Option<PostDeliveryMeta>, sqlx::Error> {
        sqlx::query_as::<_, PostDeliveryMeta>(
            "SELECT p.actor_id, p.ap_object_id, p.at_uri, p.at_cid,
                    a.domain, a.actor_type::text AS actor_type, a.display_name, a.username, p.body,
                    COALESCE(rtrim(asp.public_url, '/') || '/' || amf.storage_key, a.avatar_url) AS avatar_url,
                    (
                        SELECT COALESCE(
                            rtrim(msp.public_url, '/') || '/' || mf.storage_key,
                            pa.remote_url
                        )
                        FROM post_attachments pa
                        LEFT JOIN media_files mf ON mf.id = pa.media_file_id
                        LEFT JOIN storage_providers msp ON msp.id = mf.storage_provider_id
                        WHERE pa.post_id = p.id
                          AND COALESCE(mf.mime_type, pa.remote_mime_type, '') LIKE 'image/%'
                        ORDER BY pa.position
                        LIMIT 1
                    ) AS first_image_url,
                    p.visibility::text AS visibility, p.thread_root_post_id,
                    p.deliver_fedi, p.deliver_bsky,
                    p.bridge_of_post_id, p.ap_bridge_post_id, p.atp_bridge_post_id
             FROM posts p
             JOIN actors a ON a.id = p.actor_id
             LEFT JOIN media_files amf ON amf.id = a.avatar_media_id
             LEFT JOIN storage_providers asp ON asp.id = amf.storage_provider_id
             WHERE p.id = $1 AND p.deleted_at IS NULL
             LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
    }

    async fn insert_full(&self, params: InsertFullParams<'_>) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO posts (id, actor_id, body, ap_object_id, seiran_post_uuid, reply_to_post_id, quote_of_post_id, created_at, visibility, deliver_fedi, deliver_bsky, thread_root_post_id, emoji_map, poll, content_warning, language, scheduled_post_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::post_visibility_enum, $10, $11, $12, $13, $14, $15, $16, $17)",
        )
        .bind(params.id)
        .bind(params.actor_id)
        .bind(params.body)
        .bind(params.ap_object_id)
        .bind(params.seiran_post_uuid)
        .bind(params.reply_to_post_id)
        .bind(params.quote_of_post_id)
        .bind(params.created_at)
        .bind(params.visibility)
        .bind(params.deliver_fedi)
        .bind(params.deliver_bsky)
        .bind(params.thread_root_post_id)
        .bind(params.emoji_map)
        .bind(params.poll)
        .bind(params.content_warning)
        .bind(params.language)
        .bind(params.scheduled_post.map(|s| s.id))
        .execute(&mut *tx)
        .await?;

        // 予約投稿の実行: 読んだ版の予約行を同じトランザクションで消す。消せなければ（実行中に
        // 取り消し・編集された）投稿ごと取り消す。トランザクションを落とせば投稿も残らない。
        if let Some(source) = params.scheduled_post {
            crate::repository::scheduled_post::delete_for_publish(&mut tx, source).await?;
        }

        if !params.recipient_actor_ids.is_empty() {
            sqlx::query(
                "INSERT INTO post_recipients (post_id, actor_id) SELECT $1, unnest($2::bigint[])",
            )
            .bind(params.id)
            .bind(params.recipient_actor_ids)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query("UPDATE actors SET notes_count = notes_count + 1 WHERE id = $1")
            .bind(params.actor_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await
    }

    async fn update_mention_facets(
        &self,
        post_id: i64,
        mention_facets: &serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE posts SET mention_facets = $1 WHERE id = $2")
            .bind(mention_facets)
            .bind(post_id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    async fn apply_reference_resolution(
        &self,
        post_id: i64,
        kind: ReferenceKind,
        resolved_post_id: Option<i64>,
        ref_status: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let (post_id_col, _uri_col, status_col) = kind.columns();
        if let Some(resolved) = resolved_post_id {
            let sql = format!("UPDATE posts SET {post_id_col} = $1 WHERE id = $2");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(resolved)
                .bind(post_id)
                .execute(&self.pool)
                .await?;
        } else if let Some(status) = ref_status {
            let sql =
                format!("UPDATE posts SET {status_col} = $1::post_reference_status WHERE id = $2");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(status)
                .bind(post_id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    async fn insert_repost(&self, params: InsertRepostParams<'_>) -> Result<(), sqlx::Error> {
        sqlx::query(
            "WITH inserted AS (
                 INSERT INTO posts (id, actor_id, body, ap_object_id, repost_of_post_id, created_at, visibility, repost_of_ap_uri, repost_of_ref_status)
                 VALUES ($1, $2, '', $3, $4, $5, $6::post_visibility_enum, $7, $8::post_reference_status)
                 ON CONFLICT (ap_object_id) DO NOTHING
                 RETURNING actor_id
             )
             UPDATE actors SET notes_count = notes_count + 1
             WHERE id = (SELECT actor_id FROM inserted)",
        )
        .bind(params.id)
        .bind(params.actor_id)
        .bind(params.ap_object_id)
        .bind(params.repost_of_post_id)
        .bind(params.created_at)
        .bind(params.visibility)
        .bind(params.repost_of_ap_uri)
        .bind(params.repost_of_ref_status)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn insert_repost_bsky(
        &self,
        id: i64,
        actor_id: i64,
        at_uri: &str,
        repost_of_post_id: i64,
        created_at: DateTime<Utc>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "WITH inserted AS (
                 INSERT INTO posts (id, actor_id, body, at_uri, repost_of_post_id, created_at, visibility)
                 VALUES ($1, $2, '', $3, $4, $5, 'public')
                 RETURNING actor_id
             )
             UPDATE actors SET notes_count = notes_count + 1
             WHERE id = (SELECT actor_id FROM inserted)",
        )
        .bind(id)
        .bind(actor_id)
        .bind(at_uri)
        .bind(repost_of_post_id)
        .bind(created_at)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn attach_media(
        &self,
        post_id: i64,
        media_file_id: i64,
        position: i16,
        is_sensitive: bool,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO post_attachments (post_id, media_file_id, position, is_sensitive) VALUES ($1, $2, $3, $4)",
        )
        .bind(post_id)
        .bind(media_file_id)
        .bind(position)
        .bind(is_sensitive)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn attach_remote_media_url(
        &self,
        post_id: i64,
        media: &RemoteAttachment<'_>,
    ) -> Result<(), sqlx::Error> {
        let RemoteAttachment {
            url,
            mime_type,
            thumbnail_url,
            is_sensitive,
            is_gif,
            position,
        } = *media;
        sqlx::query(
            "INSERT INTO post_attachments (post_id, media_file_id, remote_url, remote_mime_type, remote_thumbnail_url, is_sensitive, is_gif, position)
             VALUES ($1, NULL, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (post_id, position) DO NOTHING",
        )
        .bind(post_id)
        .bind(url)
        .bind(mime_type)
        .bind(thumbnail_url)
        .bind(is_sensitive)
        .bind(is_gif)
        .bind(position)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn find_repost_undo_info(
        &self,
        actor_id: i64,
        note_id: i64,
    ) -> Result<Option<RepostUndoInfo>, sqlx::Error> {
        sqlx::query_as::<_, RepostUndoInfo>(
            "SELECT p.id AS repost_id, p.ap_object_id AS repost_ap_id,
                    p.atp_repost_rkey, p.at_rkey,
                    orig.ap_object_id AS orig_ap_id, orig.at_uri AS orig_at_uri
             FROM posts p
             JOIN posts orig ON orig.id = p.repost_of_post_id
             WHERE p.actor_id = $1 AND p.repost_of_post_id = $2 AND p.deleted_at IS NULL
             LIMIT 1",
        )
        .bind(actor_id)
        .bind(note_id)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_delete_info(&self, id: i64) -> Result<Option<PostDeleteInfo>, sqlx::Error> {
        sqlx::query_as::<_, PostDeleteInfo>(
            "SELECT actor_id, deliver_fedi, visibility::text AS visibility, at_rkey
             FROM posts
             WHERE id = $1 AND deleted_at IS NULL
             LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
    }

    async fn soft_delete_by_id(&self, id: i64) -> Result<(), sqlx::Error> {
        // `deleted_at IS NULL` ガードで「実際に未削除→削除済みへ遷移したか」を判定し、
        // 既に削除済みの行への重複呼び出しでnotes_countを二重に減らさないようにする。
        //
        // `touched` は添付メディアの猶予期間: 論理削除済みポストの添付は孤立判定で参照に数えない
        // （`maintenance::ORPHANED_MEDIA_FILE_CONDITION`）ので、更新しないと古いメディアが
        // 削除直後に GC され、削除して編集再投稿で添付を使い回せない。削除と同じ1文で更新して
        // 「更新前に GC が割り込む」余地を作らない。
        sqlx::query(
            "WITH touched AS (
                 UPDATE media_files SET last_uploaded_at = now()
                 WHERE EXISTS (
                     SELECT 1 FROM post_attachments pa
                     WHERE pa.post_id = $1 AND pa.media_file_id = media_files.id
                 )
                 RETURNING id
             ), deleted AS (
                 UPDATE posts SET deleted_at = NOW() WHERE id = $1 AND deleted_at IS NULL
                 RETURNING actor_id
             )
             UPDATE actors SET notes_count = GREATEST(notes_count - 1, 0)
             WHERE id = (SELECT actor_id FROM deleted)",
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn soft_delete_by_ap_object_id(&self, ap_object_id: &str) -> Result<u64, sqlx::Error> {
        // `ap_object_id` はUNIQUE制約があるため高々1行のみ対象。`deleted_at IS NULL`
        // ガードで重複Delete受信時の二重デクリメントを防ぐ（soft_delete_by_id参照）。
        let result = sqlx::query(
            "WITH deleted AS (
                 UPDATE posts SET deleted_at = NOW()
                 WHERE ap_object_id = $1 AND deleted_at IS NULL
                 RETURNING actor_id
             )
             UPDATE actors SET notes_count = GREATEST(notes_count - 1, 0)
             WHERE id = (SELECT actor_id FROM deleted)",
        )
        .bind(ap_object_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    async fn soft_delete_by_at_uri(&self, at_uri: &str) -> Result<Option<(i64, i64)>, sqlx::Error> {
        // `decremented` CTEは最終SELECTからLEFT JOINで参照することで実行を保証する
        // （どこからも参照されないdata-modifying CTEはPostgresが実行しない可能性があるため）。
        sqlx::query_as::<_, (i64, i64)>(
            "WITH deleted AS (
                 UPDATE posts SET deleted_at = NOW() WHERE at_uri = $1 AND deleted_at IS NULL
                 RETURNING id, actor_id
             ),
             decremented AS (
                 UPDATE actors SET notes_count = GREATEST(notes_count - 1, 0)
                 WHERE id = (SELECT actor_id FROM deleted)
                 RETURNING 1
             )
             SELECT deleted.id, deleted.actor_id FROM deleted LEFT JOIN decremented ON true",
        )
        .bind(at_uri)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_by_seiran_uuid(
        &self,
        uuid: &str,
    ) -> Result<Option<(i64, Option<String>)>, sqlx::Error> {
        let row: Option<(i64, Option<String>)> = sqlx::query_as(
            "SELECT id, ap_object_id FROM posts WHERE seiran_post_uuid = $1 LIMIT 1",
        )
        .bind(uuid)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn update_ap_object_id(&self, id: i64, ap_object_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE posts SET ap_object_id = $1 WHERE id = $2")
            .bind(ap_object_id)
            .bind(id)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    async fn find_id_by_at_uri(&self, at_uri: &str) -> Result<Option<i64>, sqlx::Error> {
        sqlx::query_scalar::<_, i64>("SELECT id FROM posts WHERE at_uri = $1 LIMIT 1")
            .bind(at_uri)
            .fetch_optional(&self.pool)
            .await
    }

    async fn find_id_by_ap_or_at_uri(&self, uri: &str) -> Result<Option<i64>, sqlx::Error> {
        sqlx::query_scalar::<_, i64>(
            "SELECT id FROM posts WHERE ap_object_id = $1 OR at_uri = $1 LIMIT 1",
        )
        .bind(uri)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_id_and_actor_by_ap_object_id(
        &self,
        ap_object_id: &str,
    ) -> Result<Option<(i64, i64)>, sqlx::Error> {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT id, actor_id FROM posts WHERE ap_object_id = $1 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(ap_object_id)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_id_and_actor_by_at_uri(
        &self,
        at_uri: &str,
    ) -> Result<Option<(i64, i64)>, sqlx::Error> {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT id, actor_id FROM posts WHERE at_uri = $1 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(at_uri)
        .fetch_optional(&self.pool)
        .await
    }

    async fn insert_remote_with_dedup(
        &self,
        params: InsertRemoteWithDedupParams<'_>,
    ) -> Result<(), sqlx::Error> {
        crate::unique_retry::retry_on_unique_violation(|| {
            self.insert_remote_with_dedup_once(params)
        })
        .await
    }

    async fn finalize_post_merge(
        &self,
        survivor_id: i64,
        doomed_id: i64,
        ap_object_id: &str,
        at_uri: &str,
    ) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        // UNIQUE(ap_object_id)/UNIQUE(at_uri)はNULL同士を衝突と見なさないため、
        // 先にdoomed側をNULL化してからsurvivor側へ確定値をセットする（順序が逆だと
        // 制約違反になる）。doomedは通常どちらか一方しか持たないが、両方NULL化しても
        // 安全（既にNULLな列への再代入は無害）。
        sqlx::query("UPDATE posts SET ap_object_id = NULL, at_uri = NULL WHERE id = $1")
            .bind(doomed_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE posts SET ap_object_id = $1, at_uri = $2, claimed_ap_object_id = NULL, claimed_at_uri = NULL WHERE id = $3",
        )
        .bind(ap_object_id)
        .bind(at_uri)
        .bind(survivor_id)
        .execute(&mut *tx)
        .await?;
        // deleted_atのNULL→非NULL遷移でtrg_posts_relation_counts_deleteが発火し、
        // 結婚前に2行がそれぞれ二重加算していた親側カウンタ（reply/quote/repost_count）を
        // 自動的に1つ分補正する（`docs/protocols.md` 5節参照）。
        sqlx::query(
            "UPDATE posts SET parent_original_post_id = $1, deleted_at = now() WHERE id = $2",
        )
        .bind(survivor_id)
        .bind(doomed_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    async fn set_fedi_content_metadata(
        &self,
        post_id: i64,
        content_warning: Option<&str>,
        poll: Option<&serde_json::Value>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE posts SET content_warning = $2, poll = $3,
                 poll_fetched_at = CASE WHEN $3 IS NOT NULL THEN created_at ELSE poll_fetched_at END
             WHERE id = $1",
        )
        .bind(post_id)
        .bind(content_warning)
        .bind(poll)
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn find_stale_remote_poll_post_ids(
        &self,
        candidates: &[(i64, DateTime<Utc>)],
    ) -> Result<Vec<i64>, sqlx::Error> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = candidates.iter().map(|(id, _)| *id).collect();
        let thresholds: Vec<DateTime<Utc>> = candidates.iter().map(|(_, t)| *t).collect();
        sqlx::query_scalar(
            "SELECT p.id FROM posts p
             JOIN UNNEST($1::bigint[], $2::timestamptz[]) AS t(id, threshold) ON p.id = t.id
             WHERE p.poll IS NOT NULL AND p.poll_update_received = false
               AND p.poll_fetched_at < t.threshold",
        )
        .bind(&ids)
        .bind(&thresholds)
        .fetch_all(&self.pool)
        .await
    }
}

impl PgPostRepository {
    /// `insert_remote_with_dedup`の1回分の試行。UNIQUE制約違反時のリトライは
    /// 呼び出し元（`retry_on_unique_violation`）が行う。
    async fn insert_remote_with_dedup_once(
        &self,
        params: InsertRemoteWithDedupParams<'_>,
    ) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;

        // #237 相互一致マージ判定。seiranPostの申告（claimed_at_uri）を持つ投稿のみ、
        // 既存行を探して相互一致を確認する。申告の無い一般的なリモート投稿はこの分岐を
        // 通らず従来通り無条件でINSERTする（cross-column突合が不要なため）。直列化は
        // `posts`の複合UNIQUE制約（`posts_mutual_claim_key`）とここでの呼び出し元の
        // リトライに委ねる（advisory lockから移行、`docs/protocols.md` 5節参照）。
        if let Some(claimed_at_uri) = params.claimed_at_uri {
            let existing: Option<(i64, i64, Option<String>)> = sqlx::query_as(
                "SELECT id, actor_id, claimed_ap_object_id FROM posts WHERE at_uri = $1",
            )
            .bind(claimed_at_uri)
            .fetch_optional(&mut *tx)
            .await?;

            if let Some((existing_id, existing_actor_id, claimed_ap_object_id)) = existing {
                let mutual_match = claimed_ap_object_id.as_deref() == Some(params.ap_object_id);
                // 投稿者の一貫性チェック（簡略版）: 現時点ではオンメモリなアクター結婚
                // （#236アルゴリズムの投稿受信時適用）は未実装のため、両投稿の投稿者が
                // 既に同一actor行に解決されている場合のみマージする。不一致の場合は
                // マージせず孤立行のまま残す（#236側のアクター統合が別途成立すれば、
                // 将来の再突合で解消できる余地を残す設計、`docs/protocols.md` 5節）。
                if mutual_match && existing_actor_id == params.actor_id {
                    sqlx::query(
                        "UPDATE posts SET ap_object_id = $1, claimed_ap_object_id = NULL WHERE id = $2",
                    )
                    .bind(params.ap_object_id)
                    .bind(existing_id)
                    .execute(&mut *tx)
                    .await?;
                    if let Some(extras) = params.extras {
                        crate::repository::post_extras::apply_post_extras(
                            &mut tx,
                            existing_id,
                            extras,
                        )
                        .await?;
                    }
                    tx.commit().await?;
                    return Ok(());
                }
            }
        }

        let result = sqlx::query(
            "INSERT INTO posts (id, actor_id, body, content_html, ap_object_id, seiran_post_uuid, parent_original_post_id, reply_to_post_id, thread_root_post_id, created_at, emoji_map, visibility, quote_of_post_id, reply_to_ap_uri, reply_to_ref_status, quote_of_ap_uri, quote_of_ref_status, claimed_at_uri, bridge_of_post_id, bridged_original_uri, edited_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12::post_visibility_enum, $13, $14, $15::post_reference_status, $16, $17::post_reference_status, $18, $19, $20, $21)
             ON CONFLICT (ap_object_id) DO NOTHING",
        )
        .bind(params.id)
        .bind(params.actor_id)
        .bind(params.body)
        .bind(params.content_html)
        .bind(params.ap_object_id)
        .bind(params.seiran_uuid)
        .bind(params.parent_original_post_id)
        .bind(params.reply_to_post_id)
        .bind(params.thread_root_post_id)
        .bind(params.created_at)
        .bind(params.emoji_map)
        .bind(params.visibility)
        .bind(params.quote_of_post_id)
        .bind(params.reply_to_ap_uri)
        .bind(params.reply_to_ref_status)
        .bind(params.quote_of_ap_uri)
        .bind(params.quote_of_ref_status)
        .bind(params.claimed_at_uri)
        .bind(params.bridge_of_post_id)
        .bind(params.bridged_original_uri)
        .bind(params.edited_at)
        .execute(&mut *tx)
        .await?;

        // ON CONFLICT DO NOTHINGで重複スキップされた場合はpost_recipientsもnotes_countも更新しない。
        if result.rows_affected() > 0 {
            if !params.recipient_actor_ids.is_empty() {
                sqlx::query(
                    "INSERT INTO post_recipients (post_id, actor_id) SELECT $1, unnest($2::bigint[])",
                )
                .bind(params.id)
                .bind(params.recipient_actor_ids)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query("UPDATE actors SET notes_count = notes_count + 1 WHERE id = $1")
                .bind(params.actor_id)
                .execute(&mut *tx)
                .await?;
            if let Some(extras) = params.extras {
                crate::repository::post_extras::apply_post_extras(&mut tx, params.id, extras)
                    .await?;
            }
        }

        tx.commit().await
    }
}

/// `at_uri` の投稿の postgate（引用不可）の値。未取得なら `None`。
pub async fn bsky_quote_disabled_by_at_uri(
    pool: &sqlx::PgPool,
    at_uri: &str,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar("SELECT bsky_quote_disabled FROM posts WHERE at_uri = $1")
        .bind(at_uri)
        .fetch_optional(pool)
        .await
}

/// 削除されていない投稿の投稿者。
pub async fn live_post_author(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT actor_id FROM posts WHERE id=$1 AND deleted_at IS NULL")
        .bind(post_id)
        .fetch_optional(pool)
        .await
}

pub async fn created_at_of(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, sqlx::Error> {
    sqlx::query_scalar("SELECT created_at FROM posts WHERE id = $1")
        .bind(post_id)
        .fetch_optional(pool)
        .await
}

/// Misskey 互換 `stats` の `(ローカル投稿数, ローカルユーザー数)`（削除済み・退会済みを除く）。
pub async fn local_stats(pool: &sqlx::PgPool) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT
             (SELECT count(*) FROM posts p
              JOIN actors a ON a.id = p.actor_id
              WHERE a.actor_type = 'local' AND p.deleted_at IS NULL),
             (SELECT count(*) FROM actors WHERE actor_type = 'local' AND withdrawn_at IS NULL)",
    )
    .fetch_one(pool)
    .await
}

/// 削除済みも含めた投稿者。
pub async fn author_of(pool: &sqlx::PgPool, post_id: i64) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT actor_id FROM posts WHERE id = $1")
        .bind(post_id)
        .fetch_optional(pool)
        .await
}

/// 投稿の可視性と、投稿者がローカルアクターか（`(visibility, author_is_local)`）。ストリーミングで
/// ノートの購読者へ配ってよいかを決めるのに使う（`streaming::NoteSubscribers::for_post`）。
pub async fn visibility_and_author_locality(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Option<(String, bool)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.visibility::text, a.actor_type = 'local'
         FROM posts p JOIN actors a ON a.id = p.actor_id
         WHERE p.id = $1",
    )
    .bind(post_id)
    .fetch_optional(pool)
    .await
}

/// 投稿の `(投稿者のアクター ID, 可視性, 投稿者がローカルか)`。非同期に出来上がった付随データ
/// （リンクカード等）を、元の投稿と同じ範囲の接続へだけストリーミングで配るために使う。
pub async fn stream_target(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Option<(i64, String, bool)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.actor_id, p.visibility::text, a.actor_type = 'local'
         FROM posts p JOIN actors a ON a.id = p.actor_id
         WHERE p.id = $1",
    )
    .bind(post_id)
    .fetch_optional(pool)
    .await
}

/// 投稿がローカルユーザーの投稿なら、その投稿者。
pub async fn local_author_id(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT p.actor_id FROM posts p JOIN actors a ON a.id = p.actor_id
         WHERE p.id = $1 AND a.actor_type = 'local'",
    )
    .bind(post_id)
    .fetch_optional(pool)
    .await
}

pub async fn is_direct(pool: &sqlx::PgPool, post_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>("SELECT visibility = 'direct' FROM posts WHERE id = $1")
        .bind(post_id)
        .fetch_optional(pool)
        .await
        .map(|v| v.unwrap_or(false))
}

/// `direct` 投稿 `post_id`（投稿者 `author_id`）を `viewer_id` が見られるか。
pub async fn direct_post_visible_to(
    pool: &sqlx::PgPool,
    viewer_id: i64,
    author_id: i64,
    post_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT post_is_visible_to($1, $2, 'direct', $3, false)")
        .bind(viewer_id)
        .bind(author_id)
        .bind(post_id)
        .fetch_one(pool)
        .await
}

/// `(id, actor_id, at_uri)`
pub async fn id_author_at_uri_by_ap_object_id(
    pool: &sqlx::PgPool,
    ap_object_id: &str,
) -> Result<Option<(i64, i64, Option<String>)>, sqlx::Error> {
    sqlx::query_as("SELECT id, actor_id, at_uri FROM posts WHERE ap_object_id = $1")
        .bind(ap_object_id)
        .fetch_optional(pool)
        .await
}

/// AP 側で届いた seiran 投稿 `post_id` について、ATP 側の対になる行（`at_uri`）と
/// 相互一致マージできるか判定する。相互一致（相手の `claimed_ap_object_id` が
/// `ap_object_id` を指し返し、投稿者も一致）なら相手の id を返す。一致しなければ
/// 後から到着する相手に見つけてもらうため自分の `claimed_at_uri` を記録する。
///
/// 自己申告を先に書くと、同時に届いた相手の INSERT と `posts_mutual_claim_key` で
/// 衝突しうるため、必ず先に SELECT してから分岐する。UNIQUE 違反時のリトライは
/// 呼び出し元が行う。
pub async fn claim_or_find_seiranpost_merge_target(
    pool: &sqlx::PgPool,
    post_id: i64,
    post_author_id: i64,
    ap_object_id: &str,
    at_uri: &str,
) -> Result<Option<i64>, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let candidate: Option<(i64, i64, Option<String>)> =
        sqlx::query_as("SELECT id, actor_id, claimed_ap_object_id FROM posts WHERE at_uri = $1")
            .bind(at_uri)
            .fetch_optional(&mut *tx)
            .await?;

    let merge_target = candidate.and_then(|(doomed_id, doomed_actor_id, claimed_ap_object_id)| {
        let mutual_match = claimed_ap_object_id.as_deref() == Some(ap_object_id);
        // 投稿者が既に同一 actor 行に解決されている場合のみマージする。
        (mutual_match && doomed_actor_id == post_author_id).then_some(doomed_id)
    });

    if merge_target.is_none() {
        sqlx::query("UPDATE posts SET claimed_at_uri = $1 WHERE id = $2")
            .bind(at_uri)
            .bind(post_id)
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;
    Ok(merge_target)
}

/// 外部 PDS へ未配信の最新投稿 `(id, body, created_at)`。
pub async fn latest_unpublished_to_atp(
    pool: &sqlx::PgPool,
    actor_id: i64,
) -> Result<Option<(i64, String, DateTime<Utc>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, body, created_at FROM posts
         WHERE actor_id = $1 AND at_uri IS NULL AND deleted_at IS NULL
         ORDER BY id DESC LIMIT 1",
    )
    .bind(actor_id)
    .fetch_optional(pool)
    .await
}

pub async fn set_at_uri_and_cid(
    pool: &sqlx::PgPool,
    post_id: i64,
    at_uri: &str,
    at_cid: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE posts SET at_uri = $1, at_cid = $2 WHERE id = $3")
        .bind(at_uri)
        .bind(at_cid)
        .bind(post_id)
        .execute(pool)
        .await
        .map(|_| ())
}

pub async fn add_recipient(
    pool: &sqlx::PgPool,
    post_id: i64,
    actor_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO post_recipients (post_id, actor_id) VALUES ($1, $2)
         ON CONFLICT (post_id, actor_id) DO NOTHING",
    )
    .bind(post_id)
    .bind(actor_id)
    .execute(pool)
    .await
    .map(|_| ())
}

/// `(at_uri, at_cid)`
pub async fn at_ref_of(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Option<(Option<String>, Option<String>)>, sqlx::Error> {
    sqlx::query_as("SELECT at_uri, at_cid FROM posts WHERE id = $1")
        .bind(post_id)
        .fetch_optional(pool)
        .await
}

/// ATP へ後からコミットする投稿の内容。
#[derive(sqlx::FromRow)]
pub struct DeferredCommitRow {
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub reply_to_post_id: Option<i64>,
    pub language: Option<String>,
    /// 画像の変換版の完了待ちで遅らせた引用投稿の、引用元 strongRef。
    pub pending_bsky_quote_uri: Option<String>,
    pub pending_bsky_quote_cid: Option<String>,
}

pub async fn deferred_commit_material(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Option<DeferredCommitRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT body, created_at, reply_to_post_id, language, pending_bsky_quote_uri, pending_bsky_quote_cid
         FROM posts WHERE id = $1",
    )
        .bind(post_id)
        .fetch_optional(pool)
        .await
}

/// Fedi へ `Create(Note)` 済み（`deliver_fedi` かつ `ap_object_id` あり）なら投稿者。
pub async fn author_if_sent_to_fedi(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT actor_id FROM posts
         WHERE id = $1 AND deliver_fedi = true AND ap_object_id IS NOT NULL",
    )
    .bind(post_id)
    .fetch_optional(pool)
    .await
}
