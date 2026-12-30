export interface User {
  id: number;
  username: string;
  email: string;
  role: string; // "quarantine" | "silence" | "user" | "emoji-editor" | "moderator" | "admin"
  /** ローカル actors.id（Snowflake ID）。noteUpdated ストリームイベントの reactorActorId
   * との突き合わせに使う。JS の53bit整数精度を超えるため文字列で返る。 */
  actor_id: string;
  /** 左下ナビ等の自分のアイコン表示用。未設定の場合は undefined。 */
  avatar_url?: string;
  /** 表示言語設定（`ja` / `en` / `zh` / `ko` / `es` / `de` / `fr`）。`null`/`undefined` は「自動」。 */
  language_preference?: string | null;
  /** 「今後は表示しない」にしたガイドのキー（設定画面「おせっかいなガイドの非表示」）。 */
  hidden_guides: string[];
  /** 投稿のボタンバーの下にワンタッチリアクションバー（よく使う絵文字）を出すか（設定画面「表示」）。
   * この項目を返さない版のサーバーでは `undefined` で、表示する扱いにする。 */
  show_quick_reactions?: boolean;
  /** 絵文字リアクションを使うか（設定画面「表示」）。オフなら投稿のボタンバーは❤️だけになり、
   * 付いたリアクション・ワンタッチリアクションバーも出さない。この項目を返さない版のサーバーでは
   * `undefined` で、使う扱いにする。 */
  use_emoji_reactions?: boolean;
  /** `GET /api/auth/me`のたびに再発行される新しいJWT（スライディング延命）。
   * 呼び出し側でlocalStorageへ保存し直すこと。 */
  token: string;
  /** 凍結中かどうか。`true` の間、他APIはすべて`ACCOUNT_SUSPENDED`で拒否されるため、
   * アプリ側は他の全画面をバイパスして凍結専用画面のみを表示する。 */
  is_suspended: boolean;
  /** 既存DID転入フロー（アカウント移行）由来のアカウントで、データ取り込みが
   * 未完了の場合のみ値が入る（`"importing_data"` 等）。通常アカウントは `null`/`undefined`。
   * 取り込みは裏で進み、アカウントはそのまま使える。メニューの取り込み中の印に使う
   * （`hooks/useMigrationImport`）。 */
  migration_status?: string | null;
  /** DID転出済み（既存DID転入フローの逆方向、転出元API対応）。`is_suspended`と異なり、
   * `true`の間もタイムライン等の読み取り画面はそのまま表示する。投稿・リアクション・リポスト・フォロー・リスト操作・DM送信等の
   * 書き込みUIのみを無効化する。 */
  did_moved_out: boolean;
}

// ── 管理画面用の型（レスポンスは snake_case） ──────────────────────────────

export interface AdminUser {
  id: string;
  email: string;
  role: string;
  suspended_at: string | null;
  username: string | null;
  display_name: string | null;
  avatar_url: string | null;
  totp_enabled: boolean;
  passkey_count: number;
  /** 表示名中のカスタム絵文字（`:shortcode:`）→画像URLマップ（#186）。 */
  emojis?: Record<string, string>;
  /** 退会済み日時（#242）。 */
  withdrawn_at: string | null;
}

