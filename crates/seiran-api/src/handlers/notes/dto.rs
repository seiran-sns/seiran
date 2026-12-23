//! notes ハンドラの DTO（リクエスト/レスポンス型）と、DB 行 → レスポンスの素朴な変換。
//! DB アクセスを伴う集約ロジックは `super::queries` を参照。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use seiran_common::repository::{ReactionFeedRow, TimelinePost};

use super::delivery::at_uri_to_bsky_app_url;

/// 予約投稿はこの形の JSON をそのまま `scheduled_posts.request` に保存し、実行時に読み戻す
/// （直列化はエイリアスでなく正式なフィールド名で書くので、読み戻しても同じ値になる）。
#[derive(Deserialize, Serialize, Clone, Default)]
pub struct CreateNoteRequest {
    pub text: Option<String>,
    // JS の Number 精度問題を避けるため文字列で受け取り、サーバー側で i64 にパースする
    // Misskey本家の`fileIds`と同じ役割のため、そのフィールド名もエイリアスとして受け付ける
    // （Misskey APIクライアント、`mediaIds`は旧名で`fileIds`優先のため対応不要）。
    #[serde(alias = "fileIds")]
    pub attachment_ids: Option<Vec<String>>,
    pub deliver_to_fedi: Option<bool>,
    pub deliver_to_bsky: Option<bool>,
    /// 連合しない投稿（Misskey 本家の`localOnly`）。`true` なら `deliver_to_fedi`・
    /// `deliver_to_bsky` の指定に関わらずどちらにも配送しない（このサーバー内でだけ見える）。
    #[serde(alias = "localOnly")]
    pub local_only: Option<bool>,
    /// リポスト元のポスト ID（指定時はリポスト投稿として処理）。Misskey本家の`renoteId`も
    /// エイリアスとして受け付ける（Misskey APIクライアント対応）。
    #[serde(alias = "renoteId")]
    pub renote_id: Option<String>,
    /// リプライ先のポスト ID（指定時はリプライとして処理し配信先を制御する）。Misskey本家の
    /// `replyId`もエイリアスとして受け付ける（Misskey APIクライアント対応）。
    #[serde(alias = "replyId")]
    pub reply_to_id: Option<String>,
    /// 引用元のポスト ID（指定時は引用投稿として処理する）
    pub quote_of_id: Option<String>,
    /// 投稿の可視性（"public" | "unlisted" | "followers_only" | "direct"）。省略時は "public"。
    /// "direct"（DM）指定時は`recipient_actor_ids`が必須。
    pub visibility: Option<String>,
    /// DM（`visibility: "direct"`）の宛先アクターID一覧。JSの Number 精度問題を避けるため
    /// 文字列で受け取る。Misskey本家の`visibleUserIds`と同じ役割のため、そのフィールド名も
    /// エイリアスとして受け付ける（Misskey APIクライアントがBsky DMを読み書きできるようにする
    /// ための互換対応）。
    #[serde(alias = "visibleUserIds")]
    pub recipient_actor_ids: Option<Vec<String>>,
    /// Bsky配送時、複数の添付候補（静止画グループ・アニメGIF・動画・本文URL）のうち
    /// どれをBsky embedにするかの明示選択（#227）。省略時は固定優先順位（静止画→アニメGIF
    /// →動画/音声→本文URL、いずれもindex/出現順が小さいもの優先）で自動選択する
    /// （`delivery::resolve_bsky_embed`）。Misskey互換クライアント等、本フィールドを
    /// 送らないクライアントとの後方互換のため必須にはしない。
    pub bsky_embed_choice: Option<BskyEmbedChoice>,
    /// アンケート作成（#228）。指定時は`posts.poll`を構築し、Bsky向けにはこのポスト自身の
    /// URLをリンクカードとして添付する（`bsky_embed_choice`の`Poll`候補）、Fedi向けには
    /// `Question`アクティビティとして配送する。
    pub poll: Option<PollCreateRequest>,
    /// CW（閲覧注意）ガイド文（#229）。指定時は`posts.content_warning`を構築し、AP配送では
    /// `summary`フィールドとして送る。Bsky向けにはこのポスト自身のURL（`#open_cw`付き）を
    /// 「Open」というタイトルのリンクカードとして添付する（Bsky embed選択（#227/#228）の
    /// 候補選択は一切行わず常にこれを使う）。Misskey本家の`cw`パラメータもエイリアスとして
    /// 受け付ける。
    #[serde(alias = "cw")]
    pub content_warning: Option<String>,
    /// URLリンクカードとして添付するURLの一覧（チェックボックス選択、複数可）。
    /// Bsky embed選択のラジオボタンリスト（`bsky_embed_choice`、単一選択）を出せない場合
    /// （Bsky配送オフ or CW中）の代替手段。seiranは（Bskyと違い）1投稿に複数のURLリンク
    /// カードを同時に持てるため、こちらはラジオボタンでなくチェックボックスにしている。
    /// 指定順がそのまま`post_link_cards.position`になる。
    #[serde(default)]
    pub link_card_urls: Vec<String>,
    /// ポストの言語（ISO 639-1、2文字コード）。Bsky配送（`app.bsky.feed.post`の`langs`
    /// フィールド、1言語のみ）にのみ意味を持ち、AP配送では使わない。許可値は表示言語設定と
    /// 同じ`seiran_common::SUPPORTED_LANGUAGES`。Misskey互換APIクライアント等、本フィールドを
    /// 送らないクライアントとの後方互換のため省略可能で、省略時は従来通り言語情報なしで
    /// Bsky配送する（`langs`フィールド自体を省略）。
    pub language: Option<String>,
    /// NSFW 指定する添付の ID（`attachment_ids` の一部）。指定した添付は閲覧者側で最初は
    /// ぼかして表示され、AP では Document と Note の `sensitive`、Bluesky では投稿の
    /// self-label（`sexual`）として配送される。`attachment_ids` に含まれない ID は無視する。
    /// 省略時は投稿者がドライブで付けた NSFW 指定（`drive_file_sensitivity`）を写す
    /// （Misskey 互換クライアントは `drive/files/create`・`update` の `isSensitive` で
    /// ファイル側に指定してから `notes/create` する）。
    pub sensitive_attachment_ids: Option<Vec<String>>,
}

impl CreateNoteRequest {
    /// Misskey 互換クライアントの引用を引用として扱う。Misskey は「リノート」と「引用」を
    /// 別のパラメータにせず、`renoteId` に本文・添付・アンケート・CW のどれかが付いていれば
    /// 引用とする。これをしないと、本文付きの `renoteId` が中身を捨てたリポストになる。
    /// seiran の UI は引用を `quote_of_id` で送るので、`quote_of_id` があれば触らない。
    pub fn normalize_misskey_quote(&mut self) {
        if self.quote_of_id.is_some() || self.renote_id.is_none() || !self.has_own_content() {
            return;
        }
        self.quote_of_id = self.renote_id.take();
    }

    /// リポストと違い、投稿自身の中身を持つか（Misskey の引用の判定と同じ）。
    fn has_own_content(&self) -> bool {
        let non_blank = |s: &Option<String>| s.as_deref().is_some_and(|t| !t.trim().is_empty());
        non_blank(&self.text)
            || non_blank(&self.content_warning)
            || self
                .attachment_ids
                .as_ref()
                .is_some_and(|ids| !ids.is_empty())
            || self.poll.is_some()
    }
}

/// [`CreateNoteRequest::poll`] の中身。
#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct PollCreateRequest {
    /// 選択肢テキスト（2〜10件、`validation::validate_poll_choices`で検証）。
    pub choices: Vec<String>,
    pub multiple: Option<bool>,
    /// 絶対時刻（ISO8601、seiranネイティブUI用）。JSONキーは`expiresAtIso`
    /// （Misskey本家の`expiresAt`＝epoch ミリ秒と衝突しないよう区別する）。
    #[serde(rename = "expiresAtIso")]
    pub expires_at: Option<String>,
    /// 送信時刻からの相対秒数（seiranネイティブUI用、期限プリセットの計算結果）。
    #[serde(rename = "expiresInSeconds")]
    pub expires_in_seconds: Option<i64>,
    /// Unix epoch ミリ秒。Misskey本家の`poll.expiresAt`と同じJSONキー（互換のため）。
    #[serde(rename = "expiresAt")]
    pub expires_at_epoch_ms: Option<i64>,
    /// 投稿時刻からの相対ミリ秒。Misskey本家の`poll.expiredAfter`と同じJSONキー（互換のため）。
    #[serde(
        rename = "expiredAfter",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub expired_after_ms: Option<i64>,
}

/// [`CreateNoteRequest::bsky_embed_choice`] の中身。
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BskyEmbedChoice {
    /// 添付済みの非アニメ静止画グループ全体（最大4枚、AT Protocol embed.images上限）。
    Images,
    /// 特定の添付ファイル（アニメGIFまたは動画/音声のうちの1件）。
    Attachment { id: String },
    /// 本文中の特定URL（本文から削除されても選択自体は有効なまま、issue #227仕様）。
    Url { url: String },
    /// アンケート（#228）。このポスト自身のURLをリンクカードとして添付する。
    Poll,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentResponse {
    /// 自サーバーにアップロードされたメディアの id（`media_files.id`、ドライブのファイル id と同じ）。
    /// リモート添付は `media_files` に対応行が無いため `None`。削除して編集再投稿が
    /// 添付を引き継ぐ（`attachmentIds`/Misskey の `fileIds` として再送する）のに使う。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub url: String,
    pub mime_type: String,
    pub width: i32,
    pub height: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// Misskey 互換 API（`MisskeyDriveFile`）用。自ドメインアップロードのみ値を持つ
    /// （リモート添付は `media_files` に対応行が無いため `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_created_at: Option<String>,
    pub is_sensitive: bool,
    /// GIFアニメ由来（Tenor/Klipy GIFピッカー、またはBsky動画パイプラインが
    /// `presentation:"gif"`を付与したGIF直接アップロード）。フロントは自動再生・
    /// ミュート・ループ・コントロール無し表示に切り替える。
    pub is_gif: bool,
    /// ローカルアップロードのアニメーション画像（GIF/APNG/WebPアニメ）かどうか
    /// （`media_files.is_animated_image`）。リモート受信添付は常に`false`
    /// （`is_gif`が別途カバーする）。Bsky embed選択（#227）で「静止画」と
    /// 「アニメGIF」のラジオボタン項目を分けるために使う。
    pub is_animated_image: bool,
    /// 読み込み前のプレースホルダ用（`media_files.blurhash`）。フロントのギガ節約モードが、
    /// クリックで読み込むまでの間に表示する。リモート添付と uploadBlob 由来は `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blurhash: Option<String>,
}

impl From<seiran_common::repository::post_edit::StoredAttachment> for AttachmentResponse {
    fn from(a: seiran_common::repository::post_edit::StoredAttachment) -> Self {
        Self {
            id: None,
            url: a.url,
            mime_type: a.mime_type.unwrap_or_else(|| "image/jpeg".to_string()),
            width: 0,
            height: 0,
            thumbnail_url: a.thumbnail_url,
            duration_ms: None,
            sha256: None,
            size: None,
            media_created_at: None,
            is_sensitive: a.is_sensitive,
            is_gif: a.is_gif,
            is_animated_image: false,
            blurhash: None,
        }
    }
}

/// URLカード（`app.bsky.embed.external`、GIFピッカー由来を除く）。
/// フロント側は`embed_src`の有無で埋め込みプレーヤー表示（oEmbed discovery経由、
/// YouTube/Spotify/Apple Music/SoundCloud/Vimeo等）とx.com/一般URL表示に振り分ける。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LinkCardResponse {
    pub url: String,
    pub title: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    /// oEmbed discoveryで解決され、管理者ホワイトリスト判定を通過した埋め込みプレーヤーのiframe src。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embed_src: Option<String>,
    /// oEmbedレスポンスの`type`（"video"/"rich"等）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embed_type: Option<String>,
}