/** `GET /api/admin/suspended-actors`の1件。ローカル・リモート混在（#凍結リモート対応）。 */
export interface SuspendedActor {
  id: string;
  username: string;
  domain: string;
  actor_type: string; // "local" | "fedi" | "bsky" | "remote_seiran" | ...
  display_name: string | null;
  avatar_url: string | null;
  suspended_at: string;
  /** ローカルアクターの場合のみ設定。 */
  user_id: string | null;
  email: string | null;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

export interface AdminReport {
  id: string;
  reporter_actor_id: string;
  reporter: string;
  subject_type: "actor" | "post";
  subject_actor_id: string;
  subject: string;
  subject_post_id: string | null;
  reason_type: string;
  reason_text: string;
  destination: "local" | "remote";
  remote_host: string | null;
  status: "open" | "closed";
  forwarded_at: string | null;
  closed_at: string | null;
  created_at: string;
  /** 通報対象アクターが凍結済みか（#凍結リモート対応）。 */
  subject_suspended: boolean;
  /** 通報対象がローカルユーザーならそのロール（リモートは null）。 */
  subject_role: string | null;
}
export interface ReportComment {
  id: string;
  body: string;
  author: string;
  created_at: string;
}

export interface StorageProvider {
  id: number;
  name: string;
  endpoint: string;
  bucket: string;
  region: string;
  access_key: string;
  secret_key_set: boolean;
  public_url: string;
  capacity_mb: number | null;
  is_active: boolean;
  created_at: string;
}

export interface SiteSettings {
  smtp_host: string;
  smtp_port: string;
  smtp_username: string;
  smtp_password_set: boolean;
  smtp_from: string;
  require_email_verification: string;
  site_name: string;
  site_color: string;
  site_icon_url: string;
  site_icon_sha256: string;
  site_icon_media_file_id: string;
  media_proxy_url: string;
  site_description: string;
  terms_of_service_text: string;
  operator_name: string;
  operator_url: string;
  contact_email: string;
  login_bg_url: string;
  login_bg_type: string;
  login_bg_media_file_id: string;
  auth_bruteforce_window_minutes: string;
  auth_bruteforce_max_variants: string;
  auth_ip_block_window_minutes: string;
  auth_ip_block_threshold: string;
  auth_ip_block_duration_hours: string;
  turnstile_site_key: string;
  turnstile_secret_key_set: boolean;
  google_client_id: string;
  google_client_secret_set: boolean;
  google_redirect_uri: string;
  cloudflare_api_token_set: boolean;
  cloudflare_zone_id: string;
  password_reset_max_active: string;
  account_creation_ip_window_minutes: string;
  account_creation_ip_max: string;
  max_user_accounts: string;
  registration_closed: string;
  post_rate_limit_window_minutes: string;
  post_rate_limit_max_user: string;
  post_rate_limit_max_moderator: string;
  follow_rate_limit_window_hours: string;
  follow_rate_limit_max_user: string;
  follow_rate_limit_max_moderator: string;
  follow_rate_limit_max_quarantine: string;
  list_max_count_user: string;
  list_max_count_moderator: string;
  scheduled_post_max_user: string;
  scheduled_post_max_moderator: string;
  list_member_max_user: string;
  list_member_max_moderator: string;
  search_rate_limit_window_minutes: string;
  search_rate_limit_max_user: string;
  search_rate_limit_max_moderator: string;
  oembed_allowed_domains: string;
}

export interface DeniedHostsResponse {
  hosts: string[];
}

export interface AuthIpBlock {
  ip_address: string;
  blocked_until: string;
  reason: string;
  created_at: string;
}

export interface CustomEmoji {
  id: string;
  shortcode: string;
  media_file_id: string;
  category: string | null;
  /** タグ（#49）。ピッカーの部分一致対象。 */
  tags: string[];
  /** ライセンス情報（#63）。1行テキスト、任意項目。 */
  license: string | null;
  created_at: string;
  /** 画像プレビュー用 URL。`listEmojis` のみ解決済み、`createEmoji` の直後レスポンスは null。 */
  url: string | null;
  /** 画像の実寸とプレースホルダ。`url` と同じく `listEmojis` のみ。 */
  width?: number | null;
  height?: number | null;
  blurhash?: string | null;
}

/** `GET /api/emojis`（公開、Misskey互換）の1件。バックエンドは `#[serde(rename_all = "camelCase")]`。 */
export interface PublicEmoji {
  id: string;
  aliases: string[];
  name: string;
  category: string | null;
  host: string | null;
  url: string;
  license: string | null;
  /** 画像の実寸（px）。ピッカーのアスペクト比グリッド配置に使う。 */
  width: number;
  height: number;
  /** 画像フェッチ完了までのプレースホルダ用。 */
  blurhash: string;
}

/** `GET /api/reactions/frequent` の1件（よく使う絵文字ピッカー用）。 */
export interface FrequentReaction {
  content: string;
  count: number;
  emojiUrl: string | null;
}

/** `GET /api/admin/emojis/remote` の1件。AP受信で見つけたリモートカスタム絵文字（#73）。 */
export interface RemoteEmoji {
  id: string;
  shortcode: string;
  domain: string;
  imageUrl: string;
  tags: string[];
  license: string | null;
  firstSeenAt: string;
  lastSeenAt: string;
}

export interface FediverseRelay {
  id: string;
  inbox_url: string;
  status: "pending" | "accepted" | "rejected";
  last_error: string | null;
  created_at: string;
  updated_at: string;
}

export type EmojiImportState =
  | "idle"
  | "preparing"
  | "running"
  | "completed"
  | "cancelled"
  | "failed";

export interface EmojiImportProblem {
  shortcode: string;
  status: "skipped" | "failed";
  /** 理由のコード（`admin:emojisPanel.importReasons.*` で文言に引く）。 */
  reason: string;
  detail?: string;
}

export interface EmojiImportStatus {
  status: EmojiImportState;
  /** ZIP の中身を数え終わるまで（preparing の間）は null。 */
  total: number | null;
  processed: number;
  imported: number;
  skipped: number;
  failed: number;
  errorReason?: string;
  errorDetail?: string;
  problems: EmojiImportProblem[];
}

export interface AuthResponse {
  token: string;
  user: User;
}

/** 二段階認証が必要なユーザーのログイン応答。`totp_required`の有無で`AuthResponse`と判別する。 */
export interface TotpRequiredResponse {
  totp_required: true;
  pending_token: string;
  /** 認証アプリのコードを受け付けるか。 */
  totp: boolean;
  /** メールのコードを受け付けるか。 */
  email: boolean;
  /** このログインでメールのコードを送ったか。 */
  email_code_sent: boolean;
}

/** ログインの識別子とパスワードが、アカウントのまだできていない DID 転入と一致したときの応答。
 * 転入画面へ移って続きから進める。 */
export interface MigrationResumeResponse {
  migration_resume: { request_id: string; request_token: string };
}

export type LoginResult = AuthResponse | TotpRequiredResponse | MigrationResumeResponse;

export function isTotpRequired(res: LoginResult): res is TotpRequiredResponse {
  return "totp_required" in res;
}

export function isMigrationResume(res: LoginResult): res is MigrationResumeResponse {
  return "migration_resume" in res;
}

export interface GoogleLinkStatus {
  enabled: boolean;
  linked: boolean;
  email: string | null;
}

export interface PasskeySummary {
  id: string;
  name: string;
  created_at: string;
  last_used_at: string | null;
}

export interface NoteAttachment {
  /** 自サーバーにアップロードされたメディアのid（ドライブのファイルidと同じ）。
   * リモート添付は無い。削除して編集再投稿が添付を引き継ぐのに使う。 */
  id?: string;
  url: string;
  mimeType: string;
  width: number;
  height: number;
  thumbnailUrl?: string;
  durationMs?: number;
  isSensitive: boolean;
  /** GIFアニメ由来（Tenor/Klipy GIFピッカー、またはBskyのGIF直接アップロード由来）。
   * trueの場合、動画添付を自動再生・ミュート・ループ・コントロール無しで表示する。 */
  isGif: boolean;
  /** ローカルアップロードのアニメーション画像（GIF/APNG/WebPアニメ）由来かどうか。
   * リモート受信添付は常にfalse（`isGif`が別途カバーする）。Bsky embed選択（#227）で使う。 */
  isAnimatedImage: boolean;
  /** 読み込み前のプレースホルダ用（ギガ節約モード）。このサーバーにアップロードされたメディアだけが持つ。 */
  blurhash?: string;
}

/** NoteResponse（バックエンドは `#[serde(rename_all = "camelCase")]`）。 */
export interface Note {
  id: string;
  text: string;
  /** サニタイズ済みHTML（seiran Web UIでのリッチ表示用、`<blockquote>`/`<ruby>`等の構造保持）。
   * リモートFedi投稿のみ設定。無ければ`text`のプレーンテキスト描画（`RichText`）にフォールバック。 */
  contentHtml?: string;
  createdAt: string;
  /** 現在の内容に編集された日時（編集されていなければ無し）。 */
  editedAt?: string;
  user: {
    id: string | number;
    username: string;
    domain?: string;
    displayName?: string;
    actorType: string; // "local" | "fedi" | "bsky" | "remote_seiran" | ...
    avatarUrl?: string;
    /** リモート投稿者の出身インスタンス情報（Misskey API `UserLite.instance` 準拠）。
     * ローカル投稿者では省略。`themeColor` はバックエンドが宣言値/代替色/デフォルトの
     * どれかへ解決済みの最終値なので、フロントはそのまま描画すればよい。 */
    instance?: {
      name?: string;
      softwareName?: string;
      themeColor?: string;
      /** サーバーアイコン（`<link rel="icon">`優先、無ければ`/favicon.ico`）。
       * バックエンドが取得できなかった場合は省略（フロントは🌐絵文字にフォールバック）。 */
      iconUrl?: string;
    };
    /** 閲覧者から見たこのユーザーとの関係（フォロー状態・ミュート・ブロック・
     * リポストミュート）。home/local/social/globalタイムラインのみ付与される
     * （それ以外のエンドポイント経由・自分自身が対象の場合は省略）。 */
    followStatus?: "not_following" | "pending" | "accepted";
    isMuted?: boolean;
    isBlocking?: boolean;
    isBlockedBy?: boolean;
    isRepostMuted?: boolean;
  };
  attachments: NoteAttachment[];
  // 7.2 拡張メタデータ（存在する場合のみ）
  renoteId?: string;
  quoteId?: string;
  replyId?: string;
  /** `renoteId`/`quoteId`/`replyId`が無くても参照自体は存在する場合の状態
   * （`"pending"`未取り込み・`"gone"`参照先消失、#234）。対応する`*Id`があれば常に未設定。 */
  renoteStatus?: "pending" | "gone";
  quoteStatus?: "pending" | "gone";
  replyStatus?: "pending" | "gone";
  parentOriginalId?: string;
  // リアクション集計（#22）
  reactions?: ReactionSummary[];
  /** リポストの場合の元ポスト実体（#45）。この Note 自身は「リポストした」ラッパ。 */
  renote?: Note;
  /** 引用の場合の引用元ポスト実体（#116）。引用の引用は埋め込まない。 */
  quote?: Note;
  /** 投稿者が凍結済みかどうか。`renote`/`quote`として埋め込まれた参照や、返信先として
   * 積み上げた小カードとして表示する場合に限り、`true`なら本文・添付を
   * 「凍結されたユーザーのポストです」のプレースホルダに置き換える（メイン主体として
   * 表示する場合は常に実データを見せる）。 */
  authorSuspended?: boolean;
  /** 認証ユーザーがこのノートをリポスト済みかどうか（未認証時は undefined）。 */
  repostedByMe?: boolean;
  /** 本文・投稿者表示名中のカスタム絵文字（`:shortcode:`）→画像URLマップ（Fedi受信のみ）。
   * リアクションの画像URLは `reactions[].emojiUrl` で別途持つ。 */
  emojis?: Record<string, string>;
  /** 認証ユーザー自身の投稿がピン留め済みかどうか（#61）。自分のプロフィール表示時のみ設定。 */
  pinnedByMe?: boolean;
  /** 可視性（`unlisted`/`followers_only`/`direct`）。Fedi受信ポストの`to`/`cc`から判定した値。
   * `public`（デフォルト）は省略される。 */
  visibility?: string;
  /** `visibility === "direct"`の場合のみ設定。DMは投稿として表示しないポリシーのため、
   * これを受け取ったら`/messages/:threadRootPostId`へリダイレクトする（NoteDetailPage参照）。 */
  threadRootPostId?: string;
  /** `visibility === "direct"`の場合のみ設定される、このメッセージ個別の宛先一覧
   * （3人以上参加するスレッドで「誰に届いているか」を表示するため。MessagesPage参照）。 */
  recipients?: DmPeer[];
  /** ローカル投稿がFedi/Bskyへ実際に配送されたか。ローカル投稿以外では省略。 */
  deliverFedi?: boolean;
  deliverBsky?: boolean;
  /** このノートへの返信をFedi/Bskyへ配送できるか（ノート自身が実体を持つプロトコルのみ
   * true。ローカル・リモート問わず常に設定される）。リプライフォームの配送先トグルの
   * 表示・非表示に使う。 */
  replyFediAllowed: boolean;
  replyBskyAllowed: boolean;
  /** リモートBsky投稿のthreadgateにより、閲覧中ユーザーが返信できないか。 */
  replyBlocked: boolean;
  /** リモートBsky投稿のpostgateにより、閲覧中ユーザーが引用できないか。 */
  quoteBlocked: boolean;
  /** 閲覧者の公開範囲外のローカル投稿を、管理者のモデレーション権限で表示しているか。
   * 本来見えない投稿のため、カードをグレー表示にし返信・リアクション等の操作を無効化する。 */
  visibleByAdminOverride?: boolean;
  /** リモート投稿を元サーバー（Fedi）/ bsky.app（Bsky）上で開くための URL。ローカル投稿は省略。 */
  remoteUrl?: string;
  /** brid.gyブリッジポスト対応: このノート自身がブリッジポスト（brid.gyが別プロトコルへ
   * 自動生成したコピー）の場合の、解決済み元ポストのid。「ブリッジポストです【元ポストを
   * 表示】」ヘッダー・返信/リアクション確認ダイアログのトリガーに使う。非ブリッジ、または
   * 元ポスト未解決なら省略。 */
  bridgeOriginalPostId?: string;
  contentWarning?: string;
  /** 警告文のサニタイズ済みHTML（MFMのタグ・`$[ruby]`等を変換したもの）。リモートFedi投稿で
   * 警告文に記法を含む場合のみ設定。無ければ`contentWarning`をプレーンテキストで描画する。 */
  contentWarningHtml?: string;
  poll?: {
    multiple: boolean;
    options: { name: string; votes: number }[];
    endTime?: string;
    closed?: string;
    votersCount?: number;
    /** ログイン中ユーザーが回答した選択肢番号。回答前・未認証時は省略。 */
    votedByMe?: number[];
  };
  /** このポストへの返信・引用・リポストの件数。 */
  replyCount: number;
  quoteCount: number;
  repostCount: number;
  /** URLカード。Bskyは`app.bsky.embed.external`由来で最大1件、Fediは本文中の複数リンクぶん
   * 複数件になりうる。無ければ空配列。 */
  linkCards: LinkCard[];
}

export interface LinkCard {
  url: string;
  title: string;
  description: string;
  thumbnailUrl?: string;
  /** oEmbed discoveryで解決され、管理者ホワイトリスト判定を通過した埋め込みプレーヤーのiframe src。 */
  embedSrc?: string;
  /** oEmbedレスポンスの`type`（"video"/"rich"等）。フロントのaspect判定には使わず、デバッグ用。 */
  embedType?: string;
}

export interface ReactionSummary {
  emoji: string;
  count: number;
  reactedByMe: boolean;
  /** カスタム絵文字（`:shortcode:`）の画像URL（ローカル送信・Fedi受信いずれも）。Unicode絵文字は undefined。 */
  emojiUrl?: string;
}

/** `GET /notes/:id/reactions/:content/actors` の1件（リアクションチップのホバーポップオーバー用）。 */
export interface ReactionActor {
  id: string;
  username: string;
  domain: string;
  displayName?: string;
  avatarUrl?: string;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

/** `GET /notes/:id/reposts` の1件（#226 リポストタブ）。 */
export interface RepostEntry {
  /** リポストラッパー自身のポストID。`deleted`がtrueの場合は詳細画面が存在しないためリンク化しない。 */
  id: string;
  user: Note["user"];
  createdAt: string;
  /** 取り消し済み（Undo済み）リポストか。 */
  deleted: boolean;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

export interface ReactResult {
  ok: boolean;
  reactions: ReactionSummary[];
}

/** プロフィールのキーバリュー項目（#62、Mastodon 等の「プロフィールのメタデータ欄」）。 */
export interface ProfileField {
  name: string;
  value: string;
}

/** プロフィールの「別のアカウント」1件（alsoKnownAs、seiran独自拡張）。 */
export interface AlsoKnownAsItem {
  actor_id: string;
  username: string;
  domain: string;
  display_name?: string;
  actor_type: string;
  avatar_url?: string;
  /** 相手側（fedi/ローカルのみ）も逆向きにこちらを指定していれば`true`。 */
  verified: boolean;
  last_checked_at?: string;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

/** ProfileResponse（バックエンドは snake_case のまま）。 */
export interface UserProfile {
  /** DB未登録のリモートアクター（AppView直取得で未フォローのBskyユーザー等）は undefined。 */
  actor_id?: string;
  username: string;
  domain: string;
  display_name?: string;
  actor_type: string;
  /** サーバー名表示エリア用インスタンス情報（`Note.user.instance`と同じ形、
   * #NoteCardリモートサーバー表示）。fedi/bskyのみ、local/remote_seiranでは省略。 */
  instance?: {
    name?: string;
    softwareName?: string;
    themeColor?: string;
    iconUrl?: string;
  };
  ap_uri?: string;
  at_did?: string;
  /** AT Protocolハンドル（`user.pds-domain`形式）。`remote_seiran`のBsky ID行表示に使う。 */
  at_handle?: string;
  /** ローカルユーザーの Bluesky 側の状態。`active`=DID確定済み、`pending_dns`=DNS TXT登録完了待ち、
   * `none`=DIDを作らない（シングルホストモード）。ローカル以外は省略。 */
  did_status?: "active" | "pending_dns" | "none";
  bio?: string;
  /** 自己紹介文中のカスタム絵文字（`:shortcode:`）→画像URLマップ（#169）。未指定/空なら絵文字化しない。 */
  emojis?: Record<string, string>;
  avatar_url?: string;
  /** 背景画像（バナー）URL。まずは背景画像を持つbsky/fediユーザーの表示のみ対応
   * （未設定時のフォールバック生成は avatar_url と異なり無い）。 */
  banner_url?: string;
  follow_status: "not_following" | "pending" | "accepted";
  /** このアクターが閲覧者をフォロー中か（Misskey互換API `UserDetailed.isFollowed` に準拠）。 */
  is_followed: boolean;
  /** 閲覧者がこのアクターをブロック中か。 */
  is_blocking: boolean;
  /** このアクターが閲覧者をブロック中か（Bsky準拠ブロックは相互完全非表示）。 */
  is_blocked_by: boolean;
  /** 閲覧者がこのアクターをミュート中か。 */
  is_muted: boolean;
  /** 閲覧者がこのアクターをリポストミュート中か（通常投稿は表示、リポストのみ非表示にする
   * 独立フラグ）。 */
  is_repost_muted: boolean;
  /** このサーバーで凍結中か（ローカル・リモート共通。DB未登録のリモートアクターは常に false）。 */
  is_suspended: boolean;
  /** 最近の投稿。タイムラインと同じ NoteCard で描画する（#43）。 */
  recent_posts: Note[];
  /** ピン留め投稿（#61）。ローカルユーザーの pin/unpin 操作結果、またはリモートアクターの
   * Fedi featured collection / Bsky pinnedPost の同期結果。 */
  pinned_posts: Note[];
  /** プロフィールのキーバリュー項目（#62）。ローカル編集値、またはリモート Fedi アクターの
   * AP Actor `attachment`（`type: "PropertyValue"`）から取り込んだ値。 */
  profile_fields: ProfileField[];
  // 7.3 ブリッジ介入・魂の結合メタデータ
  bridge_real_handle?: string;
  bridge_protocol?: string; // "fedi" | "bsky"
  is_paired: boolean;
  /** 公開リスト一覧（#63）。現状ローカルユーザーのみ（リモートは将来課題）。 */
  public_lists: { id: string; name: string; member_count: number }[];
  /** フォロー中の人数（#56）。DB未登録のリモートアクターは常に0。 */
  following_count: number;
  /** フォロワーの人数（#56）。following_count と同様、DB未登録のリモートアクターは常に0。 */
  follower_count: number;
  /** 生年月日（`YYYY-MM-DD`、Misskey互換の`birthday`）。本人が閲覧している場合は常に含まれる
   * （編集フォームの初期値用）。他人が閲覧している場合は`birthday_public=true`の時のみ。 */
  birthday?: string;
  /** `true`ならFediverseへ`vcard:bday`として公開する。本人が閲覧している場合のみ含まれる。 */
  birthday_public?: boolean;
  /** アイコン・背景画像のメディア ID（未設定は空文字列）。本人が閲覧している場合のみ含まれる
   * （編集フォームが差分の編集前の値として送る）。 */
  avatar_media_id?: string;
  banner_media_id?: string;
  /** プロフィールの「別のアカウント」（alsoKnownAs、seiran独自拡張）。現状ローカルユーザーのみ
   * （`public_lists`と同様、リモートは将来課題）。 */
  also_known_as: AlsoKnownAsItem[];
  /** bio/profile_fields中のURLの解決結果（#リンク解決）。key=URL文字列。未キャッシュのURLは
   * ここに含まれず、`linkResolved`のWebSocket通知を待つ（`StreamingContext`参照）。 */
  link_resolutions?: Record<string, ResolvedLinkInfo>;
}

/** bio/profile_fields中のURLがFedi/Bskyの実在ユーザー・投稿だと判明した場合の解決結果。 */
export interface ResolvedLinkInfo {
  kind: "actor" | "post";
  username?: string;
  domain?: string;
  actor_type?: string;
  actor_id?: string;
  avatar_url?: string;
  post_id?: string;
}

/** フォロー中/フォロワー一覧の1件（#56、`GET /users/following` `/users/followers`）。 */
export interface FollowListItem {
  /** カーソルページネーション用（次ページ取得の `until_id` にそのまま渡す）。 */
  follow_id: string;
  actor_id: string;
  username: string;
  domain: string;
  display_name?: string;
  avatar_url?: string;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

/** リモートFediアクターのフォロー中/フォロワー全件取得の1件（#68）。ローカルDB未登録の
 * 場合は `actor_id` が無く、`handle`/`domain` は AP actor URI から抽出した簡易表示。 */
export interface RemoteFollowSummaryItem {
  uri: string;
  actor_id?: string;
  handle: string;
  domain: string;
  display_name?: string;
  avatar_url?: string;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

/** `GET /users/remote-follow-summary` のレスポンス（#68）。 */
export interface RemoteFollowSummaryResponse {
  items: RemoteFollowSummaryItem[];
  complete: boolean;
  /** 同期取得できず、Workerでのバックグラウンド全件取得を積んだか。 */
  pending: boolean;
  fetched_at?: string;
  /** ローカルDB把握分とリモート直接取得分をブレンドした実際のフォロー中/フォロワー数（#68）。 */
  total_count: number;
}

export interface SearchResult {
  notes: Note[];
  session_id?: string;
}

/**
 * バックエンドの生レスポンス。NoteResponse は camelCase 化の移行途中で、
 * 稼働中バイナリの世代によって snake_case（`created_at`）を返す場合があるため、
 * 両方のキーを許容してフロント内部では camelCase の `Note` に正規化する。
 */
export interface RawNote {
  id: string | number;
  text?: string;
  contentHtml?: string;
  editedAt?: string;
  createdAt?: string;
  created_at?: string;
  user?: {
    id: string | number;
    username: string;
    domain?: string;
    displayName?: string;
    display_name?: string;
    actorType?: string;
    actor_type?: string;
    avatarUrl?: string;
    avatar_url?: string;
    instance?: {
      name?: string;
      softwareName?: string;
      themeColor?: string;
      iconUrl?: string;
    };
    followStatus?: "not_following" | "pending" | "accepted";
    follow_status?: "not_following" | "pending" | "accepted";
    isMuted?: boolean;
    is_muted?: boolean;
    isBlocking?: boolean;
    is_blocking?: boolean;
    isBlockedBy?: boolean;
    is_blocked_by?: boolean;
    isRepostMuted?: boolean;
    is_repost_muted?: boolean;
  };
  attachments?: NoteAttachment[];
  renoteId?: string;
  renote_id?: string;
  quoteId?: string;
  quote_id?: string;
  replyId?: string;
  reply_id?: string;
  renoteStatus?: "pending" | "gone";
  renote_status?: "pending" | "gone";
  quoteStatus?: "pending" | "gone";
  quote_status?: "pending" | "gone";
  replyStatus?: "pending" | "gone";
  reply_status?: "pending" | "gone";
  parentOriginalId?: string;
  parent_original_id?: string;
  reactions?: ReactionSummary[];
  renote?: RawNote;
  quote?: RawNote;
  authorSuspended?: boolean;
  author_suspended?: boolean;
  repostedByMe?: boolean;
  reposted_by_me?: boolean;
  emojis?: Record<string, string>;
  pinnedByMe?: boolean;
  pinned_by_me?: boolean;
  visibility?: string;
  threadRootPostId?: string;
  thread_root_post_id?: string;
  recipients?: DmPeer[];
  deliverFedi?: boolean;
  deliverBsky?: boolean;
  replyFediAllowed?: boolean;
  replyBskyAllowed?: boolean;
  replyBlocked?: boolean;
  quoteBlocked?: boolean;
  visibleByAdminOverride?: boolean;
  remoteUrl?: string;
  remote_url?: string;
  bridgeOriginalPostId?: string;
  bridge_original_post_id?: string;
  contentWarning?: string;
  content_warning?: string;
  contentWarningHtml?: string;
  poll?: Note["poll"];
  replyCount?: number;
  reply_count?: number;
  quoteCount?: number;
  quote_count?: number;
  repostCount?: number;
  repost_count?: number;
  linkCards?: LinkCard[];
  link_cards?: LinkCard[];
}

/** snake_case / camelCase 混在に耐えるノート正規化。 */
export function normalizeNote(r: RawNote): Note {
  return {
    id: String(r.id),
    text: r.text ?? "",
    contentHtml: r.contentHtml,
    editedAt: r.editedAt,
    createdAt: r.createdAt ?? r.created_at ?? "",
    user: {
      id: String(r.user?.id ?? ""),
      username: r.user?.username ?? "",
      domain: r.user?.domain,
      displayName: r.user?.displayName ?? r.user?.display_name,
      actorType: r.user?.actorType ?? r.user?.actor_type ?? "local",
      avatarUrl: r.user?.avatarUrl ?? r.user?.avatar_url,
      instance: r.user?.instance,
      followStatus: r.user?.followStatus ?? r.user?.follow_status,
      isMuted: r.user?.isMuted ?? r.user?.is_muted,
      isBlocking: r.user?.isBlocking ?? r.user?.is_blocking,
      isBlockedBy: r.user?.isBlockedBy ?? r.user?.is_blocked_by,
      isRepostMuted: r.user?.isRepostMuted ?? r.user?.is_repost_muted,
    },
    attachments: r.attachments ?? [],
    renoteId: r.renoteId ?? r.renote_id,
    quoteId: r.quoteId ?? r.quote_id,
    replyId: r.replyId ?? r.reply_id,
    renoteStatus: r.renoteStatus ?? r.renote_status,
    quoteStatus: r.quoteStatus ?? r.quote_status,
    replyStatus: r.replyStatus ?? r.reply_status,
    parentOriginalId: r.parentOriginalId ?? r.parent_original_id,
    reactions: r.reactions ?? [],
    renote: r.renote ? normalizeNote(r.renote) : undefined,
    quote: r.quote ? normalizeNote(r.quote) : undefined,
    authorSuspended: r.authorSuspended ?? r.author_suspended,
    repostedByMe: r.repostedByMe ?? r.reposted_by_me,
    emojis: r.emojis,
    pinnedByMe: r.pinnedByMe ?? r.pinned_by_me,
    visibility: r.visibility,
    threadRootPostId: r.threadRootPostId ?? r.thread_root_post_id,
    recipients: r.recipients,
    deliverFedi: r.deliverFedi,
    deliverBsky: r.deliverBsky,
    replyFediAllowed: r.replyFediAllowed ?? false,
    replyBskyAllowed: r.replyBskyAllowed ?? false,
    replyBlocked: r.replyBlocked ?? false,
    quoteBlocked: r.quoteBlocked ?? false,
    visibleByAdminOverride: r.visibleByAdminOverride,
    remoteUrl: r.remoteUrl ?? r.remote_url,
    bridgeOriginalPostId: r.bridgeOriginalPostId ?? r.bridge_original_post_id,
    contentWarning: r.contentWarning ?? r.content_warning,
    contentWarningHtml: r.contentWarningHtml,
    poll: r.poll,
    replyCount: r.replyCount ?? r.reply_count ?? 0,
    quoteCount: r.quoteCount ?? r.quote_count ?? 0,
    repostCount: r.repostCount ?? r.repost_count ?? 0,
    linkCards: r.linkCards ?? r.link_cards ?? [],
  };
}

/** プロフィール「投稿」タブの投稿＋リアクション混合フィードにおける1件のリアクションイベント。 */
export interface ReactionEvent {
  id: string;
  createdAt: string;
  reaction: string;
  reactionEmojiUrl?: string;
  targetNoteId: string;
  targetUser: {
    id: string;
    username: string;
    domain?: string;
    displayName?: string;
    actorType: string;
    avatarUrl?: string;
  };
  targetUserEmojis?: Record<string, string>;
}

/** `GET /api/users/posts?includeReactions=true` の生レスポンス1件。 */
export type RawProfileFeedItem =
  | { kind: "note"; data: RawNote }
  | { kind: "reaction"; data: ReactionEvent };

/** プロフィール「投稿」タブの投稿＋リアクション混合フィード1件（正規化後）。 */
export type ProfileFeedItem =
  | { kind: "note"; note: Note }
  | { kind: "reaction"; event: ReactionEvent };

export function normalizeProfileFeedItem(raw: RawProfileFeedItem): ProfileFeedItem {
  return raw.kind === "note"
    ? { kind: "note", note: normalizeNote(raw.data) }
    : { kind: "reaction", event: raw.data };
}

/** ストリーミング（#37）で受け取った note ペイロードを Note に正規化する。 */
export function noteFromStream(body: unknown): Note {
  return normalizeNote(body as RawNote);
}

export interface FollowResponse {
  status: string;
  target_uri: string;
}

/** フォローインポート開始レスポンス（`POST /account/follow-import`）。 */
export interface FollowImportStartResponse {
  requestId: number;
  total: number;
}

/** フォローインポート進捗（`GET /account/follow-import`）。`status` が "idle" の場合は
 * 直近のインポート履歴が無い（total/succeeded/failed は全て0）。 */
export interface FollowImportStatusResponse {
  status: "idle" | "running" | "completed" | "cancelled";
  total: number;
  processed: number;
  succeeded: number;
  /** 呼び出し前から既にフォロー関係が存在していたため、新規フォローが成立しなかった件数。 */
  alreadyFollowing: number;
  failed: number;
}

/** ミュート/ブロック一覧の1件（#55、`GET /mutes` `/blocks`）。 */
export interface MutedOrBlockedActor {
  actor_id: string;
  username: string;
  domain: string;
  display_name?: string;
  avatar_url?: string;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

/** 発行済みアプリトークンの1件（#60、`GET /account/app-tokens`）。 */
export interface AppTokenRow {
  id: string;
  client_name: string;
  created_at: string;
}

/** アプリトークン発行直後のレスポンス（`POST /account/app-tokens`）。`token`はこの
 * レスポンスでしか返らない（DBには検証用のjtiしか保存せず、再表示できないため）。 */
export interface CreateAppTokenResponse {
  id: string;
  token: string;
  client_name: string;
  created_at: string;
}

/** AT Protocol OAuth の承認画面の内容（`GET /atproto-oauth/request`）。クライアント名・ロゴ・
 * URL はクライアントの自己申告で、`client_host`（`client_id` のホスト名）だけが確かな値。 */
export interface AtprotoOAuthRequestInfo {
  client_id: string;
  client_host: string;
  client_name: string | null;
  client_uri: string | null;
  logo_uri: string | null;
  /** 付与する権限（`atproto`・`transition:generic`・`transition:email` のうち要求されたもの）。 */
  scopes: string[];
  handle: string;
  did: string;
  login_hint: string | null;
  /** クライアントが指定したアカウント（`login_hint`）とログイン中のアカウントが一致するか。 */
  login_hint_matches: boolean;
}

/** 連携中の AT Protocol OAuth クライアント（`GET /account/atproto-oauth-sessions`）。 */
export interface AtprotoOAuthSession {
  id: string;
  client_id: string;
  client_host: string;
  client_name: string;
  scopes: string[];
  created_at: string;
}

/** 発行済みアプリパスワードの1件（`GET /account/app-passwords`）。 */
export interface AppPasswordRow {
  id: string;
  name: string;
  created_at: string;
}

/** アプリパスワード発行直後のレスポンス（`POST /account/app-passwords`）。`password`はこの
 * レスポンスでしか返らない（DBにはハッシュしか保存しないため）。 */
export interface CreateAppPasswordResponse {
  id: string;
  name: string;
  password: string;
  created_at: string;
}

export interface DriveFile {
  id: string;
  url: string;
  sha256: string;
  blurhash?: string;
  width?: number;
  height?: number;
  size: number;
  mimeType: string;
  isReused: boolean;
  durationMs?: number;
  thumbnailUrl?: string;
  /** アニメーション画像（GIF/APNG/WebPアニメ）由来かどうか。Bsky embed選択（#227）で
   * 「静止画」「アニメGIF」のラジオボタン項目を分けるために使う。 */
  isAnimatedImage: boolean;
  /** 投稿欄で付けた NSFW 指定（投稿時に`sensitive_attachment_ids`として送る）。 */
  isSensitive?: boolean;
}

/**
 * Bsky配送時、複数の添付候補（アンケート・静止画グループ・アニメGIF・動画・本文URL）の
 * うちどれをBsky embedにするかの明示選択（#227、バックエンド
 * `CreateNoteRequest::bsky_embed_choice`）。省略時はバックエンドが固定優先順位
 * （アンケート→静止画→アニメGIF→動画/音声→本文URL）で自動選択する。
 */
export type BskyEmbedChoice =
  | { kind: "images" }
  | { kind: "attachment"; id: string }
  | { kind: "url"; url: string }
  | { kind: "poll" };

/** 投稿 API（`POST /api/notes/create`）の本文。バックエンドの`CreateNoteRequest`と対応し、
 * 予約投稿（`api.scheduledPosts`）はこの形をそのまま保存して予約日時に投稿する。 */
export interface CreateNoteBody {
  text?: string | null;
  deliver_to_fedi?: boolean | null;
  deliver_to_bsky?: boolean | null;
  attachment_ids?: string[] | null;
  sensitive_attachment_ids?: string[] | null;
  reply_to_id?: string | null;
  renote_id?: string | null;
  quote_of_id?: string | null;
  visibility?: "public" | "unlisted" | "followers_only" | "direct" | null;
  recipient_actor_ids?: string[] | null;
  bsky_embed_choice?: BskyEmbedChoice | null;
  poll?: {
    choices: string[];
    multiple?: boolean | null;
    expiresAtIso?: string | null;
    expiresInSeconds?: number | null;
    /** Misskey 互換クライアントが指定した期限（epoch ミリ秒・相対ミリ秒）。 */
    expiresAt?: number | null;
    expiredAfter?: number | null;
  } | null;
  content_warning?: string | null;
  link_card_urls?: string[];
  language?: string | null;
}

/** 予約投稿（`GET /api/scheduled-posts`）。 */
export interface RawScheduledPost {
  id: string;
  scheduledAt: string;
  createdAt: string;
  /** 投稿できなかった予約なら、その理由のエラーコード。 */
  failureCode: string | null;
  failedAt: string | null;
  request: CreateNoteBody;
  attachments: DriveFile[];
  replyTo: RawNote | null;
  quoteOf: RawNote | null;
}

export interface ScheduledPost extends Omit<RawScheduledPost, "replyTo" | "quoteOf"> {
  replyTo: Note | null;
  quoteOf: Note | null;
}

/** アンケート作成（#228）。`api.notes.create`の`poll`引数、`CreateNoteRequest::poll`と対応。 */
export interface PollCreateInput {
  choices: string[];
  multiple?: boolean;
  /** 絶対時刻（ISO8601）。期限指定（日時）用。 */
  expiresAtIso?: string;
  /** 送信時刻からの相対秒数。期限プリセット（経過時間）用。 */
  expiresInSeconds?: number;
}

/**
 * `POST /api/i/notifications`（Misskey API 互換）のレスポンス要素。
 * バックエンドは既に camelCase で返すため正規化不要（`Note`/`RawNote` と違い
 * snake_case な旧世代レスポンスとの互換を持たない新規エンドポイントのため）。
 */
export interface NotificationUser {
  id: string;
  username: string;
  /** ローカルユーザーは null。 */
  host: string | null;
  name?: string;
  avatarUrl?: string;
  /** `name`（表示名）中のカスタム絵文字（#186）。Misskey本家仕様に合わせコロンなし
   * shortcode がキー（`reactionEmojis` と同様、参照時は `:shortcode:` を組み立てること）。 */
  emojis?: Record<string, string>;
}

export interface NotificationItem {
  id: string;
  createdAt: string;
  // Misskey本家の notificationTypes（packages/backend/src/types.ts）準拠。
  // seiran内部では「リポスト」と呼ぶ種別もAPI上は "renote" で返す（バックエンド convert.rs で変換）。
  // "moveRefollowed" | "moveAlreadyFollowing" は Misskey本家に無いseiran独自拡張
  // （ActivityPub Move＝アカウント引っ越し受信時の再フォロー通知、`docs/protocols.md`参照）。
  type: string; // "reaction" | "follow" | "receiveFollowRequest" | "followRequestAccepted" | "mention" | "reply" | "renote" | "quote" | "moveRefollowed" | "moveAlreadyFollowing" | "app"
  userId?: string;
  user?: NotificationUser;
  /** `type === "reaction"` の場合のみ。カスタム絵文字は `:shortcode:` 形式。 */
  reaction?: string;
  /** `type === "reaction"` でカスタム絵文字の場合のみ。通知時点で保存した画像URL。
   * 対象ポストが削除済みだと `note` が無く `note.reactionEmojis` から引けないため、こちらを優先する。 */
  reactionEmojiUrl?: string;
  /** `type === "moveRefollowed" | "moveAlreadyFollowing"` の場合のみ。引っ越し先アクター。 */
  relatedUserId?: string;
  relatedUser?: NotificationUser;
  /** `type === "renote"` でリポストが取り消し・削除済みの場合のみ true（seiran独自拡張）。
   * `note` は取り消し済みのラッパー（残っていなければリポスト元そのもの）。 */
  repostWithdrawn?: boolean;
  /** `type === "app"`（連携アプリからの通知）の場合のみ。本文・見出し・アイコンの画像URL。 */
  body?: string;
  header?: string | null;
  icon?: string | null;
  /**
   * `type === "reaction"` の場合は `reactionEmojis` にカスタム絵文字の画像URLが
   * 入っている場合のみ画像表示する（Unicode絵文字は入らない）。キーは Misskey
   * 本家仕様に合わせコロンなし shortcode（`reaction` はコロン付き `:shortcode:`
   * 形式のため、参照時は先頭末尾の ':' を除いて引く必要がある）。
   * `type` が `"mention"` / `"reaction"` / `"reply"` / `"renote"` / `"quote"` の場合は
   * `id` があれば該当ポストへのリンクに使う。
   */
  /** `type === "renote"` の場合、この note はリポストラッパー投稿（本文なし）自体であり、
   * リポスト元の実体投稿が `renote` に埋め込まれる（`build_notes`/`embed_renotes`）。 */
  note?: {
    id?: string;
    reactionEmojis?: Record<string, string>;
    /** リポスト元。本文・警告文・絵文字はリポスト通知の2行目に使う。 */
    renote?: { id?: string; text?: string | null; cw?: string | null; emojis?: Record<string, string> };
    /** 本文（リアクション通知の2行目に使う）。 */
    text?: string | null;
    /** CW の警告文。あれば本文の代わりに出す。 */
    cw?: string | null;
    /** 本文・警告文中のカスタム絵文字。キーはコロンなし shortcode。 */
    emojis?: Record<string, string>;
  };
  /** 取得した時点で既読だったか（既読にする取得でも、既読にする前の状態）。古いサーバーは返さない。 */
  isRead?: boolean;
}

// =====================================================================
// Auth API
// =====================================================================

export interface VerifyEmailResponse {
  message: string;
}

export interface VerifyTokenResponse {
  registration_token: string;
}

export interface SetupStatus {
  initialized: boolean;
  /** 自ホストドメインが未確定の場合のみ、Hostヘッダーから判定した候補が入る。 */
  domain_candidate: string | null;
}

// ── リスト機能（#63） ──────────────────────────────────────────────────

export interface ListSummary {
  id: string;
  name: string;
  is_public: boolean;
  member_count: number;
  created_at: string;
}

export interface ListMember {
  actor_id: string;
  username: string;
  domain: string;
  display_name?: string;
  actor_type: string;
  avatar_url?: string;
  added_at: string;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

export interface ListDetail extends ListSummary {
  members: ListMember[];
  is_owner: boolean;
}

/** 対ユーザー操作メニューの「リストに追加/から外す」項目用（`GET /lists/membership/:actorId`）。 */
export interface ListMembership {
  id: string;
  name: string;
  is_public: boolean;
  contains: boolean;
}

/** アクター検索候補（リストのメンバー追加サジェスト用）。 */
export interface ActorSuggestion {
  actor_id: string;
  username: string;
  domain: string;
  display_name?: string;
  actor_type: string;
  avatar_url?: string;
  /** `api.lists.addMember` にそのまま渡せるターゲット文字列。 */
  target: string;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

/** DMセッション一覧の相手表示情報（`handlers::dm::DmPeerResponse`）。 */
export interface DmPeer {
  id: string;
  username: string;
  domain: string;
  displayName?: string;
  actorType: string;
  avatarUrl?: string;
  /** 表示名中の `:shortcode:` → 画像URL。 */
  emojis?: Record<string, string>;
}

/** DMセッション（スレッド起点を同じくするdirect投稿の集合）の要約。 */
export interface DmSession {
  threadRootPostId: string;
  lastMessage: Note;
  peers: DmPeer[];
  unread: boolean;
}

export interface MetaResponse {
  uri: string;
  name: string;
  version: string;
  features: {
    registration: boolean;
    miauth: boolean;
  };
  requireEmailVerification: boolean;
  turnstileSiteKey: string;
  /** Google 認証の client id / secret が管理者に設定済みか。 */
  googleLoginEnabled?: boolean;
  siteColor?: string;
  siteIconUrl?: string;
  mediaProxyUrl?: string;
  internalMediaOrigins?: string[];
  siteTitleHtml?: string;
  siteDescriptionHtml?: string;
  /** 利用規約の生HTML版。空文字列なら登録画面は同意チェックボックス自体を表示しない。 */
  termsOfServiceHtml?: string;
  loginBackgroundUrl?: string;
  loginBackgroundType?: "image" | "video" | "";
  /** ユーザー数上限に達していて新規登録・転入できない。 */
  accountLimitReached?: boolean;
  /** 管理者が新規登録・転入の受付を停止している。 */
  registrationClosed?: boolean;
}


/** `GET /api/about`（「このサイトについて」の運営者・管理者一覧・問い合わせ先）。 */
export interface AboutAdmin {
  username: string;
  displayName: string | null;
  avatarUrl: string | null;
  emojis: Record<string, string>;
}

export interface AboutResponse {
  /** 未設定なら空文字列。 */
  operatorName: string;
  /** http/https の URL。未設定なら空文字列。 */
  operatorUrl: string;
  admins: AboutAdmin[];
  /** 未設定なら空文字列。 */
  contactEmail: string;
}

/** 他のユーザーに投稿の通知を許可する範囲（`app.bsky.notification.declaration` の `allowSubscriptions`）。 */
export type ActivitySubscriptionAllowance = "followers" | "mutuals" | "none";

/** 設定画面「プライバシー」の承認制フォローの設定。 */
export interface FollowApprovalSettings {
  is_locked: boolean;
  /** 承認制のとき、自分がフォロー中のユーザーからの申請を自動承認する。 */
  auto_accept_followed: boolean;
}

/** 設定画面「プライバシー」の Bluesky 向け設定。 */
export interface BlueskyPrivacy {
  /** ログアウトしたユーザーに自分のアカウントを表示しないようアプリやサイトに求める。 */
  hide_from_unauthenticated: boolean;
  allow_activity_subscriptions: ActivitySubscriptionAllowance;
}