/// ポストに対するリアクション集計（絵文字ごとの件数）(#22)。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ReactionSummary {
    pub emoji: String,
    pub count: i64,
    pub reacted_by_me: bool,
    /// Fedi から受信したカスタム絵文字（`:shortcode:`）の画像 URL。Unicode 絵文字は `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emoji_url: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct NoteResponse {
    pub id: String,
    pub text: String,
    pub created_at: String,
    pub user: NoteUserInfo,
    pub attachments: Vec<AttachmentResponse>,
    // 7.2 拡張メタデータ
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renote_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_id: Option<String>,
    /// `renote_id`/`quote_id`/`reply_id` が`None`でも参照自体は存在する場合の状態
    /// （`"pending"`未取り込み・`"gone"`参照先消失、#230/#234）。対応する`*_id`が
    /// `Some`なら常に`None`（解決済みであれば状態を気にする必要が無いため）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renote_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_original_id: Option<String>,
    // リアクション集計（#22）。空なら省略。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<ReactionSummary>,
    /// リポスト（renote_id を持つ）の場合の元ポスト実体（#45）。
    /// このノート自身は「リポストした」というラッパで、表示すべき中身は `renote` 側。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renote: Option<Box<NoteResponse>>,
    /// 引用（quote_id を持つ）の場合の引用元ポスト実体（#116）。リポストと異なりこのノート
    /// 自身にも本文があり、`quote` はその下に表示する引用カードの中身。孫引用（引用元がさらに
    /// 引用している場合）は埋め込まない（`quote.quote_id` は残るため「引用あり」バッジ表示は可能、
    /// `queries::embed_quotes` 参照）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<Box<NoteResponse>>,
    /// 投稿者が凍結済みかどうか（`true`のみ送出、`false`/未凍結は省略）。フロントは、この
    /// ノートを引用・リポスト・返信先プレビューとして「参照埋め込み」表示する場合に限り、
    /// `true`なら本文・添付を「凍結されたユーザーのポストです」のプレースホルダに置き換える。
    /// メイン主体（パーマリンク・詳細画面のフォーカス対象）として表示する場合は
    /// この値に関わらず常に実データを表示する（#凍結リモート対応）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_suspended: Option<bool>,
    /// 認証ユーザーがこのノートをリポスト済みかどうか。未認証時は省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reposted_by_me: Option<bool>,
    /// 本文・投稿者表示名中のカスタム絵文字（`:shortcode:`）→画像URLマップ（Fedi受信のみ、
    /// `posts.emoji_map` と投稿者 `actors.emoji_map` の統合）。フロントは本文・表示名描画時に
    /// このマップで `:shortcode:` を画像に置換する。空なら省略。
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub emojis: HashMap<String, String>,
    /// 認証ユーザー自身の投稿がピン留め済みかどうか（#61）。自分のプロフィール表示時のみ設定。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_by_me: Option<bool>,
    /// 可視性（`unlisted`/`followers_only`/`direct`）。ローカル投稿は投稿作成時の選択、
    /// Fedi受信ポストは`to`/`cc`から判定した値。`public`（デフォルト・大多数のケース）は省略する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    /// `visibility: "direct"`の場合のみ設定。DMは投稿として表示しないポリシーのため、
    /// フロントは`GET /api/notes/:id`でこれを受け取ったら`/messages/:threadRootPostId`へ
    /// リダイレクトする（#DM投稿ページ直リンク対応）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_root_post_id: Option<String>,
    /// `visibility: "direct"`の場合のみ設定。このメッセージ個別の宛先一覧（そのメッセージの
    /// `post_recipients`）。3人以上が参加するスレッドで「誰に届いているか」を表示するため
    /// （#DM宛先表示）。`to_note_response`単体では常に`None`、`handlers::dm::thread_messages`
    /// が事後に埋める。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipients: Option<Vec<NoteRecipientInfo>>,
    /// ローカル投稿がFedi/Bskyへ実際に配送されたか（投稿作成時の配送先選択の永続化）。
    /// ローカル投稿以外（リモート受信・リポストラッパー）では省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deliver_fedi: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deliver_bsky: Option<bool>,
    /// このノートへの返信をFedi/Bskyへ配送できるか（ノート自身が `ap_object_id`/`at_uri` の
    /// 実体を持つか、`handlers::notes::delivery::reply_delivery_allowed` と同じ判定）。
    /// ローカル・リモート問わず全ノートに設定する。フロントはリプライフォームの配送先
    /// トグルの表示・非表示をこれで決める（実体を持たないプロトコルへの配送は誤配信になるため
    /// 選択肢として出さない）。
    pub reply_fedi_allowed: bool,
    pub reply_bsky_allowed: bool,
    /// リモートBsky投稿のthreadgate（返信許可ルール）により、閲覧中ユーザーが返信できないか。
    /// `queries::attach_reply_quote_gates`が事後に評価・設定する（`to_note_response`単体では常に
    /// `false`）。ローカル投稿・Fedi受信投稿・ゲート情報の無いBsky投稿は常に`false`。
    pub reply_blocked: bool,
    /// リモートBsky投稿のpostgate（引用可否）により、閲覧中ユーザーが引用できないか。
    /// `queries::attach_reply_quote_gates`が事後に評価・設定する（`to_note_response`単体では常に
    /// `false`）。
    pub quote_blocked: bool,
    /// 閲覧者の公開範囲外のローカル投稿を、管理者のモデレーション権限で表示しているか
    /// （`true`のみ送出、`GET /api/notes/:id`だけが設定する）。本来見えない投稿なので、
    /// 返信・リアクション等の操作APIは`NOTE_NOT_FOUND`を返す。フロントはカードを
    /// グレー表示にして操作ボタンを無効化する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_by_admin_override: Option<bool>,
    /// リモート投稿を元サーバー（Fedi）/ bsky.app（Bsky）上で開くための URL。
    /// ローカル投稿、または元URIを未取得のリモート投稿では省略（#リモートで表示バナー）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    /// brid.gyブリッジポスト対応（`crate::bridge_post`・`docs/protocols.md`参照）: この投稿
    /// 自身がブリッジポストの場合の解決済み元ポストid（文字列化済み）。「ブリッジポストです
    /// 【元ポストを表示】」ヘッダー・返信/リアクション確認ダイアログのトリガーに使う。
    /// 非ブリッジ、または元ポスト未解決なら省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge_original_post_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_warning: Option<String>,
    /// 警告文のサニタイズ済みHTML（MFMのタグ・`$[ruby]`等を変換したもの、
    /// `seiran_common::fedi_content_warning`）。リモートFedi投稿で警告文に記法を含む場合のみ
    /// 設定。`None`ならフロントは`content_warning`をプレーンテキストとして描画する。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_warning_html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll: Option<serde_json::Value>,
    /// このポストへの返信・引用・リポストの件数（`posts.reply_count`/`quote_count`/`repost_count`）。
    pub reply_count: i64,
    pub quote_count: i64,
    pub repost_count: i64,
    /// URLカード。Bskyは`app.bsky.embed.external`由来で最大1件、Fediは本文中の複数リンクぶん
    /// 複数件になりうる（`post_link_cards`、`fetch_link_cards_map`）。空なら省略。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub link_cards: Vec<LinkCardResponse>,
    /// サニタイズ済みHTML（seiran Web UIでのリッチ表示用、`<blockquote>`/`<ruby>`等の構造保持、
    /// #233）。リモートFedi投稿のみ設定。`None`ならフロントは`text`のプレーンテキスト
    /// 描画（`RichText`）にフォールバックする。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_html: Option<String>,
    /// 現在の内容に編集された日時（編集されていなければ省略）。過去の内容は
    /// `GET /api/notes/:id/versions`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct NoteUserInfo {
    /// Snowflake ID。JavaScript の53bit整数精度を超えるため文字列で返す。
    pub id: String,
    pub username: String,
    pub domain: Option<String>,
    pub display_name: Option<String>,
    pub actor_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// リモート投稿者の出身インスタンス情報（Misskey API `UserLite.instance` 準拠、
    /// ローカル投稿者では省略）。`queries::attach_remote_instance_info` が事後に埋める
    /// （`to_note_response` 単体では常に `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<RemoteInstanceInfo>,
    /// 閲覧者から見たこのユーザーとの関係（フォロー状態・ミュート・ブロック・
    /// リポストミュート）。`queries::attach_relationship_flags` が事後に埋める
    /// （`to_note_response` 単体・自分自身が対象の場合は常に `None`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_muted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_blocking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_blocked_by: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_repost_muted: Option<bool>,
}

/// DMメッセージ個別の宛先表示用アクター要約（`handlers::dm::DmPeerResponse`と同形）。
/// 3人以上が参加するスレッドで「このメッセージが誰に届いているか」を表示するために使う
/// （#DM宛先表示、`docs/protocols.md` 9節）。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct NoteRecipientInfo {
    pub id: String,
    pub username: String,
    pub domain: Option<String>,
    pub display_name: Option<String>,
    pub actor_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

/// Misskey本家 `UserLite.instance` に合わせたリモートインスタンス情報。フィールド名・形は
/// Misskeyクライアント（misskey_dart等）との上位互換のためこの形に揃える。
/// `theme_color` は宣言値、または未宣言時に既知software代替色・汎用デフォルトへ
/// フォールバック済みの「表示に使う最終値」（`jobs::remote_instance_info_resolve` 参照）。
/// クライアント側はこの値をそのまま描画すればよく、software別の色分けロジックは持たない。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RemoteInstanceInfo {
    pub name: Option<String>,
    pub software_name: Option<String>,
    pub software_version: Option<String>,
    pub icon_url: Option<String>,
    pub favicon_url: Option<String>,
    pub theme_color: Option<String>,
}

/// `actor_type`/`domain` とキャッシュ済みnodeinfoマップから `RemoteInstanceInfo` を組み立てる。
/// ローカル投稿者は `None`。Bskyは全ドメイン共通の固定値（PDSごとのnodeinfoは存在しないため）。
/// Fedi/seiran間連合はキャッシュ行があればそれを使い、無ければ`name`をドメイン名にフォールバック
/// （バックグラウンドジョブが後日取得するまでの暫定表示）。
pub fn build_instance_info(
    actor_type: &str,
    domain: Option<&str>,
    cached: &std::collections::HashMap<String, seiran_common::repository::RemoteInstanceMeta>,
) -> Option<RemoteInstanceInfo> {
    match actor_type {
        "local" => None,
        "bsky" => Some(RemoteInstanceInfo {
            name: Some("Bluesky".to_string()),
            software_name: Some("bluesky".to_string()),
            software_version: None,
            icon_url: None,
            favicon_url: None,
            theme_color: None,
        }),
        _ => {
            let domain = domain.filter(|d| !d.is_empty())?;
            let meta = cached.get(domain);
            Some(RemoteInstanceInfo {
                name: meta
                    .and_then(|m| m.node_name.clone())
                    .or_else(|| Some(domain.to_string())),
                software_name: meta.and_then(|m| m.software_name.clone()),
                software_version: None,
                icon_url: meta.and_then(|m| m.icon_url.clone()),
                favicon_url: meta.and_then(|m| m.icon_url.clone()),
                theme_color: meta.and_then(|m| m.theme_color.clone()),
            })
        }
    }
}

/// `mention_facets`（`[{"byteStart":N,"byteEnd":M,"did":"did:plc:..."}]`）を使い、`body` 中の
/// 該当バイト範囲を解決済みハンドル文字列（`@handle` または `@handle@domain`、先頭の `@` 込み）
/// へ置換する。`mention_paths` に無い（未解決）DIDはそのまま変更しない（投稿時点の表示を維持）。
/// フロントの MFM 描画コンポーネントが `@user@host` パターンを検出してプロフィールリンクに
/// 変換する前提のため、ここでは Markdown リンクで包まずプレーンテキストのまま返す。
///
/// `byteStart`/`byteEnd` は保存時点で妥当性検証済みのはずだが、念のため範囲外・非文字境界・
/// 他 facet との重なりはスキップする（表示を壊さない）。
pub fn apply_mention_facets(
    body: &str,
    mention_facets: Option<&serde_json::Value>,
    mention_paths: &HashMap<String, String>,
) -> String {
    let Some(facets) = mention_facets.and_then(|v| v.as_array()) else {
        return body.to_string();
    };
    if facets.is_empty() {
        return body.to_string();
    }

    let mut spans: Vec<(usize, usize, String)> = facets
        .iter()
        .filter_map(|f| {
            let start = f.get("byteStart")?.as_u64()? as usize;
            let end = f.get("byteEnd")?.as_u64()? as usize;
            let did = f.get("did")?.as_str()?.to_string();
            Some((start, end, did))
        })
        .collect();
    // 後ろの facet から順に置換する（前方のオフセットを壊さないため）。
    spans.sort_by_key(|s| std::cmp::Reverse(s.0));

    let mut result = body.to_string();
    let mut upper_bound = result.len();
    for (start, end, did) in spans {
        if start >= end || end > result.len() || end > upper_bound {
            continue;
        }
        if !result.is_char_boundary(start) || !result.is_char_boundary(end) {
            continue;
        }
        if let Some(handle) = mention_paths.get(&did) {
            result.replace_range(start..end, handle);
            upper_bound = start;
        }
        // 未解決なら upper_bound は更新しない（この facet の範囲は変更していないため）。
    }
    result
}

/// Misskey・Mastodon等のAP実装は Activity（Announce/Create）の `id` を
/// `{Note/Status自体の閲覧可能URL}/activity` の形で発行する（実測: misskey.io）。
/// 末尾がこのサフィックスであれば取り除き、閲覧可能URL側に寄せる。
fn strip_ap_activity_suffix(url: &str) -> &str {
    url.strip_suffix("/activity").unwrap_or(url)
}

pub fn to_note_response(
    p: TimelinePost,
    attachments: Vec<AttachmentResponse>,
    link_cards: Vec<LinkCardResponse>,
) -> NoteResponse {
    let mut emojis = seiran_common::emoji_map::to_string_map(p.post_emoji_map.as_ref());
    emojis.extend(seiran_common::emoji_map::to_string_map(
        p.actor_emoji_map.as_ref(),
    ));

    let actor_type = if p.actor_type.is_empty() {
        "local".to_string()
    } else {
        p.actor_type
    };
    let is_local = actor_type == "local";
    // ローカル・seiranリモートの警告文はユーザーが入力したプレーンテキストなので変換しない
    // （`<`等をそのまま文字として見せる）。
    let content_warning_html = (actor_type == "fedi")
        .then_some(p.content_warning.as_deref())
        .flatten()
        .and_then(seiran_common::fedi_content_warning::fedi_content_warning_html);
    let avatar_url =
        seiran_common::avatar::resolve_avatar_url(p.avatar_url, &actor_type, &p.domain, p.actor_id);

    // ローカル投稿は deliver_fedi/deliver_bsky カラム（実際に配送対象とした値）を直接見る。
    // ap_object_id はローカルなら deliver_fedi に関わらず常に生成されるため、実体の有無を
    // そのまま配送可否として使えない（`notes::delivery::reply_delivery_allowed` と同じ理由）。
    let (reply_fedi_allowed, reply_bsky_allowed) = if is_local {
        (p.deliver_fedi, p.deliver_bsky)
    } else {
        (p.post_ap_object_id.is_some(), p.post_at_uri.is_some())
    };

    // リモート投稿の元URL: Fedi（AP Note ID）を優先し、無ければ Bsky（AT URI → bsky.app）を使う。
    // seiranリモート投稿は両方の実体を持つことがあるが、seiran自体はAP側が正規表現のためAP優先。
    // Misskey・Mastodon等は Activity（Announce/Create）の id を `{閲覧可能URL}/activity` の形で
    // 発行する（Note/Status自体のURLとActivity idを末尾/activityの有無だけで区別する）ため、
    // このサフィックスを外すことで実際にブラウザで閲覧できるURLへ寄せる。リポストラッパーで
    // 特に顕著（ap_object_idがAnnounce由来のidをそのまま持つ）。
    let remote_url = if is_local {
        None
    } else if let Some(ap_uri) = p.post_ap_object_id.filter(|s| !s.is_empty()) {
        Some(strip_ap_activity_suffix(&ap_uri).to_string())
    } else {
        p.post_at_uri.as_deref().map(at_uri_to_bsky_app_url)
    };

    NoteResponse {
        id: p.id.to_string(),
        text: p.body,
        created_at: p.created_at.to_rfc3339(),
        user: NoteUserInfo {
            id: p.actor_id.to_string(),
            username: p.username,
            domain: Some(p.domain),
            display_name: p.display_name,
            actor_type,
            avatar_url,
            instance: None,
            follow_status: None,
            is_muted: None,
            is_blocking: None,
            is_blocked_by: None,
            is_repost_muted: None,
        },
        attachments,
        renote_id: p.repost_of_post_id.map(|i| i.to_string()),
        quote_id: p.quote_of_post_id.map(|i| i.to_string()),
        reply_id: p.reply_to_post_id.map(|i| i.to_string()),
        renote_status: p
            .repost_of_post_id
            .is_none()
            .then_some(p.repost_of_ref_status)
            .flatten(),
        quote_status: p
            .quote_of_post_id
            .is_none()
            .then_some(p.quote_of_ref_status)
            .flatten(),
        reply_status: p
            .reply_to_post_id
            .is_none()
            .then_some(p.reply_to_ref_status)
            .flatten(),
        parent_original_id: p.parent_original_post_id.map(|i| i.to_string()),
        reactions: Vec::new(),
        renote: None,
        quote: None,
        author_suspended: p.actor_suspended_at.is_some().then_some(true),
        reposted_by_me: None,
        emojis,
        pinned_by_me: None,
        visibility: if p.visibility == "public" {
            None
        } else {
            Some(p.visibility)
        },
        thread_root_post_id: p.thread_root_post_id.map(|i| i.to_string()),
        recipients: None,
        deliver_fedi: if is_local { Some(p.deliver_fedi) } else { None },
        deliver_bsky: if is_local { Some(p.deliver_bsky) } else { None },
        reply_fedi_allowed,
        reply_bsky_allowed,
        reply_blocked: false,
        quote_blocked: false,
        visible_by_admin_override: None,
        remote_url,
        bridge_original_post_id: p.bridge_of_post_id.map(|i| i.to_string()),
        content_warning_html,
        content_warning: p.content_warning,
        poll: p.poll,
        reply_count: p.reply_count,
        quote_count: p.quote_count,
        repost_count: p.repost_count,
        link_cards,
        content_html: p.content_html,
        edited_at: p.edited_at.map(|at| at.to_rfc3339()),
    }
}

/// `GET /api/notes/:id/versions` の応答。
#[derive(Serialize)]
pub struct NoteVersionsResponse {
    /// 新しい順。先頭は現在の内容。
    pub versions: Vec<NoteResponse>,
}

/// プロフィール「投稿」タブの投稿＋リアクション混合フィード（`handlers::users::user_posts`の
/// `include_reactions=true`時）における1件のリアクションイベント。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReactionEventResponse {
    pub id: String,
    pub created_at: String,
    pub reaction: String,
    pub reaction_emoji_url: Option<String>,
    pub target_note_id: String,
    /// 対象ポストの投稿者。このイベントカードはサーバーバッジを表示しないため `instance` は常に `None`。
    pub target_user: NoteUserInfo,
    pub target_user_emojis: HashMap<String, String>,
}

/// プロフィール「投稿」タブの混合フィード1件（投稿 or リアクションイベント）。
#[derive(Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ProfileFeedItem {
    Note(Box<NoteResponse>),
    Reaction(Box<ReactionEventResponse>),
}

pub fn to_reaction_event_response(r: ReactionFeedRow) -> ReactionEventResponse {
    let target_actor_type = if r.target_actor_type.is_empty() {
        "local".to_string()
    } else {
        r.target_actor_type
    };
    let target_avatar_url = seiran_common::avatar::resolve_avatar_url(
        r.target_avatar_url,
        &target_actor_type,
        &r.target_domain,
        r.target_actor_id,
    );

    ReactionEventResponse {
        id: r.id.to_string(),
        created_at: r.created_at.to_rfc3339(),
        reaction: r.content,
        reaction_emoji_url: r.emoji_url,
        target_note_id: r.post_id.to_string(),
        target_user: NoteUserInfo {
            id: r.target_actor_id.to_string(),
            username: r.target_username,
            domain: Some(r.target_domain),
            display_name: r.target_display_name,
            actor_type: target_actor_type,
            avatar_url: target_avatar_url,
            instance: None,
            follow_status: None,
            is_muted: None,
            is_blocking: None,
            is_blocked_by: None,
            is_repost_muted: None,
        },
        target_user_emojis: seiran_common::emoji_map::to_string_map(
            r.target_actor_emoji_map.as_ref(),
        ),
    }
}

#[derive(Deserialize)]
pub struct TimelineQuery {
    pub limit: Option<i64>,
    #[serde(alias = "untilId")]
    pub until_id: Option<String>,
    #[serde(alias = "sinceId")]
    pub since_id: Option<String>,
    /// `true`の場合、自分が宛先の`direct`投稿も含め`direct`を一切タイムラインに含めない。
    /// Misskey API互換のためデフォルト`false`（省略時は自分宛のdirectも含まれる）。
    /// seiranフロントエンドはDM専用画面と区別するため常にこれを付与する。
    #[serde(alias = "excludeDirect", default)]
    pub exclude_direct: bool,
    /// ローカルタイムラインだけが見る。`true`なら管理者のモデレーション表示として、
    /// ひかえめ・プライベートを含むローカルの全投稿（DMを除く）を返す。管理者以外は403。
    #[serde(default)]
    pub moderation: bool,
}

#[derive(Serialize)]
pub struct NoteContextResponse {
    pub before: Vec<NoteResponse>,
    pub after: Vec<NoteResponse>,
}

/// `GET /api/notes/:id/context` のクエリパラメータ（#226 前後の投稿タブ、最大5件＋読み込みボタン）。
/// `before_id`/`after_id` を省略すると対象ポスト自身のIDを起点にする（初回読み込み）。
/// 「もっと読み込む」時は、呼び出し側が現在読み込み済みの最古/最新ポストIDを渡して続きを取得する。
/// `limit` を0にするとその方向は取得しない（片方向のみの読み込みボタン用）。
#[derive(Deserialize)]
pub struct NoteContextQuery {
    pub before_id: Option<String>,
    pub after_id: Option<String>,
    pub before_limit: Option<i64>,
    pub after_limit: Option<i64>,
}

/// 対象ポストへの直系リプライ・引用の再帰取得（#226 返信タブ）。フラットな配列で返し、
/// フロント側で各ノートの `replyId`/`quoteId` から対象ポストを根とするツリーを組み立てる。
#[derive(Serialize)]
pub struct NoteRepliesResponse {
    pub notes: Vec<NoteResponse>,
}

/// リポストタブ（#226）の1件。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepostEntryResponse {
    /// リポストラッパー自身のポストID。取り消し済み（`deleted`）の場合は詳細画面が存在しないため
    /// フロント側でリンク化しない。
    pub id: String,
    pub user: NoteUserInfo,
    /// `user` の表示名中のカスタム絵文字（`:shortcode:` → 画像URL）。
    pub emojis: HashMap<String, String>,
    pub created_at: String,
    pub deleted: bool,
}

#[derive(Serialize)]
pub struct RepostListResponse {
    pub reposts: Vec<RepostEntryResponse>,
}

#[derive(Deserialize)]
pub struct ReactRequest {
    pub content: String,
}

#[cfg(test)]
mod create_note_request_tests {
    use super::CreateNoteRequest;

    fn req(body: serde_json::Value) -> CreateNoteRequest {
        let mut r: CreateNoteRequest = serde_json::from_value(body).unwrap();
        r.normalize_misskey_quote();
        r
    }

    #[test]
    fn misskey_local_only_is_accepted() {
        let r = req(serde_json::json!({ "text": "hi", "localOnly": true }));
        assert_eq!(r.local_only, Some(true));
        assert_eq!(req(serde_json::json!({ "text": "hi" })).local_only, None);
    }

    #[test]
    fn misskey_renote_with_text_becomes_quote() {
        let r = req(serde_json::json!({ "renoteId": "42", "text": "hello" }));
        assert_eq!(r.renote_id, None);
        assert_eq!(r.quote_of_id.as_deref(), Some("42"));
    }

    #[test]
    fn misskey_renote_with_files_cw_or_poll_becomes_quote() {
        for extra in [
            serde_json::json!({ "fileIds": ["1"] }),
            serde_json::json!({ "cw": "spoiler" }),
            serde_json::json!({ "poll": { "choices": ["a", "b"] } }),
        ] {
            let mut body = serde_json::json!({ "renoteId": "42" });
            body.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let r = req(body);
            assert_eq!(r.quote_of_id.as_deref(), Some("42"));
            assert_eq!(r.renote_id, None);
        }
    }

    #[test]
    fn misskey_pure_renote_stays_renote() {
        for body in [
            serde_json::json!({ "renoteId": "42" }),
            serde_json::json!({ "renoteId": "42", "text": null, "fileIds": [] }),
            serde_json::json!({ "renoteId": "42", "text": "  " }),
        ] {
            let r = req(body);
            assert_eq!(r.renote_id.as_deref(), Some("42"));
            assert_eq!(r.quote_of_id, None);
        }
    }

    #[test]
    fn explicit_quote_of_id_is_left_alone() {
        let r = req(serde_json::json!({ "quote_of_id": "7", "text": "hi" }));
        assert_eq!(r.quote_of_id.as_deref(), Some("7"));
        assert_eq!(r.renote_id, None);
    }
}

#[cfg(test)]
mod tests {
    use super::apply_mention_facets;
    use std::collections::HashMap;

    fn facets(spans: &[(usize, usize, &str)]) -> serde_json::Value {
        serde_json::json!(spans
            .iter()
            .map(|(start, end, did)| serde_json::json!({
                "byteStart": start,
                "byteEnd": end,
                "did": did,
            }))
            .collect::<Vec<_>>())
    }

    #[test]
    fn resolved_did_is_replaced_with_handle() {
        let body = "hi @alice.bsky.social!";
        let byte_start = body.find("@alice.bsky.social").unwrap();
        let byte_end = byte_start + "@alice.bsky.social".len();
        let mention_facets = facets(&[(byte_start, byte_end, "did:plc:alice")]);
        let mut mention_paths = HashMap::new();
        mention_paths.insert(
            "did:plc:alice".to_string(),
            "@alice.bsky.social".to_string(),
        );

        let result = apply_mention_facets(body, Some(&mention_facets), &mention_paths);
        assert_eq!(result, "hi @alice.bsky.social!");
    }

    #[test]
    fn handle_change_is_reflected() {
        // 投稿時点は @old.bsky.social だったが、その後ハンドルが変更された想定。
        let body = "hi @old.bsky.social!";
        let byte_start = body.find("@old.bsky.social").unwrap();
        let byte_end = byte_start + "@old.bsky.social".len();
        let mention_facets = facets(&[(byte_start, byte_end, "did:plc:alice")]);
        let mut mention_paths = HashMap::new();
        mention_paths.insert("did:plc:alice".to_string(), "@new.bsky.social".to_string());

        let result = apply_mention_facets(body, Some(&mention_facets), &mention_paths);
        assert_eq!(result, "hi @new.bsky.social!");
    }

    #[test]
    fn unresolved_did_keeps_original_text() {
        let body = "hi @unknown.bsky.social!";
        let byte_start = body.find("@unknown.bsky.social").unwrap();
        let byte_end = byte_start + "@unknown.bsky.social".len();
        let mention_facets = facets(&[(byte_start, byte_end, "did:plc:unknown")]);
        let mention_paths = HashMap::new(); // 未解決

        let result = apply_mention_facets(body, Some(&mention_facets), &mention_paths);
        assert_eq!(result, body, "未解決のDIDは元テキストのまま");
    }

    #[test]
    fn no_mention_facets_returns_body_unchanged() {
        let body = "plain text";
        assert_eq!(apply_mention_facets(body, None, &HashMap::new()), body);
        assert_eq!(
            apply_mention_facets(body, Some(&serde_json::json!([])), &HashMap::new()),
            body
        );
    }

    #[test]
    fn out_of_range_facet_is_skipped_without_panicking() {
        let body = "short";
        let mention_facets = facets(&[(0, 1000, "did:plc:x")]);
        let mut mention_paths = HashMap::new();
        mention_paths.insert("did:plc:x".to_string(), "@x.bsky.social".to_string());
        assert_eq!(
            apply_mention_facets(body, Some(&mention_facets), &mention_paths),
            body
        );
    }

    #[test]
    fn multiple_facets_applied_back_to_front() {
        let body = "@alice and @bob";
        let alice_start = 0;
        let alice_end = "@alice".len();
        let bob_start = body.find("@bob").unwrap();
        let bob_end = bob_start + "@bob".len();
        let mention_facets = facets(&[
            (alice_start, alice_end, "did:plc:alice"),
            (bob_start, bob_end, "did:plc:bob"),
        ]);
        let mut mention_paths = HashMap::new();
        mention_paths.insert(
            "did:plc:alice".to_string(),
            "@alice.bsky.social".to_string(),
        );
        mention_paths.insert("did:plc:bob".to_string(), "@bob.bsky.social".to_string());

        let result = apply_mention_facets(body, Some(&mention_facets), &mention_paths);
        assert_eq!(result, "@alice.bsky.social and @bob.bsky.social");
    }
}
